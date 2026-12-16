//! Live agent session registry, JSON-RPC/CBOR frame dispatch, traffic booking,
//! and outbound push helpers.

use crate::api::endpoint::*;
use std::{
    borrow::Cow,
    collections::HashMap,
    net::IpAddr,
    sync::{atomic::{AtomicU64, Ordering}, Arc, MutexGuard},
    time::{Duration, Instant},
};

use anyhow::{ensure, Result};
use chrono::DateTime;
use serde_json::Number;
pub(crate) use wire_codec::SignedCommand;
use tokio::sync::{mpsc, mpsc::Sender};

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
#[derive(Clone, Copy)]
struct Arrival {
    tick: Instant,
    at: DateTime<Utc>,
}

impl Arrival {
    fn now() -> Self {
        Self { tick: Instant::now(), at: Utc::now() }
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
        let tick = self.arrival.tick;
        let Some(previous) = slot.as_mut().filter(|p| p.epoch == self.epoch) else {
            *slot = Some(self.save(tick));
            return None;
        };
        emit.then(|| {
            let elapsed = tick.saturating_duration_since(previous.arrival);
            let seconds = elapsed.as_secs_f64().max(1.0);
            let (rx, tx) = self.growth(previous.counters);
            previous.arrival = tick;
            previous.counters = self.counters;
            ((rx as f64 / seconds) as i64, (tx as f64 / seconds) as i64)
        })
    }
}

struct Cadence {
    first: Instant,
    latest: Arrival,
    gaps: u32,
}

#[derive(Default)]
struct MinuteState {
    anchor: Option<Transfer<String, Instant>>,
    rollup: MinuteRollup,
    cadence: Option<Cadence>,
}

struct HistoryWrite {
    capacity: [Option<i64>; 3],
    row: Option<MetricSample>,
}

pub(crate) struct Agent {
    pub(crate) session: u64,
    tx: Sender<()>,
    pub(crate) cmd_tx: Option<Sender<String>>,
    pub(crate) path: Option<crate::path_probe::Participant>,
    pub(crate) ops_identity: Option<OpsIdentity>,
    pub(crate) metrics: Option<Arc<Report>>,
    history: MinuteState,
}

impl Agent {
    // Hand the receiver back to the owner that installed this generation.
    // Refresh pulses coalesce on a single slot in production; fixtures can
    // observe several queued pulses without running a WebSocket.
    pub(crate) fn attach(
        app: &App, id: i64, session: u64, slots: usize, cmd_tx: Option<Sender<String>>,
    ) -> mpsc::Receiver<()> {
        let (tx, inbox) = mpsc::channel(slots);
        let live = Agent {
            session, tx, cmd_tx, path: None, ops_identity: None, metrics: None,
            history: MinuteState::default(),
        };
        app.agents_mut().insert(id, live);
        inbox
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
}

impl MinuteState {
    // Fold the boundary sample into the outgoing minute. Only first sightings
    // and minute boundaries transfer owned work to the SQLite writer.
    fn observe(
        &mut self, node: i64, when: Arrival, report: &Report, transfer: Option<Transfer<&str>>,
    ) -> Option<HistoryWrite> {
        let first = self.cadence.is_none();
        let span = self.cadence.get_or_insert_with(|| {
            verify_contract(node, report);
            Cadence { first: when.tick, latest: when, gaps: 0 }
        });
        span.gaps = span.gaps.saturating_add(u32::from(!first));
        let emit = std::mem::replace(&mut span.latest, when).minute() != when.minute();
        self.rollup.fold(report);
        let rate = transfer.and_then(|point| point.rate(&mut self.anchor, emit));
        let row = emit.then(|| std::mem::take(&mut self.rollup).finish(
            when.minute() * 60, rate.unwrap_or_else(|| report.instantaneous_rates()),
        ));
        (first || emit).then(|| HistoryWrite { capacity: report.capacities(), row })
    }
}

type Ledger = HashMap<i64, Reading>;

#[derive(Clone)]
pub(crate) struct Reading {
    transfer: Transfer<String>,
    booted_at: Option<i64>,
    booked: bool,
    next_reset: i64,
}

// A sample can be held, start a fresh baseline, or close the prior
// interval. Only a counter restart may require both writes.
enum Booking {
    Hold,
    Baseline,
    Close { restart: bool },
}

impl Reading {
    fn transition(&self, incoming: &Transfer<&str>) -> Booking {
        let last = &self.transfer;
        let restart = incoming.epoch != last.epoch
            || incoming.counters.0 < last.counters.0
            || incoming.counters.1 < last.counters.1;
        let boundary = incoming.arrival.minute() != last.arrival.minute();
        match self.booked {
            true if restart || boundary => Booking::Baseline,
            false if restart || boundary || incoming.arrival.at.timestamp() >= self.next_reset =>
                Booking::Close { restart },
            _ => Booking::Hold,
        }
    }

    fn book(&self, app: &App, node: i64) -> Result<i64> {
        app.db.accumulate(node, self.transfer.ledger(), self.booted_at).map(|total| total.next_reset)
    }

    // A delayed DB result must never mark a replacement sample as written.
    fn confirm(&self, held: &mut Ledger, node: i64, reset: Option<i64>) {
        let same = held.get_mut(&node).filter(|r| r.transfer.arrival.tick == self.transfer.arrival.tick);
        if let Some(current) = same {
            current.booked = true;
            current.next_reset = reset.unwrap_or(current.next_reset);
        }
    }
}

// All admission clocks are non-sliding. Single-event streams use a
// budget of one so a rejected frame never postpones the next opening.
#[derive(Default)]
struct ConnState {
    hello: WindowBudget,
    reports: WindowBudget,
    ssh: WindowBudget,
    deferred_hello: Option<Value>,
    probe_budget: WindowBudget,
    warned_bad: bool,
    session_id: Option<u64>,
    retry_tasks: bool,
    location: Option<String>,
    acked_rev: String,
    pending_ssh_ack: Option<String>,
    buffered_pings: Vec<(i64, i64, i64)>,
    sticky: Sticky,
}

impl ConnState {
    fn take_due_hello(&mut self, tick: Instant) -> Option<Value> {
        self.deferred_hello.as_ref()?;
        self.hello.admit(tick, HELLO_MIN_GAP, 1).then(|| self.deferred_hello.take()).flatten()
    }

    fn note_issue(&mut self, node_id: i64, msg: impl std::fmt::Display) {
        match std::mem::replace(&mut self.warned_bad, true) {
            true => debug!("node {node_id}: {msg}"),
            false => warn!("node {node_id}: {msg}; more of these on this connection are logged at debug"),
        }
    }

    fn finish_minute(&mut self, app: &App, node: i64, minute: i64) {
        let pending = self.buffered_pings.first().map(|(_, at, _)| Arrival::bucket(*at));
        if pending.is_some_and(|bucket| bucket != minute) {
            if let Err(error) = run_blocking(|| self.flush_pings(app, node)) {
                self.note_issue(node, format_args!("filing probe results failed: {error:#}"));
            }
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

input_models! { @borrowed RpcEnvelope<'a> {
    method: Cow<'a, str>,
    params: Option<&'a RawValue>,
} }

pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").filter(|tok| !tok.is_empty())
}

fn verify_bearer<'h>(app: &App, headers: &'h HeaderMap) -> Result<(i64, &'h str), &'static str> {
    let token = bearer(headers).ok_or("missing token")?;
    let node = app.db.node_by_token(token).ok().flatten().ok_or("invalid token")?;
    Ok((node, token))
}

pub async fn upgrade_agent<const ECHO_ONLY: bool>(
    (State(app), ConnectInfo(peer), headers): PeerRequest,
    upgrade: WebSocketUpgrade,
) -> ApiResult {
    let (node_id, token) = verify_bearer(&app, &headers)
        .map_err(|reason| crate::api::answer(StatusCode::UNAUTHORIZED, reason))?;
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
        return Ok(upgrade.on_upgrade(|_| async {}));
    }

    let token = token.to_owned();
    Ok(bounded_socket(upgrade).on_upgrade(move |ws| async move {
        observe(&app);
        let peer = Peer {
            app: &app, id: node_id, address: address.to_string(),
            trusted_peer, state: ConnState::default(),
        };
        if let Err(err) = peer.serve(&token, ws).await {
            debug!("node {node_id} disconnected: {err:#}");
        }
    }))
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
    let (outbound, commands) = mpsc::channel(32);
    let tasks = Agent::attach(app, id, session, 1, Some(outbound));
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
    map.get(&node_id).filter(|agent| agent.session == sid)?;
    map.remove(&node_id)
}

fn teardown_session(app: &App, node_id: i64, dropped: Option<&Agent>, state: &mut ConnState) {
    if let Some(sid) = state.session_id {
        crate::db::lock(&app.fleet.replies).retain(|(nid, tag, _), _| (*nid, *tag) != (node_id, sid));
    }
    if dropped.is_some() || app.agents().contains_key(&node_id) {
        if let Err(err) = state.flush_pings(app, node_id) {
            warn!("node {node_id}: filing its last probe results failed: {err:#}");
        }
    }
    let last = dropped.and_then(|agent| {
        book_held(app, Some(node_id));
        Some((agent, agent.reported_at()?))
    });
    if let Some((agent, seen)) = last {
        let capacity = agent.metrics.as_deref().map(Report::capacities).unwrap_or_default();
        if let Err(err) = app.db.record_report(node_id, seen, capacity, None) {
            warn!("node {node_id}: recording when it was last seen failed: {err:#}");
        }
    }
}

// Frame handling, deferred work and acknowledgements have one owner for
// the lifetime of a transport, including teardown after a failed send.
struct Peer<'a> {
    app: &'a Shared,
    id: i64,
    address: String,
    trusted_peer: Option<IpAddr>,
    state: ConnState,
}

impl Peer<'_> {
    async fn serve(mut self, credential: &str, ws: WebSocket) -> Result<()> {
        let (app, id) = (self.app, self.id);
        let Some(inbox) = run_blocking(|| register_session(app, id, credential)) else { return Ok(()) };
        info!("node {id} connected from {}", self.address);
        let session = inbox.session;
        self.state.session_id = Some(session);
        let outcome = self.pump(ws, inbox).await;

        let closed = unregister_session(app, id, session);
        app.path_probes.disconnect((id, session));
        if closed.is_some() {
            info!("node {id} went offline");
        }
        run_blocking(|| teardown_session(app, id, closed.as_ref(), &mut self.state));
        outcome
    }

    async fn pump(&mut self, mut ws: WebSocket, inbox: Inbox) -> Result<()> {
        let Inbox { session, mut tasks, mut commands } = inbox;
        let mut hb = tokio::time::interval(HEARTBEAT_EVERY);
        hb.tick().await;
        let mut last_activity = Instant::now();
        let route = (self.id, session);

        Self::send(&mut ws, Some(capabilities_frame())).await?;
        self.sync(&mut ws, true).await?;

        loop {
            tokio::select! {
                request = tasks.recv() => {
                    if request.is_none() { return Ok(()); }
                    self.tasks(&mut ws).await?;
                },
                Some(frame) = commands.recv() => {
                    if frame == CONFIG_DIRTY_SIGNAL {
                        self.sync(&mut ws, false).await?;
                    } else if let Some(out) = self.app.path_probes.outbound(route, frame) {
                        ws.send(Message::Text(out.into())).await?;
                    }
                },
                _ = hb.tick() => {
                    let idle = last_activity.elapsed();
                    ensure!(idle <= SILENCE_LIMIT, "silent for {}s", idle.as_secs());
                    self.refresh_location();
                    self.sync(&mut ws, self.state.retry_tasks).await?;
                    if let Some(addr) = self.trusted_peer {
                        crate::ddns::observe_peer(self.app, self.id, addr);
                    }
                    ws.send(Message::Ping(Vec::new().into())).await?;
                },
                msg = ws.recv() => {
                    let frame = match msg.transpose()? {
                        None | Some(Message::Close(_)) => return Ok(()),
                        Some(data) => data,
                    };
                    let stamp = Arrival::now();
                    last_activity = stamp.tick;
                    self.receive(frame, stamp);
                },
            }
            if let Some(ev_id) = self.state.pending_ssh_ack.take() {
                let ack = json!({"method": "ssh_event_ack", "params": {"id": ev_id}});
                Self::send(&mut ws, Some(ack.to_string())).await?;
            }
        }
    }

    fn receive(&mut self, frame: Message, at: Arrival) {
        let id = self.id;
        let packet = Inbound::new(self.app, id, at);
        let mut dispatch = |raw: &str| packet.dispatch(&self.address, raw, &mut self.state);
        let (kind, outcome) = match frame {
            Message::Text(text) => ("", dispatch(&text)),
            Message::Binary(bytes) if bytes.len() > crate::api::MAX_FRAME => {
                return self.state.note_issue(id, format_args!("oversized CBOR frame ({} bytes)", bytes.len()));
            }
            Message::Binary(bytes) => ("CBOR ", crate::cbor_wire::decode_to_json_string(&bytes)
                .and_then(|text| dispatch(&text))),
            _ => return,
        };
        match outcome {
            Ok(Some(addr)) => {
                schedule_locate(self.app, id, &addr);
                self.state.location = Some(addr);
            }
            Err(err) => self.state.note_issue(id, format_args!("unusable {kind}message: {err:#}")),
            _ => {}
        }
    }

    fn refresh_location(&mut self) {
        let id = self.id;
        if let Some(facts) = self.state.take_due_hello(Instant::now()) {
            match run_blocking(|| persist_facts(self.app, id, &self.address, &facts)) {
                Ok(addr) => self.state.location = addr.or_else(|| self.state.location.take()),
                Err(err) => self.state.note_issue(id, format_args!("storing held facts failed: {err:#}")),
            }
        }
        if let Some(addr) = &self.state.location {
            match run_blocking(|| self.app.db.country_owed(id, addr)) {
                Ok(true) => schedule_locate(self.app, id, addr),
                Ok(false) => self.state.location = None,
                Err(err) => debug!("node {id}: country check failed: {err:#}"),
            }
        }
    }

    async fn send(ws: &mut WebSocket, frame: Option<String>) -> Result<()> {
        match frame {
            Some(payload) => ws.send(Message::Text(payload.into())).await.map_err(Into::into),
            None => Ok(()),
        }
    }

    async fn tasks(&mut self, ws: &mut WebSocket) -> Result<()> {
        let node = self.id;
        let tasks = run_blocking(|| self.app.db.ping_task_frame(node));
        let retry = std::mem::replace(&mut self.state.retry_tasks, tasks.is_err());
        let frame = tasks.inspect(|text| {
            if retry {
                info!("node {node}: its probe list was read and sent after failing");
            }
            if text.len() > MAX_FRAME {
                warn!("node {node}: probe list ({} bytes) exceeds 64 KiB frame limit", text.len());
            }
        }).inspect_err(|err| match retry {
            true => debug!("node {node}: reading its probe list failed again: {err:#}"),
            false => warn!("node {node}: reading its probe list failed; retried each heartbeat: {err:#}"),
        });
        Self::send(ws, frame.ok()).await
    }

    async fn sync(&mut self, ws: &mut WebSocket, include_tasks: bool) -> Result<()> {
        if include_tasks {
            self.tasks(ws).await?;
        }
        let node = self.id;
        let pending = run_blocking(|| pending_node_config(self.app, node, &self.state.acked_rev))
            .inspect_err(|err| warn!("node {node}: reading node_config failed: {err:#}"));
        Self::send(ws, pending.ok().flatten()).await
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

impl<'a> Inbound<'a> {
    fn new(app: &'a App, node_id: i64, arrival: Arrival) -> Self {
        Self { app, node_id, arrival }
    }

    fn dispatch(&self, conn_ip: &str, raw: &str, state: &mut ConnState) -> Result<Option<String>> {
        let Self { app, node_id, arrival } = *self;
        let RpcEnvelope { method, params } = serde_json::from_str(raw)?;
        let params = params.map_or("null", RawValue::get);
        let method = method.as_ref();
        // A path response is tied to the active session, not a minute.
        if matches!(method, "path_capability" | "path_result") {
            let peer = state.session_id.map(|sid| (node_id, sid));
            if let Some(peer) = peer {
                match method {
                    "path_capability" => crate::path_probe::advertise(app, peer, serde_json::from_str(params)?),
                    _ => app.path_probes.complete(peer, serde_json::from_str(params)?),
                }
            }
            return Ok(None);
        }

        state.finish_minute(app, node_id, arrival.minute());
        let parse_val = || serde_json::from_str::<Value>(params);
        match method {
            "hello" => return self.hello(state, conn_ip, params),
            "report" => self.report(state, params)?,
            "ping.result" | "ping" if state.probe_budget.admit(arrival.tick, PROBE_WINDOW, PROBE_CAP) => {
                self.ping(parse_val()?, state)?;
            }
            "ping.result" | "ping" => state.note_issue(node_id, format_args!(
                "more than {PROBE_CAP} probe results within {PROBE_WINDOW:?} were dropped"
            )),
            "ssh_event" if !state.ssh.admit(arrival.tick, REPORT_MIN_GAP, 1) => {}
            "ssh_event" => self.login_event(state, parse_val()?)?,
            "node_config_ack" => {
                let ack = parse_val()?;
                let valid = |s: &&str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
                if let Some(revision) = ack["revision"].as_str().filter(valid) {
                    revision.clone_into(&mut state.acked_rev);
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
                if let Some(sid) = state.session_id.filter(|_| (1..=64).contains(&reply.req_id.len())) {
                    let key = (node_id, sid, reply.req_id.clone());
                    let waiter = db::lock(&app.fleet.replies).remove(&key);
                    if let Some(target) = waiter {
                        let _ = target.send(reply);
                    }
                }
            }
            other => debug!("node {node_id} sent unknown method {other:?}"),
        }
        Ok(None)
    }

    fn hello(&self, state: &mut ConnState, peer: &str, raw: &str) -> Result<Option<String>> {
        let Self { app, node_id, arrival } = *self;
        let admitted = state.hello.admit(arrival.tick, HELLO_MIN_GAP, 1);
        if admitted {
            state.deferred_hello = None;
            let facts = serde_json::from_str(raw)?;
            return run_blocking(|| persist_facts(app, node_id, peer, &facts));
        }
        debug!("node {node_id}: a hello within {HELLO_MIN_GAP:?} of the last was held");
        state.deferred_hello = Some(serde_json::from_str(raw)?);
        Ok(None)
    }

    fn ingest(&self, mut rep: Report) -> Result<()> {
        let Self { app, node_id, arrival } = *self;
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
                    app.db.record_report(node_id, now, capacity, row.as_ref())?;
                }
                if let Some(ip) = event {
                    notify_root_login(app, node_id, &ip, now);
                }
                Ok(())
            }),
        }
    }

    fn report(&self, state: &mut ConnState, raw: &str) -> Result<()> {
        if state.reports.admit(self.arrival.tick, REPORT_MIN_GAP, 1) {
            return self.ingest(state.sticky.decode(raw)?);
        }
        state.sticky.remember(raw);
        debug!("node {}: a report within {REPORT_MIN_GAP:?} of the last was dropped", self.node_id);
        Ok(())
    }

    // Persist and notify on the same blocking lane. A repeated event still
    // receives its acknowledgement, but a failed write must never be acked.
    fn login_event(&self, state: &mut ConnState, event: Value) -> Result<()> {
        let id = event["id"].as_str().filter(|s| url_id(s, 22));
        let ip = event["ip"].as_str().and_then(|s| s.parse::<IpAddr>().ok());
        id.zip(ip).map_or(Ok(()), |(key, source)| {
            let Self { app, node_id, arrival } = *self;
            let now = arrival.at.timestamp();
            let address = source.to_string();
            run_blocking(|| app.db.record_ssh_event(node_id, key, &address, now).map(|fresh| {
                if fresh {
                    notify_root_login(app, node_id, &address, now);
                }
                state.pending_ssh_ack = Some(key.to_owned());
            }))
        })
    }

    fn ping(&self, params: Value, state: &mut ConnState) -> Result<()> {
        let Self { app, node_id, arrival } = *self;
        let number = |key: &str| params.get(key)?.as_i64();
        let task = number("task_id").filter(|id| *id > 0);
        let Some((task_id, latency)) = task.zip(number("latency_ms")) else { return Ok(()) };
        let now = arrival.at.timestamp();
        state.buffered_pings.push((task_id, now, latency));

        let meta = [
            number("status_code").filter(|v| (0..=999).contains(v)),
            number("cert_days").filter(|v| (-36_500..=36_500).contains(v)),
            number("jitter_ms").filter(|v| (0..=60_000).contains(v)),
        ];
        let chain = params.get("chain_ok").and_then(Value::as_bool);
        let details = meta.iter().any(Option::is_some).then_some(meta);
        let source = db::ProbeOrigin { node: node_id, task: task_id };
        match (details, chain) {
            (None, None) => Ok(()),
            (details, chain) => run_blocking(|| {
                if let Some(fields) = details {
                    if let Err(err) = app.db.update_ping_task_meta(&source, fields) {
                        state.note_issue(node_id, format_args!("updating probe metadata failed: {err:#}"));
                    }
                }
                chain.map_or(Ok(()), |ok| source.check_chain(app, ok, now))
            }),
        }
    }
}

impl db::ProbeOrigin {
    fn check_chain(&self, app: &App, ok: bool, now: i64) -> Result<()> {
        if app.db.apply_chain_alert(self, ok, now)? {
            if let Some(node) = app.db.alert_node(self.node)? {
                crate::notify::emit(
                    app, "cert", &node.name, &node.group,
                    format!("TLS 证书链不完整：{}", node.name),
                    format!("节点「{}」的 HTTP 拨测任务 #{} 未通过 TLS 证书链校验", node.name, self.task),
                );
            }
        }
        Ok(())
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

fn lock_readings(app: &App) -> MutexGuard<'_, Ledger> {
    let mut map = db::lock(&app.fleet.pending);
    if app.db.batch_lost() {
        map.values_mut().for_each(|reading| reading.booked = false);
    }
    map
}

// Check the rollback generation under the same lock as the confirmation.
fn confirm_batch(app: &App, generation: u64, write: impl FnOnce(&mut Ledger)) {
    let mut held = lock_readings(app);
    if app.db.rollback_gen() == generation {
        write(&mut held);
    }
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
                Booking::Baseline => (None, true, last.next_reset),
                Booking::Close { restart } => (Some(last.clone()), restart, last.next_reset),
            },
        }
    };

    let gen_snap = app.db.rollback_gen();
    if let Some(prev) = pending {
        reset_ts = run_blocking(|| prev.book(app, node_id))?;
        if should_book_now {
            // Preserve the first successful write even if the reboot sample fails.
            confirm_batch(app, gen_snap, |held| prev.confirm(held, node_id, Some(reset_ts)));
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
    if !todo.is_empty() {
        let generation = app.db.rollback_gen();
        todo.retain(|(id, reading)| {
            reading.book(app, *id)
                .inspect_err(|err| warn!("node {id}: booking its last reading failed: {err:#}"))
                .is_ok()
        });
        if !todo.is_empty() {
            confirm_batch(app, generation, |held| {
                for (id, reading) in todo {
                    reading.confirm(held, id, None);
                }
            });
        }
    }
}

fn notify_root_login(app: &App, node_id: i64, ip: &str, now: i64) {
    let enabled = app.db.read_settings(crate::notify::AlertPolicy::notify_ssh);
    if let Some(node) = enabled.then(|| app.db.alert_node(node_id).ok().flatten()).flatten() {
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

pub(crate) fn push_ping_tasks(app: &App, only: Option<i64>) {
    visit_nodes(&app.agents(), only, |_, agent| { let _ = agent.tx.try_send(()); });
}

fn rpc(method: &str, params: Value) -> Value {
    let mut frame = json!({"jsonrpc": "2.0", "method": method});
    frame["params"] = params;
    frame
}

fn pending_node_config(app: &App, node_id: i64, acknowledged: &str) -> Result<Option<String>> {
    let config = app.db.probe_config(node_id)?;
    Ok(config.and_then(|(raw_targets, flags)| {
        let targets: Vec<_> = crate::csv_items(&raw_targets).collect();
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

pub(crate) fn send_ops_exec(app: &App, (node_id, session): (i64, u64), command: &SignedCommand) -> bool {
    let frame = rpc("ops_exec", json!(command)).to_string();
    let agents = app.agents();
    agents
        .get(&node_id)
        .filter(|a| a.session == session)
        .and_then(|a| a.cmd_tx.as_ref())
        .is_some_and(|tx| tx.try_send(frame).is_ok())
}

scenarios! {
    shared {
        use std::sync::LazyLock;
        use chrono::{Local, TimeZone, Duration as Offset};

        use crate::agent_ws::geo::{iso2_country, parse_ripestat_whois_country};
        use crate::agent_ws::report::{
            IFACE_MAX_BYTES, MAX_CONTAINERS, MAX_DISKS, MAX_GPUS, MAX_PVE_GUESTS, MAX_SMART,
        };
        use crate::db::{Node, NodePatch, PingTask, Span, TrafficPatch};

        impl Agent {
            fn metrics_json(&self) -> Value {
                self.metrics.as_deref().map_or(Value::Null, |m| json!(m))
            }
        }

        fn add_node(app: &App) -> i64 {
            let node = Node { name: "n".into(), traffic_reset_day: 1, ..Node::default() };
            app.db.create_node(&node, &crate::auth::random_token()).unwrap()
        }

        fn connect_node(app: &App) -> (i64, mpsc::Receiver<()>) {
            let id = add_node(app);
            (id, Agent::attach(app, id, 1, 4, None))
        }

        fn connected() -> (App, i64, mpsc::Receiver<()>, ConnState) {
            let app = App::isolated();
            let (id, inbox) = connect_node(&app);
            (app, id, inbox, ConnState::default())
        }

        fn arrival_ms(ms: u64) -> Arrival {
            static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
            let wall = Local.with_ymd_and_hms(2026, 1, 31, 23, 58, 0).unwrap();
            Arrival {
                tick: *EPOCH + Duration::from_millis(ms),
                at: (wall + Offset::milliseconds(ms as i64)).with_timezone(&Utc),
            }
        }

        fn arrival_sec(secs: u64) -> Arrival {
            arrival_ms(secs * 1_000)
        }

        fn feed(app: &App, id: i64, st: &mut ConnState, secs: u64, frame: &str) -> Result<Option<String>> {
            Inbound::new(app, id, arrival_sec(secs)).dispatch("ip", frame, st)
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
    }

    @check {
        minute_rate_keeps_the_first_baseline_and_resets_on_a_boot_change {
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

        publishing_reuses_private_storage_and_preserves_inflight_samples {
            let (app, id, _inbox, _) = connected();
            let mut agent = app.agents_mut().remove(&id).unwrap();
            agent.publish_report(Report::parse(r#"{"cpu":1}"#)?);
            let slot = Arc::as_ptr(agent.metrics.as_ref().unwrap());
            agent.publish_report(Report::parse(r#"{"cpu":2}"#)?);
            let reading = agent.metrics.clone().unwrap();
            assert_eq!(slot, Arc::as_ptr(&reading));
            agent.publish_report(Report::parse(r#"{"cpu":3}"#)?);
            assert_eq!(reading.figure("cpu").and_then(Number::as_u64), Some(2));
            assert_eq!(agent.metrics_json()["cpu"], 3);
        }

        bounded_reports_validate_discarded_items_and_preserve_clear_semantics {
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
        }

        typed_minutes_keep_sparse_means_peaks_and_latest_live_values {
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
        }
    }

    @check(app = App::isolated()) {
        auth_enlist_release_and_bearer_rules {
            let tok = crate::auth::random_token();
            let id = app.db.seed_node("n", false, &tok);

            let mk_hdr = |value: &str| HeaderMap::from_iter([(header::AUTHORIZATION, value.parse().unwrap())]);
            assert_eq!(verify_bearer(&app, &mk_hdr(&format!("Bearer {tok}"))).ok(), Some((id, tok.as_str())));
            assert!(verify_bearer(&app, &HeaderMap::new()).is_err());
            assert!(verify_bearer(&app, &mk_hdr("Bearer wrong")).is_err());
            assert_eq!(bearer(&mk_hdr("Bearer ")), None);

            assert!(register_session(&app, id, &tok).is_some());
            app.db.reset_token(id, &crate::auth::random_token()).unwrap();
            app.agents_mut().remove(&id);
            assert!(register_session(&app, id, &tok).is_none());

            // Stale release must never evict newer session
            for session in [1, 2] {
                drop(Agent::attach(&app, id, session, 1, None));
            }
            assert!(unregister_session(&app, id, 1).is_none());
            assert!(app.agents().contains_key(&id));
        }

        config_ack_suppresses_only_the_matching_revision {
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
        }

        flushing_one_node_leaves_other_pending_counters_untouched {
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
        }

        holding_readings_matches_immediate_booking_and_recovers_on_rollback {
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
        }
    }

    @check((app, id, _rx, mut st) = connected()) {
        reports_validation_counters_and_contract_coverage {
            feed(&app, id, &mut st, 0, &mk_report("b1", 1_000, 500)).unwrap();
            let snap = app.agents()[&id].metrics_json();
            for bad in [
                json!({"load": null}),
                json!({"load": [1, "x", 3]}),
                json!({"cpu": -1}),
                json!([]),
            ] {
                assert!(Report::parse(&bad.to_string())
                    .and_then(|r| Inbound::new(&app, id, arrival_sec(15)).ingest(r))
                    .is_err());
                assert_eq!(app.agents()[&id].metrics_json(), snap);
            }

            // Counter saturation & ignoring missing epoch/counters
            let totals = TrafficPatch { total_rx: Some(i64::MAX - 5), ..TrafficPatch::default() };
            app.db.set_traffic(id, &totals)?;
            for (second, count) in [(120, 0), (180, i64::MAX)] {
                let input = json!({"boot_id": "sat", "net_rx_total": count, "net_tx_total": 0});
                Inbound::new(&app, id, arrival_sec(second)).ingest(Report::parse(&input.to_string())?)?;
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
        }

        minute_aggregation_traffic_booking_and_teardown {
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
        }

        sticky_fields_spacing_geo_and_extended_telemetry_roundtrip {

            // Sticky fields survive dropped & refused reports
            let mut send = |ms, params: Value| {
                let frame = json!({"method":"report", "params": params}).to_string();
                Inbound::new(&app, id, arrival_ms(ms)).dispatch("ip", &frame, &mut st)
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
            let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
            let _rx2 = Agent::attach(&app, id, 5, 2, Some(cmd_tx));
            st.session_id = Some(5);
            push_node_config(&app, &[id]);
            assert_eq!(cmd_rx.try_recv().unwrap(), CONFIG_DIRTY_SIGNAL);
            let (wtx, mut wrx) = tokio::sync::oneshot::channel();
            app.fleet.replies.lock().unwrap().insert((id, 5, "r1".into()), wtx);
            let signed = SignedCommand {
                payload_b64: "p".into(), sig_b64: "s".into(), pubkey_b64: "k".into(),
            };
            assert!(!send_ops_exec(&app, (id, 4), &signed));
            assert!(send_ops_exec(&app, (id, 5), &signed));
            assert!(cmd_rx.try_recv().unwrap().contains("ops_exec"));
            feed(
                &app,
                id,
                &mut st,
                12,
                &json!({"method":"ops_result","params":{"req_id":"r1","ok":true,"data":{"ok":1}}}).to_string(),
            )?;
            assert!(wrx.try_recv().unwrap().ok);

            // SSH event ack & dedup
            let ev = json!({"method":"ssh_event","params":{"id":"aaaaaaaaaaaaaaaaaaaaaa","ip":"198.51.100.200"}}).to_string();
            feed(&app, id, &mut st, 15, &ev).unwrap();
            assert_eq!(st.pending_ssh_ack.take().as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaa"));
        }
    }
}
