//! Live agent session registry, JSON-RPC/CBOR frame dispatch, traffic booking,
//! and outbound push helpers.

use crate::api::endpoint::*;
use std::{
    borrow::Cow,
    collections::HashMap,
    net::IpAddr,
    sync::{atomic::{AtomicU64, Ordering}, Arc},
    time::{Duration, Instant},
};

use anyhow::Result;
use chrono::DateTime;
use serde_json::{value::RawValue, Number};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::{
    geo::{pick_lookup_ip, public, schedule_locate},
    report::{MinuteRollup, OpsIdentity, OpsReply, Report, Sticky, STICKY_KEYS},
};
use crate::{auth::node_ip, db::{self, Db}, tsdb::MetricSample};

const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(120);
const REPORT_MIN_GAP: Duration = Duration::from_millis(500);
const HELLO_MIN_GAP: Duration = Duration::from_secs(30);
const PROBE_WINDOW: Duration = Duration::from_secs(Db::MIN_PROBE_INTERVAL as u64);
const PROBE_CAP: u32 = 2 * Db::MAX_PROBES_PER_NODE as u32;
const CONFIG_DIRTY_SIGNAL: &str = "node_config_changed";

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(0);

// Rates use monotonic elapsed time. Wall-clock slot boundaries must be
// identical for probe results, ledger entries and minute history.
#[derive(Clone, Copy, Debug)]
struct Arrival {
    tick: Instant,
    at: DateTime<Utc>,
}

impl Arrival {
    fn sample(tick: Instant, at: DateTime<Utc>) -> Self {
        Self { tick, at }
    }

    fn minute(self) -> i64 {
        Self::bucket(self.at.timestamp())
    }

    fn bucket(seconds: i64) -> i64 {
        seconds.div_euclid(60)
    }
}

type Transfer<E, Time = Arrival> = db::Transfer<E, Time>;

impl<E: AsRef<str>> Transfer<E> {
    fn ledger(&self) -> Transfer<&str, DateTime<Utc>> {
        Transfer { epoch: self.epoch.as_ref(), counters: self.counters, arrival: self.arrival.at }
    }
}

impl Transfer<&str> {
    fn save<T>(&self, arrival: T) -> Transfer<String, T> {
        Transfer { epoch: self.epoch.to_owned(), counters: self.counters, arrival }
    }

    // Only the monotonic clock belongs in the per-agent baseline. Wall
    // time is needed by the pending ledger but never by the rate divisor.
    fn rate(&self, slot: &mut Option<Transfer<String, Instant>>, emit: bool) -> Option<(i64, i64)> {
        let Some(previous) = slot.as_mut().filter(|p| p.epoch == self.epoch) else {
            *slot = Some(self.save(self.arrival.tick));
            return None;
        };
        emit.then(|| {
            let elapsed = self.arrival.tick.saturating_duration_since(previous.arrival);
            let seconds = elapsed.as_secs_f64().max(1.0);
            let (rx, tx) = self.growth(previous.counters);
            previous.arrival = self.arrival.tick;
            previous.counters = self.counters;
            ((rx as f64 / seconds) as i64, (tx as f64 / seconds) as i64)
        })
    }
}

#[derive(Debug)]
struct Cadence {
    first: Instant,
    latest: Arrival,
    gaps: u32,
}

#[derive(Debug, Default)]
struct MinuteState {
    anchor: Option<Transfer<String, Instant>>,
    rollup: MinuteRollup,
    cadence: Option<Cadence>,
}

struct HistoryWrite {
    capacity: [Option<i64>; 3],
    row: Option<MetricSample>,
}

#[derive(Debug)]
pub struct Agent {
    pub session: u64,
    tx: mpsc::Sender<()>,
    pub cmd_tx: Option<mpsc::Sender<String>>,
    pub(crate) path: Option<crate::path_probe::Participant>,
    pub ops_identity: Option<OpsIdentity>,
    pub metrics: Option<Arc<Report>>,
    history: MinuteState,
}

impl Agent {
    pub(crate) fn new(session: u64, tx: mpsc::Sender<()>) -> Self {
        Self {
            session, tx, cmd_tx: None, path: None, ops_identity: None, metrics: None,
            history: MinuteState::default(),
        }
    }

    pub fn with_cmd(session: u64, tx: mpsc::Sender<()>, cmd_tx: mpsc::Sender<String>) -> Self {
        Self { cmd_tx: Some(cmd_tx), ..Self::new(session, tx) }
    }

    pub(crate) fn reported_at(&self) -> Option<i64> {
        self.history.cadence.as_ref().map(|span| span.latest.at.timestamp()).filter(|ts| *ts > 0)
    }

    pub(crate) fn interval(&self) -> Option<u64> {
        let clock = self.history.cadence.as_ref()?;
        (clock.gaps > 0).then(|| {
            let seconds = clock.latest.tick.duration_since(clock.first).as_secs_f64();
            (seconds / f64::from(clock.gaps)).round() as u64
        })
    }

    // Sweeps can keep a stable sample without holding the agent lock. Reuse
    // the existing allocation on the much more common unshared write path.
    pub(crate) fn publish_report(&mut self, sample: Report) {
        match self.metrics.as_mut().and_then(Arc::get_mut) {
            Some(slot) => *slot = sample,
            None => self.metrics = Some(Arc::new(sample)),
        }
    }

    #[cfg(test)]
    pub fn metrics_json(&self) -> Value {
        self.metrics.as_deref().map_or(Value::Null, |m| json!(m))
    }
}

impl MinuteState {
    // Fold the boundary sample into the outgoing minute. Only first sightings
    // and minute boundaries transfer owned work to the SQLite writer.
    fn observe(
        &mut self, node: i64, when: Arrival, report: &Report, transfer: Option<Transfer<&str>>,
    ) -> Option<HistoryWrite> {
        let first = self.cadence.is_none();
        let emit = match &mut self.cadence {
            Some(span) => {
                span.gaps = span.gaps.saturating_add(1);
                std::mem::replace(&mut span.latest, when).minute() != when.minute()
            }
            None => {
                verify_contract(node, report);
                self.cadence = Some(Cadence { first: when.tick, latest: when, gaps: 0 });
                false
            }
        };
        self.rollup.fold(report);
        let rate = transfer.and_then(|point| point.rate(&mut self.anchor, emit));
        let row = emit.then(|| std::mem::take(&mut self.rollup).finish(
            when.minute() * 60, rate.unwrap_or_else(|| report.instantaneous_rates()),
        ));
        (first || emit).then(|| HistoryWrite { capacity: report.capacities(), row })
    }
}

impl Report {
    fn transfer_at(&self, arrival: Arrival) -> Option<Transfer<&str>> {
        let counters = (self.net_rx_total()?.as_i64()?, self.net_tx_total()?.as_i64()?);
        Some(Transfer { epoch: self.boot_id_str()?, counters, arrival })
    }
}

#[derive(Debug, Clone)]
pub struct Reading {
    transfer: Transfer<String>,
    booted_at: Option<i64>,
    booked: bool,
    next_reset: i64,
}

enum Booking {
    Hold,
    Write { flush_previous: bool, publish: bool },
}

impl Reading {
    fn transition(&self, incoming: &Transfer<&str>) -> Booking {
        let recorded = &self.transfer;
        let restarted = incoming.epoch != recorded.epoch
            || incoming.counters.0 < recorded.counters.0
            || incoming.counters.1 < recorded.counters.1;
        let crossed = incoming.arrival.minute() != recorded.arrival.minute();
        let reset = incoming.arrival.at.timestamp() >= self.next_reset;
        let flush_previous = !self.booked && (restarted || crossed || reset);
        let publish = restarted || (crossed && self.booked);
        if publish || flush_previous {
            Booking::Write { flush_previous, publish }
        } else {
            Booking::Hold
        }
    }

    fn book(&self, app: &App, node: i64) -> Result<i64> {
        app.db.accumulate(node, self.transfer.ledger(), self.booted_at).map(|total| total.next_reset)
    }

    // A delayed DB result must never mark a replacement sample as written.
    fn confirm(&self, held: &mut HashMap<i64, Reading>, node: i64, reset: Option<i64>) {
        if let Some(current) = held.get_mut(&node).filter(|r| r.transfer.arrival.tick == self.transfer.arrival.tick) {
            current.booked = true;
            if let Some(reset) = reset {
                current.next_reset = reset;
            }
        }
    }
}

// A rejected frame never moves the next eligible time. Each stream
// keeps an independent clock, including deferred hello retries.
#[derive(Debug, Default)]
struct Spacing(Option<Instant>);

impl Spacing {
    fn admit(&mut self, now: Instant, gap: Duration) -> bool {
        let ready = self.0.is_none_or(|last| now.saturating_duration_since(last) >= gap);
        if ready {
            self.0 = Some(now);
        }
        ready
    }
}

#[derive(Debug, Default)]
struct ConnState {
    hello: Spacing,
    reports: Spacing,
    ssh: Spacing,
    deferred_hello: Option<Value>,
    probe_budget: WindowBudget,
    warned_bad: bool,
    session_id: Option<u64>,
    acked_rev: String,
    pending_ssh_ack: Option<String>,
    buffered_pings: Vec<(i64, i64, i64)>,
    sticky: Sticky,
}

impl ConnState {
    fn take_due_hello(&mut self, tick: Instant) -> Option<Value> {
        self.deferred_hello.as_ref()?;
        self.hello.admit(tick, HELLO_MIN_GAP).then(|| self.deferred_hello.take()).flatten()
    }

    fn note_issue(&mut self, node_id: i64, msg: impl std::fmt::Display) {
        if std::mem::replace(&mut self.warned_bad, true) {
            debug!("node {node_id}: {msg}");
        } else {
            warn!("node {node_id}: {msg}; more of these on this connection are logged at debug");
        }
    }

    fn flush_pings(&mut self, app: &App, node_id: i64) -> Result<()> {
        let batch = &mut self.buffered_pings;
        if batch.is_empty() {
            return Ok(());
        }
        if batch.len() > 1 {
            let mut seen_later = HashMap::with_capacity(batch.len());
            for (task, ts, _) in batch.iter_mut().rev() {
                *ts = *seen_later.entry(*task)
                    .and_modify(|after: &mut i64| *after = (*ts).min(*after - 1))
                    .or_insert(*ts);
            }
        }
        let inserted = app.db.insert_pings(node_id, batch);
        batch.clear();
        inserted.map(|changes| {
            for change in changes {
                crate::notify::push_transition(app, &change);
            }
        })
    }
}

#[derive(Deserialize)]
struct RpcEnvelope<'a> {
    #[serde(borrow)]
    method: Cow<'a, str>,
    #[serde(borrow, default)]
    params: Option<&'a RawValue>,
}

pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|tok| !tok.is_empty())
}

fn verify_bearer<'h>(app: &App, headers: &'h HeaderMap) -> Result<(i64, &'h str), &'static str> {
    let tok = bearer(headers).ok_or("missing token")?;
    match app.db.node_by_token(tok) {
        Ok(Some(id)) => Ok((id, tok)),
        _ => Err("invalid token"),
    }
}

pub async fn upgrade_agent<const ECHO_ONLY: bool>(
    (State(app), ConnectInfo(peer), headers): PeerRequest,
    upgrade: WebSocketUpgrade,
) -> Response {
    let (node_id, token) = match verify_bearer(&app, &headers) {
        Ok(authenticated) => authenticated,
        Err(msg) => return crate::api::answer(StatusCode::UNAUTHORIZED, msg),
    };
    let address = node_ip(&app, &headers, peer.ip());
    let trusted_peer = crate::ddns::trusted_observed_address(peer.ip(), &headers);
    let observe = move |app: &Shared| {
        if trusted_peer.is_some_and(|ip| crate::ddns::observe_peer(app, node_id, ip)) {
            crate::ddns::trigger_for_node(app.clone(), node_id);
        }
    };
    if ECHO_ONLY {
        if public(address) {
            if let Err(err) = app.db.set_ip_other(node_id, &address.to_string()) {
                warn!("node {node_id}: storing the address seen in the other family failed: {err:#}");
            }
        }
        observe(&app);
        return upgrade.on_upgrade(|_| async {});
    }

    let token = token.to_owned();
    bounded_socket(upgrade).on_upgrade(move |ws| async move {
            observe(&app);
            let peer = Peer { id: node_id, address: address.to_string(), trusted_peer };
            if let Err(err) = peer.serve(app, &token, ws).await {
                debug!("node {node_id} disconnected: {err:#}");
            }
        })
}

fn run_blocking<R>(op: impl FnOnce() -> R) -> R {
    tokio::task::block_in_place(op)
}

fn capabilities_frame() -> String {
    json!({"method": "capabilities", "params": {"sticky": STICKY_KEYS}}).to_string()
}

// A session owns both delivery queues. Construct them together so the
// registered sender and the receiving socket always share a generation.
struct Inbox {
    session: u64,
    tasks: mpsc::Receiver<()>,
    commands: mpsc::Receiver<String>,
}

fn register_session(app: &App, id: i64, credential: &str) -> Option<Inbox> {
    let session = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let (refresh, tasks) = mpsc::channel(1);
    let (outbound, commands) = mpsc::channel(32);
    let agent = Agent::with_cmd(session, refresh, outbound);
    app.agents_mut().insert(id, agent);
    match app.db.node_by_token(credential) {
        Ok(Some(known)) if known == id => Some(Inbox { session, tasks, commands }),
        failure => {
            unregister_session(app, id, session);
            match failure {
                Err(err) => warn!("node {id}: refused a session, its token could not be checked again: {err:#}"),
                Ok(_) => info!("node {id}: refused a session whose token was reissued or node deleted during the handshake"),
            }
            None
        }
    }
}

fn unregister_session(app: &App, node_id: i64, sid: u64) -> Option<Agent> {
    let mut map = app.agents_mut();
    match map.entry(node_id) {
        std::collections::hash_map::Entry::Occupied(live) if live.get().session == sid => Some(live.remove()),
        _ => None,
    }
}

fn teardown_session(app: &App, node_id: i64, dropped: Option<&Agent>, state: &mut ConnState) {
    if let Some(sid) = state.session_id {
        crate::db::lock(&app.fleet.replies).retain(|(nid, tag, _), _| (*nid, *tag) != (node_id, sid));
    }
    if dropped.is_none() && !app.agents().contains_key(&node_id) {
        return;
    }
    if let Err(err) = state.flush_pings(app, node_id) {
        warn!("node {node_id}: filing its last probe results failed: {err:#}");
    }
    let Some(agent) = dropped else {
        return;
    };
    book_held(app, Some(node_id));
    if let Some(seen) = agent.reported_at() {
        let capacity = agent.metrics.as_deref().map(Report::capacities).unwrap_or_default();
        if let Err(err) = app.db.touch_seen(node_id, seen, capacity) {
            warn!("node {node_id}: recording when it was last seen failed: {err:#}");
        }
    }
}

struct Peer {
    id: i64,
    address: String,
    trusted_peer: Option<IpAddr>,
}

impl Peer {
    async fn serve(self, app: Shared, credential: &str, ws: WebSocket) -> Result<()> {
        let id = self.id;
        let opened = run_blocking(|| register_session(&app, id, credential));
        let Some(inbox) = opened else { return Ok(()) };
        info!("node {id} connected from {}", self.address);
        let session = inbox.session;
        let mut state = ConnState { session_id: Some(session), ..ConnState::default() };
        let outcome = self.pump(&app, ws, inbox, &mut state).await;

        // Always release this generation even if a send or read failed.
        let closed = unregister_session(&app, id, session);
        app.path_probes.disconnect((id, session));
        if closed.is_some() {
            info!("node {id} went offline");
        }
        run_blocking(|| teardown_session(&app, id, closed.as_ref(), &mut state));
        outcome
    }

    async fn pump(&self, app: &Shared, mut ws: WebSocket, inbox: Inbox, state: &mut ConnState) -> Result<()> {
        let Inbox { session, mut tasks, mut commands } = inbox;
        let mut hb = tokio::time::interval(HEARTBEAT_EVERY);
        hb.tick().await;
        let mut last_activity = Instant::now();
        let mut updates = SessionUpdates { app, node_id: self.id, retry_tasks: false, location: None };

        ws.send(Message::Text(capabilities_frame().into())).await?;
        updates.tasks(&mut ws).await?;
        updates.config(&mut ws, "").await?;

        loop {
            tokio::select! {
                poke = tasks.recv() => match poke {
                    Some(()) => updates.tasks(&mut ws).await?,
                    None => break Ok(()),
                },
                cmd = commands.recv() => {
                    if let Some(frame) = cmd {
                        if frame == CONFIG_DIRTY_SIGNAL {
                            updates.config(&mut ws, &state.acked_rev).await?;
                        } else if let Some(out) = app.path_probes.outbound((self.id, session), frame) {
                            ws.send(Message::Text(out.into())).await?;
                        }
                    }
                },
                _ = hb.tick() => {
                    let idle = last_activity.elapsed();
                    if idle > SILENCE_LIMIT {
                        break Err(anyhow::anyhow!("silent for {}s", idle.as_secs()));
                    }
                    updates.refresh_location(state, &self.address);
                    if updates.retry_tasks {
                        updates.tasks(&mut ws).await?;
                    }
                    updates.config(&mut ws, &state.acked_rev).await?;
                    if let Some(addr) = self.trusted_peer {
                        crate::ddns::observe_peer(app, self.id, addr);
                    }
                    ws.send(Message::Ping(Vec::new().into())).await?;
                },
                msg = ws.recv() => {
                    let Some(frame) = msg.transpose()? else { break Ok(()) };
                    let stamp = Arrival::sample(Instant::now(), Utc::now());
                    last_activity = stamp.tick;
                    if matches!(frame, Message::Close(_)) {
                        break Ok(());
                    }
                    updates.receive(state, &self.address, frame, stamp);
                },
            }
            if let Some(ev_id) = state.pending_ssh_ack.take() {
                let ack = json!({"method": "ssh_event_ack", "params": {"id": ev_id}}).to_string();
                ws.send(Message::Text(ack.into())).await?;
            }
        }
    }
}

fn url_id(text: &str, size: usize) -> bool {
    text.len() == size && text.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// Both text and decoded CBOR frames share one receipt timestamp, from
// admission through minute accounting and optional metadata persistence.
struct Inbound<'a> {
    app: &'a App,
    node_id: i64,
    arrival: Arrival,
}

impl Inbound<'_> {
    fn dispatch(&self, conn_ip: &str, raw: &str, state: &mut ConnState) -> Result<Option<String>> {
        let Self { app, node_id, arrival } = *self;
        let env: RpcEnvelope = serde_json::from_str(raw)?;
        let params = env.params.map_or("null", RawValue::get);

        let method = env.method.as_ref();
        if matches!(method, "path_capability" | "path_result") {
            if let Some(session) = state.session_id {
                let peer = (node_id, session);
                match method {
                    "path_capability" => crate::path_probe::advertise(app, peer, serde_json::from_str(params)?),
                    _ => app.path_probes.complete(peer, serde_json::from_str(params)?),
                }
            }
            return Ok(None);
        }

        if state
            .buffered_pings
            .first()
            .is_some_and(|&(_, ts, _)| Arrival::bucket(ts) != arrival.minute())
        {
            if let Err(err) = run_blocking(|| state.flush_pings(app, node_id)) {
                state.note_issue(node_id, format_args!("filing probe results failed: {err:#}"));
            }
        }

        let parse_val = || serde_json::from_str::<Value>(params);
        match method {
            "hello" => return self.hello(state, conn_ip, params),
            "report" => self.report(state, params)?,
            "ping.result" | "ping" => {
                if state.probe_budget.admit(arrival.tick, PROBE_WINDOW, PROBE_CAP) {
                    self.ping(parse_val()?, state)?;
                } else {
                    state.note_issue(node_id, format_args!(
                        "more than {PROBE_CAP} probe results within {PROBE_WINDOW:?} were dropped"
                    ));
                }
            }
            "ssh_event" => {
                if !state.ssh.admit(arrival.tick, Duration::from_millis(500)) {
                    return Ok(None);
                }
                let ev = parse_val()?;
                let id_ok = ev["id"].as_str().filter(|s| url_id(s, 22));
                let ip_ok = ev["ip"].as_str().and_then(|s| s.parse::<IpAddr>().ok());
                if let (Some(id), Some(ip)) = (id_ok, ip_ok) {
                    let ip_s = ip.to_string();
                    let is_new = run_blocking(|| app.db.record_ssh_event(node_id, id, &ip_s, arrival.at.timestamp()))?;
                    if is_new {
                        run_blocking(|| notify_root_login(app, node_id, &ip_s, arrival.at.timestamp()));
                    }
                    state.pending_ssh_ack = Some(id.to_owned());
                }
            }
            "node_config_ack" => {
                let ack = parse_val()?;
                if let Some(rev) = ack
                    .get("revision")
                    .and_then(Value::as_str)
                    .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    state.acked_rev = rev.to_owned();
                }
            }
            "ops_identity" => {
                let ident: OpsIdentity = serde_json::from_str(params)?;
                if url_id(&ident.node, 43) && url_id(&ident.deployment, 43) {
                    let mut agents = app.agents_mut();
                    if let Some(a) = agents
                        .get_mut(&node_id)
                        .filter(|a| Some(a.session) == state.session_id)
                    {
                        a.ops_identity = Some(ident);
                    }
                }
            }
            "ops_result" => {
                let reply: OpsReply = serde_json::from_str(params)?;
                if !reply.req_id.is_empty() && reply.req_id.len() <= 64 {
                    if let Some(sid) = state.session_id {
                        if let Some(waiter) =
                            crate::db::lock(&app.fleet.replies).remove(&(node_id, sid, reply.req_id.clone()))
                        {
                            let _ = waiter.send(reply);
                        }
                    }
                }
            }
            other => debug!("node {node_id} sent unknown method {other:?}"),
        }
        Ok(None)
    }

    fn hello(&self, state: &mut ConnState, address: &str, body: &str) -> Result<Option<String>> {
        let node = self.node_id;
        if state.hello.admit(self.arrival.tick, HELLO_MIN_GAP) {
            state.deferred_hello = None;
            let facts = serde_json::from_str(body)?;
            run_blocking(|| persist_facts(self.app, node, address, &facts))
        } else {
            debug!("node {node}: a hello within {HELLO_MIN_GAP:?} of the last was held");
            state.deferred_hello = Some(serde_json::from_str(body)?);
            Ok(None)
        }
    }

    fn report(&self, state: &mut ConnState, body: &str) -> Result<()> {
        let node = self.node_id;
        if state.reports.admit(self.arrival.tick, REPORT_MIN_GAP) {
            let sample = state.sticky.decode(body)?;
            ingest_report(self.app, node, sample, self.arrival)
        } else {
            state.sticky.remember(body);
            debug!("node {node}: a report within {REPORT_MIN_GAP:?} of the last was dropped");
            Ok(())
        }
    }

    fn ping(&self, params: Value, state: &mut ConnState) -> Result<()> {
        let Self { app, node_id, arrival } = *self;
        let number = |key: &str| params.get(key)?.as_i64();
        let Some(task_id) = number("task_id").filter(|id| *id > 0) else { return Ok(()) };
        let Some(latency) = number("latency_ms") else { return Ok(()) };
        let now = arrival.at.timestamp();
        state.buffered_pings.push((task_id, now, latency));

        let meta = [
            number("status_code").filter(|v| (0..=999).contains(v)),
            number("cert_days").filter(|v| (-36_500..=36_500).contains(v)),
            number("jitter_ms").filter(|v| (0..=60_000).contains(v)),
        ];
        let chain = params.get("chain_ok").and_then(Value::as_bool);
        let has_meta = meta.iter().any(Option::is_some);
        if !has_meta && chain.is_none() {
            return Ok(());
        }
        run_blocking(|| {
            if has_meta {
                if let Err(err) = app.db.update_ping_task_meta(node_id, task_id, meta) {
                    state.note_issue(node_id, format_args!("updating probe metadata failed: {err:#}"));
                }
            }
            let Some(ok) = chain else { return Ok(()) };
            if app.db.apply_chain_alert(node_id, task_id, ok, now)? {
                if let Some(node) = app.db.alert_node(node_id)? {
                    crate::notify::emit(
                        app, "cert", &node.name, &node.group,
                        format!("TLS 证书链不完整：{}", node.name),
                        format!("节点「{}」的 HTTP 拨测任务 #{task_id} 未通过 TLS 证书链校验", node.name),
                    );
                }
            }
            Ok(())
        })
    }
}

fn persist_facts(app: &App, node_id: i64, conn_ip: &str, facts: &Value) -> Result<Option<String>> {
    let field = |k: &str| facts.get(k).and_then(Value::as_str).unwrap_or("");
    let v4 = crate::db::reported_text(field("ipv4"), 128);
    let v6 = crate::db::reported_text(field("ipv6"), 128);
    let src = pick_lookup_ip(conn_ip, &v4, &v6).map_or_else(String::new, |ip| ip.to_string());
    Ok(app.db.save_facts(node_id, facts, conn_ip, &src)?.then_some(src))
}

fn contract_fields() -> impl Iterator<Item = (&'static str, bool)> {
    let internal = [("boot_id", true), ("net_rx_total", true), ("net_tx_total", true)];
    internal.into_iter().chain(crate::api::report_contract())
}

fn verify_contract(node_id: i64, rep: &Report) {
    let absent: Vec<_> = contract_fields()
        .filter_map(|(key, required)| (required && !rep.carries(key)).then_some(key))
        .collect();
    if !absent.is_empty() {
        // E2E smoke test asserts against the "reports without" substring.
        warn!("node {node_id} reports without {absent:?}: agent/hub field contract mismatch");
    }
}

fn lock_readings(app: &App) -> std::sync::MutexGuard<'_, HashMap<i64, Reading>> {
    let mut map = crate::db::lock(&app.fleet.pending);
    if app.db.batch_lost() {
        for r in map.values_mut() {
            r.booked = false;
        }
    }
    map
}

fn record_reading(app: &App, node_id: i64, sample: &Transfer<&str>, booted_at: Option<i64>) -> Result<()> {
    let (pending, should_book_now, mut reset_ts) = {
        let mut held = lock_readings(app);
        match held.get_mut(&node_id) {
            None => (None, true, i64::MAX),
            Some(last) => match last.transition(sample) {
                Booking::Hold => {
                    last.transfer.counters = sample.counters;
                    last.transfer.arrival = sample.arrival;
                    last.booted_at = booted_at;
                    last.booked = false;
                    return Ok(());
                }
                Booking::Write { flush_previous, publish } => {
                    (flush_previous.then(|| last.clone()), publish, last.next_reset)
                }
            },
        }
    };

    let gen_snap = app.db.rollback_gen();
    if let Some(prev) = pending {
        reset_ts = run_blocking(|| prev.book(app, node_id))?;
        if should_book_now {
            // Preserve the first successful write even if the reboot sample fails.
            let mut held = lock_readings(app);
            if app.db.rollback_gen() == gen_snap {
                prev.confirm(&mut held, node_id, Some(reset_ts));
            }
        }
    }
    let mut next = Reading {
        transfer: sample.save(sample.arrival),
        booted_at,
        booked: false,
        next_reset: reset_ts,
    };
    if should_book_now {
        next.next_reset = run_blocking(|| next.book(app, node_id))?;
    }

    let mut held = lock_readings(app);
    if held.get(&node_id).is_none_or(|cur| cur.transfer.arrival.tick <= sample.arrival.tick) {
        next.booked = should_book_now && app.db.rollback_gen() == gen_snap;
        held.insert(node_id, next);
    }
    Ok(())
}

// A targeted flush or task notification must not walk the fleet.
fn visit_nodes<T>(map: &HashMap<i64, T>, only: Option<i64>, mut visit: impl FnMut(i64, &T)) {
    match only {
        Some(id) => {
            if let Some(item) = map.get(&id) {
                visit(id, item);
            }
        }
        None => map.iter().for_each(|(&id, item)| visit(id, item)),
    }
}

pub fn book_held(app: &App, target_node: Option<i64>) {
    let mut todo = Vec::new();
    visit_nodes(&lock_readings(app), target_node, |id, reading| {
        if !reading.booked {
            todo.push((id, reading.clone()));
        }
    });
    if todo.is_empty() { return; }
    let gen_snap = app.db.rollback_gen();
    todo.retain(|(id, reading)| match reading.book(app, *id) {
        Ok(_) => true,
        Err(err) => {
            warn!("node {id}: booking its last reading failed: {err:#}");
            false
        }
    });
    if todo.is_empty() { return; }
    let mut held = lock_readings(app);
    if app.db.rollback_gen() != gen_snap { return; }
    for (id, reading) in todo {
        reading.confirm(&mut held, id, None);
    }
}

fn ingest_report(app: &App, node_id: i64, mut rep: Report, arrival: Arrival) -> Result<()> {
    let ssh_ip = rep.ssh_alert_ip.take().filter(|ip| !ip.is_empty());
    let now = arrival.at.timestamp();

    rep.check_numbers()?;
    let transfer = rep.transfer_at(arrival);
    if let Some(sample) = &transfer {
        let uptime = rep.uptime().and_then(Number::as_i64).filter(|&seconds| seconds > 0);
        record_reading(app, node_id, sample, uptime.map(|seconds| now - seconds))?;
    }

    let write = {
        let mut fleet = app.agents_mut();
        let Some(live) = fleet.get_mut(&node_id) else { return Ok(()) };
        let pending = live.history.observe(node_id, arrival, &rep, transfer);
        live.publish_report(rep);
        pending
    };

    match (write, ssh_ip) {
        (None, None) => Ok(()),
        (work, event) => run_blocking(|| {
            if let Some(HistoryWrite { row, capacity }) = work {
                let writer = app.db.batched()?;
                if let Some(sample) = row {
                    writer.insert_metric(node_id, &sample)?;
                }
                writer.touch_seen(node_id, now, capacity)?;
            }
            if let Some(ip) = event {
                notify_root_login(app, node_id, &ip, now);
            }
            Ok(())
        }),
    }
}

fn notify_root_login(app: &App, node_id: i64, ip: &str, now: i64) {
    if !app.db.read_settings(crate::notify::AlertPolicy::notify_ssh) {
        return;
    }
    if let Ok(Some(node)) = app.db.alert_node(node_id) {
        if (node.probe_extra & 4) != 0
            && node.mute_until <= now
            && crate::notify::group_allowed(app, &node.group)
        {
            crate::notify::emit(
                app,
                "ssh",
                &node.name,
                &node.group,
                format!("SSH root 登录：{}", node.name),
                format!("节点「{}」观察到 root 账号成功通过 SSH 登录，来源 IP {ip}", node.name),
            );
        }
    }
}

struct SessionUpdates<'a> {
    app: &'a Shared,
    node_id: i64,
    retry_tasks: bool,
    location: Option<String>,
}

impl SessionUpdates<'_> {
    fn receive(&mut self, state: &mut ConnState, ip: &str, frame: Message, at: Arrival) {
        let id = self.node_id;
        let packet = Inbound { app: self.app, node_id: id, arrival: at };
        let mut dispatch = |raw: &str| packet.dispatch(ip, raw, state);
        let (kind, outcome) = match frame {
            Message::Text(text) => ("", dispatch(&text)),
            Message::Binary(bytes) if bytes.len() > crate::api::MAX_FRAME => {
                return state.note_issue(id, format_args!("oversized CBOR frame ({} bytes)", bytes.len()));
            }
            Message::Binary(bytes) => ("CBOR ", crate::cbor_wire::decode_to_json_string(&bytes)
                .and_then(|text| dispatch(&text))),
            _ => return,
        };
        match outcome {
            Ok(Some(addr)) => {
                schedule_locate(self.app.clone(), id, addr.clone());
                self.location = Some(addr);
            }
            Err(err) => state.note_issue(id, format_args!("unusable {kind}message: {err:#}")),
            _ => {}
        }
    }

    fn refresh_location(&mut self, state: &mut ConnState, ip: &str) {
        let id = self.node_id;
        if let Some(facts) = state.take_due_hello(Instant::now()) {
            match run_blocking(|| persist_facts(self.app, id, ip, &facts)) {
                Ok(addr) => self.location = addr.or_else(|| self.location.take()),
                Err(err) => state.note_issue(id, format_args!("storing held facts failed: {err:#}")),
            }
        }
        if let Some(addr) = &self.location {
            match run_blocking(|| self.app.db.country_owed(id, addr)) {
                Ok(true) => schedule_locate(self.app.clone(), id, addr.clone()),
                Ok(false) => self.location = None,
                Err(err) => debug!("node {id}: country check failed: {err:#}"),
            }
        }
    }

    async fn tasks(&mut self, ws: &mut WebSocket) -> Result<()> {
        let node_id = self.node_id;
        let result = run_blocking(|| self.app.db.ping_task_frame(node_id));
        let retrying = std::mem::replace(&mut self.retry_tasks, result.is_err());
        match result {
            Ok(frame) => {
                if retrying {
                    info!("node {node_id}: its probe list was read and sent after failing");
                }
                if frame.len() > crate::api::MAX_FRAME {
                    warn!("node {node_id}: probe list ({} bytes) exceeds 64 KiB frame limit", frame.len());
                }
                ws.send(Message::Text(frame.into())).await?;
            }
            Err(err) if retrying => debug!("node {node_id}: reading its probe list failed again: {err:#}"),
            Err(err) => {
                warn!("node {node_id}: reading its probe list failed; retried each heartbeat: {err:#}")
            }
        }
        Ok(())
    }

    async fn config(&self, ws: &mut WebSocket, acknowledged: &str) -> Result<()> {
        let node_id = self.node_id;
        match run_blocking(|| pending_node_config(self.app, node_id, acknowledged)) {
            Ok(Some(frame)) => ws.send(Message::Text(frame.into())).await?,
            Ok(None) => {}
            Err(err) => warn!("node {node_id}: reading node_config failed: {err:#}"),
        }
        Ok(())
    }
}

pub fn push_ping_tasks(app: &App, only: Option<i64>) {
    visit_nodes(&app.agents(), only, |_, agent| {
        let _ = agent.tx.try_send(());
    });
}

fn rpc(method: &str, params: Value) -> Value {
    let mut frame = json!({"jsonrpc": "2.0", "method": method});
    frame["params"] = params;
    frame
}

fn pending_node_config(app: &App, node_id: i64, acknowledged: &str) -> Result<Option<String>> {
    let config = app.db.probe_config(node_id)?;
    Ok(config.and_then(|(raw_targets, flags)| {
        let targets: Vec<_> = raw_targets.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let mut params = json!({
            "watch_targets": targets,
            "enable_route_check": (flags & 1) != 0,
            "enable_unlock_check": (flags & 2) != 0,
            "enable_ssh_audit": (flags & 4) != 0,
            "enable_homelab": (flags & 8) != 0,
        });
        let rev = crate::auth::sha256(&params.to_string());
        (rev != acknowledged).then(|| {
            params["revision"] = Value::String(rev);
            rpc("node_config", params).to_string()
        })
    }))
}

fn enqueue_commands(app: &App, ids: &[i64], message: &str) -> usize {
    let agents = app.agents();
    ids.iter()
        .filter_map(|node| agents.get(node)?.cmd_tx.as_ref())
        .filter(|queue| queue.try_send(message.to_owned()).is_ok())
        .count()
}

pub fn push_reprobe(app: &App, ids: &[i64]) -> usize {
    let frame = rpc("reprobe", json!({})).to_string();
    enqueue_commands(app, ids, &frame)
}

pub fn push_node_config(app: &App, ids: &[i64]) {
    enqueue_commands(app, ids, CONFIG_DIRTY_SIGNAL);
}

pub fn send_ops_exec(
    app: &App,
    node_id: i64,
    session: u64,
    payload_b64: &str,
    sig_b64: &str,
    pubkey_b64: &str,
) -> bool {
    let params = json!({
        "payload_b64": payload_b64,
        "sig_b64": sig_b64,
        "pubkey_b64": pubkey_b64,
    });
    let frame = rpc("ops_exec", params).to_string();
    let agents = app.agents();
    agents
        .get(&node_id)
        .filter(|a| a.session == session)
        .and_then(|a| a.cmd_tx.as_ref())
        .is_some_and(|tx| tx.try_send(frame).is_ok())
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use chrono::{Local, TimeZone};

    use super::*;
    use crate::agent_ws::geo::{iso2_country, parse_ripestat_whois_country};
    use crate::agent_ws::report::{
        IFACE_MAX_BYTES, MAX_CONTAINERS, MAX_DISKS, MAX_GPUS, MAX_PVE_GUESTS, MAX_SMART,
    };
    use crate::db::{Node, NodePatch, PingTask, Span, TrafficPatch};

    fn test_app() -> App {
        App::for_test(Db::memory())
    }

    #[test]
    fn minute_rate_keeps_the_first_baseline_and_resets_on_a_boot_change() {
        let mut anchor = None;
        let mut read = |epoch, seconds, counters, emit| {
            let point = Transfer { epoch, counters, arrival: arrival_sec(seconds) };
            point.rate(&mut anchor, emit)
        };
        assert_eq!(read("a", 0, (10, 40), false), None);
        assert_eq!(read("a", 22, (22, 41), false), None);
        assert_eq!(read("a", 60, (130, 20), true), Some((2, 0)));
        assert_eq!(read("b", 61, (300, 60), true), None);
        assert_eq!(read("b", 121, (360, 240), true), Some((1, 3)));
    }

    #[test]
    fn publishing_reuses_private_storage_and_preserves_inflight_samples() -> Result<()> {
        let mut agent = Agent::new(1, mpsc::channel(1).0);
        agent.publish_report(Report::parse(r#"{"cpu":1}"#)?);
        let slot = Arc::as_ptr(agent.metrics.as_ref().unwrap());
        agent.publish_report(Report::parse(r#"{"cpu":2}"#)?);
        let reading = agent.metrics.clone().unwrap();
        assert_eq!(slot, Arc::as_ptr(&reading));
        agent.publish_report(Report::parse(r#"{"cpu":3}"#)?);
        assert_eq!(reading.figure("cpu").and_then(Number::as_u64), Some(2));
        assert_eq!(agent.metrics_json()["cpu"], 3);
        Ok(())
    }

    #[test]
    fn bounded_reports_validate_discarded_items_and_preserve_clear_semantics() -> Result<()> {
        let disk = json!({"mount": "/", "fs": "ext4", "used": 1, "total": 2});
        let mut disks = vec![disk; MAX_DISKS + 1];
        let report = Report::parse(&json!({"disks": disks}).to_string())?;
        assert_eq!(report.disks().unwrap().len(), MAX_DISKS);
        disks[MAX_DISKS]["used"] = json!("wrong type");
        assert!(Report::parse(&json!({"disks": disks}).to_string()).is_err());

        let mut guests = vec![json!({"vmid": 1}); MAX_PVE_GUESTS + 1];
        let parse_guests = |items: &[Value]| Report::parse(&json!({"pve":{"guests": items}}).to_string());
        assert_eq!(parse_guests(&guests)?.pve().unwrap().guests.len(), MAX_PVE_GUESTS);
        guests[MAX_PVE_GUESTS]["vmid"] = json!(-1);
        assert!(parse_guests(&guests).is_err());

        let cleared = Report::parse(r#"{"disks":[],"routes":[],"zfs":null}"#)?;
        assert!(cleared.disks().unwrap().is_empty());
        assert!(cleared.routes().is_none() && cleared.zfs().is_none());
        assert!(Report::parse("{}")?.disks().is_none());
        assert!(Report::parse(r#"{"disks":null}"#).is_err());
        Ok(())
    }

    fn add_node(app: &App) -> i64 {
        let node = Node { name: "n".into(), traffic_reset_day: 1, ..Node::default() };
        app.db.create_node(&node, &crate::auth::random_token()).unwrap()
    }

    fn connect_node(app: &App) -> (i64, mpsc::Receiver<()>) {
        let id = add_node(app);
        let (tx, rx) = mpsc::channel(4);
        app.agents_mut().insert(id, Agent::new(1, tx));
        (id, rx)
    }

    fn connected() -> (App, i64, mpsc::Receiver<()>, ConnState) {
        let app = test_app();
        let (id, inbox) = connect_node(&app);
        (app, id, inbox, ConnState::default())
    }

    fn arrival_ms(ms: u64) -> Arrival {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let origin = *EPOCH.get_or_init(Instant::now);
        let wall = Local.with_ymd_and_hms(2026, 1, 31, 23, 58, 0).unwrap();
        Arrival::sample(
            origin + Duration::from_millis(ms),
            (wall + chrono::Duration::milliseconds(ms as i64)).with_timezone(&Utc),
        )
    }

    fn arrival_sec(secs: u64) -> Arrival {
        arrival_ms(secs * 1_000)
    }

    fn feed(app: &App, id: i64, st: &mut ConnState, secs: u64, frame: &str) -> Result<Option<String>> {
        Inbound { app, node_id: id, arrival: arrival_sec(secs) }.dispatch("ip", frame, st)
    }

    fn mk_report(boot: &str, rx: i64, tx: i64) -> String {
        rpc("report", json!({
            "boot_id": boot,
            "cpu": 12.5,
            "load": [0.5, 0.4, 0.3],
            "mem_used": 100,
            "net_rx_total": rx,
            "net_tx_total": tx
        })).to_string()
    }

    fn add_probe(app: &App, node_id: i64, name: &str) -> i64 {
        let task = PingTask::fixture(node_id, name, "1.1.1.1:443", "tcp", 60);
        app.db.save_ping_task(&task).unwrap()
    }

    fn mk_ping(task: i64, latency: i64) -> String {
        let reply = json!({"task_id": task, "latency_ms": latency});
        rpc("ping.result", reply).to_string()
    }

    fn recorded_pings(app: &App, id: i64) -> Vec<(i64, i64)> {
        let points = app.db.node_history(id, Span::minutes(0, 60), Some("ping")).unwrap().ping;
        let mut rows = Vec::with_capacity(points.len());
        for point in points {
            let value = serde_json::to_value(point).unwrap();
            rows.push((value["task_id"].as_i64().unwrap(), value["latency"].as_i64().unwrap()));
        }
        rows.sort();
        rows
    }

    fn rx_total(app: &App, id: i64) -> i64 {
        app.db.all_traffic()[&id].total_rx
    }

    #[test]
    fn auth_enlist_release_and_bearer_rules() {
        let app = test_app();
        let tok = crate::auth::random_token();
        let id = app.db.seed_node("n", false, &tok);

        let mk_hdr = |val: &str| {
            let mut h = HeaderMap::new();
            h.insert("authorization", val.parse().unwrap());
            h
        };
        assert_eq!(verify_bearer(&app, &mk_hdr(&format!("Bearer {tok}"))).ok(), Some((id, tok.as_str())));
        assert!(verify_bearer(&app, &HeaderMap::new()).is_err());
        assert!(verify_bearer(&app, &mk_hdr("Bearer wrong")).is_err());
        assert_eq!(bearer(&mk_hdr("Bearer ")), None);

        assert!(register_session(&app, id, &tok).is_some());
        app.db.reset_token(id, &crate::auth::random_token()).unwrap();
        app.agents_mut().remove(&id);
        assert!(register_session(&app, id, &tok).is_none());

        // Stale release must never evict newer session
        let (t1, _) = mpsc::channel(1);
        let (t2, _) = mpsc::channel(1);
        app.agents_mut().insert(id, Agent::new(1, t1));
        app.agents_mut().insert(id, Agent::new(2, t2));
        assert!(unregister_session(&app, id, 1).is_none());
        assert!(app.agents().contains_key(&id));
    }

    #[test]
    fn reports_validation_counters_and_contract_coverage() -> Result<()> {
        let (app, id, _rx, mut st) = connected();
        feed(&app, id, &mut st, 0, &mk_report("b1", 1_000, 500)).unwrap();
        let snap = app.agents()[&id].metrics_json();
        for bad in [
            json!({"load": null}),
            json!({"load": [1, "x", 3]}),
            json!({"cpu": -1}),
            json!([]),
        ] {
            assert!(Report::parse(&bad.to_string())
                .and_then(|r| ingest_report(&app, id, r, arrival_sec(15)))
                .is_err());
            assert_eq!(app.agents()[&id].metrics_json(), snap);
        }

        // Counter saturation & ignoring missing epoch/counters
        let totals = TrafficPatch { total_rx: Some(i64::MAX - 5), ..TrafficPatch::default() };
        app.db.set_traffic(id, &totals)?;
        for (second, count) in [(120, 0), (180, i64::MAX)] {
            let input = json!({"boot_id": "sat", "net_rx_total": count, "net_tx_total": 0});
            ingest_report(&app, id, Report::parse(&input.to_string())?, arrival_sec(second))?;
        }
        assert_eq!(rx_total(&app, id), i64::MAX);

        // Contract check matches Report numeric fields
        let fields: Vec<_> = contract_fields().map(|(key, _)| key).collect();
        for req in ["uptime", "mem_total", "swap_total", "disk_total", "boot_id", "net_rx_total"] {
            assert!(fields.contains(&req));
        }
        let mut names = Report::default().numeric_entries().map(|(key, _)| key).to_vec();
        let mut covered = fields;
        covered.retain(|key| !matches!(*key,
            "boot_id" | "load" | "disks" | "containers" | "gpus" | "smart" | "routes"
                | "services" | "unlocks" | "pve" | "ups" | "zfs"
        ));
        for keys in [&mut names, &mut covered] {
            keys.sort_unstable();
        }
        assert_eq!(names, covered);
        Ok(())
    }

    #[test]
    fn typed_minutes_keep_sparse_means_peaks_and_latest_live_values() -> Result<()> {
        let (app, node, _rx, mut state) = connected();
        for (second, params) in [
            (0, json!({"cpu": 30, "mem_used": 12, "mem_total": 42, "net_rx": 800})),
            (30, json!({"temp": 42, "cpu_steal": 4, "net_tx": 700})),
            (60, json!({"cpu": 12, "mem_used": 15, "net_rx": 55, "net_tx": 88})),
        ] {
            let frame = json!({"method": "report", "params": params});
            feed(&app, node, &mut state, second, &frame.to_string())?;
        }
        app.db.commit_batch();
        let rows = app.db.metrics(node, Span::minutes(0, 60))?;
        let [row] = rows.as_slice() else { panic!("expected one complete minute") };
        let agents = app.agents();
        assert_eq!(agents[&node].interval(), Some(30));
        assert_eq!(agents[&node].reported_at(), Some(arrival_sec(60).at.timestamp()));
        drop(agents);
        assert_eq!(row["cpu"], 21.0);
        assert_eq!(row["cpu_max"], 30.0);
        assert_eq!(row["mem_used"], 14);
        assert_eq!(row["cpu_steal"], 4.0);
        assert_eq!(row["temp"], 42.0);
        assert_eq!(row["net_rx"], 55);
        assert_eq!(row["net_tx"], 88);
        assert_eq!(row["net_rx_max"], 800);
        assert_eq!(row["net_tx_max"], 700);
        assert_eq!(app.db.node(node)?.unwrap().mem_total, 42);
        assert_eq!(app.agents()[&node].metrics_json()["cpu"], 12);
        Ok(())
    }

    #[test]
    fn config_ack_suppresses_only_the_matching_revision() -> Result<()> {
        let app = test_app();
        let node = add_node(&app);
        let update = |flags| app.db.update_node(node, &NodePatch {
            watch_targets: Some("dns, , http ".into()),
            probe_extra: Some(flags),
            ..Default::default()
        });
        assert!(update(5)?);
        let raw = pending_node_config(&app, node, "")?.unwrap();
        let frame: Value = serde_json::from_str(&raw)?;
        let params = &frame["params"];
        assert_eq!(params["watch_targets"], json!(["dns", "http"]));
        assert_eq!(params["enable_route_check"], true);
        assert_eq!(params["enable_unlock_check"], false);
        assert_eq!(params["enable_ssh_audit"], true);
        assert_eq!(params["enable_homelab"], false);
        let ack = params["revision"].as_str().unwrap();
        assert!(pending_node_config(&app, node, ack)?.is_none());
        assert!(update(13)?);
        assert!(pending_node_config(&app, node, ack)?.is_some());
        Ok(())
    }

    #[test]
    fn minute_aggregation_traffic_booking_and_teardown() -> Result<()> {
        let (app, id, _rx, mut st) = connected();
        let task = add_probe(&app, id, "p1");

        for sec in 0..60 {
            feed(&app, id, &mut st, sec, &mk_report("b1", 1_000 + sec as i64 * 100, 0))?;
        }
        assert_eq!(rx_total(&app, id), 0);
        assert!(app.db.metrics(id, Span::minutes(0, 60))?.is_empty());

        feed(&app, id, &mut st, 60, &mk_report("b1", 7_000, 0))?;
        assert_eq!(rx_total(&app, id), 5_900);
        assert_eq!(app.db.metrics(id, Span::minutes(0, 60))?.len(), 1);

        // Held reading & pings flush on teardown
        feed(&app, id, &mut st, 70, &mk_report("b1", 9_000, 0))?;
        feed(&app, id, &mut st, 71, &mk_ping(task, 33))?;
        let ended = unregister_session(&app, id, 1).expect("session was live");
        teardown_session(&app, id, Some(&ended), &mut st);
        assert_eq!(rx_total(&app, id), 8_000);
        assert_eq!(recorded_pings(&app, id), vec![(task, 33)]);
        Ok(())
    }

    #[test]
    fn flushing_one_node_leaves_other_pending_counters_untouched() -> Result<()> {
        let app = test_app();
        let (first, _first_rx) = connect_node(&app);
        let (second, _second_rx) = connect_node(&app);
        for id in [first, second] {
            let mut connection = ConnState::default();
            for (at, rx) in [(0, 200), (5, 800)] {
                feed(&app, id, &mut connection, at, &mk_report("same-boot", rx, 20))?;
            }
        }
        book_held(&app, Some(first));
        book_held(&app, Some(first));
        assert_eq!(rx_total(&app, first), 600);
        assert_eq!(rx_total(&app, second), 0);
        book_held(&app, None);
        assert_eq!(rx_total(&app, second), 600);
        assert_eq!(rx_total(&app, first), 600);
        Ok(())
    }

    #[test]
    fn holding_readings_matches_immediate_booking_and_recovers_on_rollback() -> Result<()> {
        let app = test_app();
        let (held, immediate) = (add_node(&app), add_node(&app));
        app.db
            .update_nodes(
                &[held, immediate],
                &NodePatch { traffic_reset_time: Some(17), ..Default::default() },
            )?;
        for sec in 0..200u64 {
            let (ep, rx, tx) = if sec < 150 {
                ("a", 10_000 + sec as i64 * 1000, 5_000 + sec as i64 * 300)
            } else {
                ("b", 100 + (sec - 150) as i64 * 700, 50 + (sec - 150) as i64 * 200)
            };
            let arr = arrival_sec(sec);
            let sample = Transfer { epoch: ep, counters: (rx, tx), arrival: arr };
            record_reading(&app, held, &sample, None)?;
            app.db.accumulate(immediate, sample.ledger(), None)?;
        }
        book_held(&app, Some(held));
        assert_eq!(app.db.stored_traffic(held), app.db.stored_traffic(immediate));

        // Rollback recovery
        let (rb_id, _rx) = connect_node(&app);
        let mut st = ConnState::default();
        feed(&app, rb_id, &mut st, 0, &mk_report("rb-a", 1_000, 0))?;
        app.db.execute_for_test(
            "CREATE TRIGGER fail_m BEFORE INSERT ON metric BEGIN SELECT RAISE(ROLLBACK, 'full'); END",
        );
        assert!(feed(&app, rb_id, &mut st, 60, &mk_report("rb-a", 5_000, 0)).is_err());
        app.db.execute_for_test("DROP TRIGGER fail_m");
        feed(&app, rb_id, &mut st, 70, &mk_report("rb-b", 100, 0))?;
        assert_eq!(rx_total(&app, rb_id), 4_000);
        Ok(())
    }

    #[test]
    fn sticky_fields_spacing_geo_and_extended_telemetry_roundtrip() -> Result<()> {
        let (app, id, _rx, mut st) = connected();

        // Sticky fields survive dropped & refused reports
        let mut send = |ms, params: Value| {
            let frame = json!({"method":"report", "params": params}).to_string();
            Inbound { app: &app, node_id: id, arrival: arrival_ms(ms) }.dispatch("ip", &frame, &mut st)
        };
        for (millis, cpu, counter, extra) in [
            (0, 1.0, 10, json!({
                "boot_id": "b1", "iface": "eth0", "mem_total": 1000,
                "swap_total": 0, "disk_total": 5000,
            })),
            (200, 2.0, 20, json!({"disk_total": 6000})),
            (1_000, 3.0, 30, json!({"iface": "x".repeat(IFACE_MAX_BYTES + 5)})),
        ] {
            let mut params = extra;
            params["cpu"] = json!(cpu);
            params["net_rx_total"] = json!(counter);
            params["net_tx_total"] = json!(counter);
            send(millis, params)?;
        }
        let live = app.agents()[&id].metrics_json();
        assert_eq!(live["disk_total"], 6000);
        assert_eq!(live["iface"], "eth0");
        assert_eq!(live["boot_id"], "b1");

        assert!(send(2_000, json!({"mem_total": 2000, "cpu": "bad"})).is_err());
        assert_eq!(app.agents()[&id].metrics_json(), live);
        send(3_000, json!({"cpu": 4.0})).unwrap();
        assert_eq!(app.agents()[&id].metrics_json()["mem_total"], 2000);

        // Geo IP & RIR WHOIS parsing
        assert!(!public("10.0.0.1".parse().unwrap()));
        assert!(!public("100.64.0.1".parse().unwrap()));
        assert!(!public("198.18.0.1".parse().unwrap()));
        assert!(public("1.1.1.1".parse().unwrap()));
        assert!(public("2401:b60:1c::5".parse().unwrap()));
        assert_eq!(
            pick_lookup_ip("198.51.100.77", "192.168.1.5", "2409:8a1e::5").map(|a| a.to_string()),
            Some("2409:8a1e::5".into())
        );
        assert_eq!(iso2_country(" jp\n").as_deref(), Some("JP"));
        assert_eq!(iso2_country("USA"), None);
        assert_eq!(
            parse_ripestat_whois_country(
                r#"{"data":{"records":[[{"key":"country","value":"SG"}]]}}"#
            )
            .as_deref(),
            Some("SG")
        );

        // Extended caps & CBOR decode + ops/config/ssh_event
        fn inventory(count: usize, item: impl Fn(usize) -> Value) -> Vec<Value> {
            (0..count).map(item).collect()
        }
        let mut payload = json!({
            "boot_id": "b2", "cpu": 10.0, "ssh_alert_ip": "198.51.100.200",
            "net_rx_total": 100, "net_tx_total": 100
        });
        payload["disks"] = Value::Array(inventory(20, |i| json!({"mount": format!("/d{i}<x>"), "fs": "ext4", "total": 100u64, "used": 50u64})));
        payload["containers"] = Value::Array(inventory(40, |i| json!({"name": format!("c{i}"), "image": "img", "state": "running", "status": "Up", "cpu": 1.0, "mem": 10u64})));
        payload["gpus"] = Value::Array(inventory(12, |i| json!({"name": format!("g{i}"), "util": 120.0, "mem_used": 1u64, "mem_total": 2u64, "temp": 50.0, "power_w": 100.0})));
        payload["smart"] = Value::Array(inventory(20, |i| json!({"device": format!("nvme{i}"), "model": "m", "health": "ok", "temp": 40.0, "wear_pct": 120})));
        let extended = rpc("report", payload);
        let cbor = crate::cbor_wire::encode(&extended);
        let decoded = crate::cbor_wire::decode_to_json_string(&cbor).unwrap();
        feed(&app, id, &mut st, 10, &decoded).unwrap();
        let m = app.agents()[&id].metrics_json();
        assert_eq!(m["disks"].as_array().unwrap().len(), MAX_DISKS);
        assert_eq!(m["containers"].as_array().unwrap().len(), MAX_CONTAINERS);
        assert_eq!(m["gpus"].as_array().unwrap().len(), MAX_GPUS);
        assert_eq!(m["gpus"][0]["util"], 100.0);
        assert_eq!(m["smart"].as_array().unwrap().len(), MAX_SMART);
        assert_eq!(m["smart"][0]["wear_pct"], 100);
        assert!(m.get("ssh_alert_ip").is_none());

        // Ops command & node config
        let (tx, _rx2) = mpsc::channel(2);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        app.agents_mut().insert(id, Agent::with_cmd(5, tx, cmd_tx));
        st.session_id = Some(5);
        push_node_config(&app, &[id]);
        assert_eq!(cmd_rx.try_recv().unwrap(), CONFIG_DIRTY_SIGNAL);
        let (wtx, mut wrx) = tokio::sync::oneshot::channel();
        app.fleet.replies.lock().unwrap().insert((id, 5, "r1".into()), wtx);
        assert!(send_ops_exec(&app, id, 5, "p", "s", "k"));
        assert!(cmd_rx.try_recv().unwrap().contains("ops_exec"));
        feed(
            &app,
            id,
            &mut st,
            12,
            &json!({"method":"ops_result","params":{"req_id":"r1","ok":true,"data":{"ok":1}}}).to_string(),
        )
        .unwrap();
        assert!(wrx.try_recv().unwrap().ok);

        // SSH event ack & dedup
        let ev = json!({"method":"ssh_event","params":{"id":"aaaaaaaaaaaaaaaaaaaaaa","ip":"198.51.100.200"}}).to_string();
        feed(&app, id, &mut st, 15, &ev).unwrap();
        assert_eq!(st.pending_ssh_ack.take().as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaa"));
        Ok(())
    }
}
