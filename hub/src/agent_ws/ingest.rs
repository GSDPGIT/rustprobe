//! Live agent session registry, JSON-RPC/CBOR frame dispatch, traffic booking,
//! and outbound push helpers.

use std::{
    borrow::Cow,
    collections::HashMap,
    net::IpAddr,
    sync::{atomic::{AtomicU64, Ordering}, Arc},
    time::{Duration, Instant},
};

use anyhow::Result;
use axum::{
    extract::{ws::{Message, WebSocket, WebSocketUpgrade}, ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Number, Value};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::{
    geo::{pick_lookup_ip, public, schedule_locate},
    report::{MinuteRollup, OpsIdentity, OpsReply, Report, STICKY_KEYS},
};
use crate::{auth::node_ip, db::Db, App, Shared};

pub(crate) const INJECTED: [&str; 4] = ["total_rx", "total_tx", "month_rx", "month_tx"];

const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(120);
const REPORT_MIN_GAP: Duration = Duration::from_millis(500);
const HELLO_MIN_GAP: Duration = Duration::from_secs(30);
const PROBE_WINDOW: Duration = Duration::from_secs(Db::MIN_PROBE_INTERVAL as u64);
const PROBE_CAP: u32 = 2 * Db::MAX_PROBES_PER_NODE as u32;
const CONFIG_DIRTY_SIGNAL: &str = "node_config_changed";

const OPTIONAL_FIELDS: [&str; 21] = [
    "containers", "containers_running", "containers_total", "cpu_iowait", "cpu_steal",
    "disk_read", "disk_write", "disks", "gpus", "mem_cached", "oom_kills", "pve",
    "routes", "services", "smart", "ssh_failed", "ssh_status", "temp", "unlocks", "ups", "zfs",
];

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
struct Arrival {
    tick: Instant,
    at: DateTime<Utc>,
}

impl Arrival {
    fn now() -> Self {
        Self {
            tick: Instant::now(),
            at: Utc::now(),
        }
    }

    fn minute_slot(&self) -> i64 {
        self.at.timestamp().div_euclid(60)
    }
}

#[derive(Debug)]
struct RateAnchor {
    tick: Instant,
    epoch: String,
    counters: (i64, i64),
}

#[derive(Debug)]
pub struct Agent {
    pub session: u64,
    pub tx: mpsc::Sender<()>,
    pub cmd_tx: Option<mpsc::Sender<String>>,
    pub(crate) path: Option<crate::path_probe::Participant>,
    pub ops_identity: Option<OpsIdentity>,
    pub metrics: Option<Arc<Report>>,
    pub last_seen: i64,
    last_minute: Option<i64>,
    anchor: Option<RateAnchor>,
    rollup: MinuteRollup,
    cadence: Option<(Instant, Instant, u32)>,
}

impl Agent {
    pub fn new(session: u64, tx: mpsc::Sender<()>) -> Self {
        Self {
            session, tx, cmd_tx: None, path: None, ops_identity: None, metrics: None,
            last_seen: 0, last_minute: None, anchor: None, rollup: MinuteRollup::default(), cadence: None,
        }
    }

    pub fn with_cmd(session: u64, tx: mpsc::Sender<()>, cmd_tx: mpsc::Sender<String>) -> Self {
        Self { cmd_tx: Some(cmd_tx), ..Self::new(session, tx) }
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

    pub fn interval(&self) -> Option<u64> {
        let (first, latest, gaps) = self.cadence?;
        (gaps > 0).then(|| (latest.duration_since(first).as_secs_f64() / f64::from(gaps)).round() as u64)
    }
}

#[derive(Debug, Clone)]
pub struct Reading {
    epoch: String,
    counters: (i64, i64),
    arrival: Arrival,
    booted_at: Option<i64>,
    booked: bool,
    next_reset: i64,
}

impl Reading {
    fn continuous_with(&self, next: &Self) -> bool {
        self.epoch == next.epoch
            && next.counters.0 >= self.counters.0
            && next.counters.1 >= self.counters.1
    }
}

#[derive(Debug, Default)]
struct ConnState {
    last_hello: Option<Instant>,
    deferred_hello: Option<Value>,
    last_report: Option<Instant>,
    probe_budget: Option<(Instant, u32)>,
    warned_bad: bool,
    session_id: Option<u64>,
    acked_rev: String,
    pending_ssh_ack: Option<String>,
    last_ssh_at: Option<Instant>,
    buffered_pings: Vec<(i64, i64, i64)>,
    sticky: Report,
}

fn check_spacing(prev: &mut Option<Instant>, now: Instant, min_gap: Duration) -> bool {
    if prev.is_some_and(|t| now.saturating_duration_since(t) < min_gap) {
        return false;
    }
    *prev = Some(now);
    true
}

impl ConnState {
    fn allow_report(&mut self, tick: Instant) -> bool {
        check_spacing(&mut self.last_report, tick, REPORT_MIN_GAP)
    }

    fn allow_hello(&mut self, tick: Instant) -> bool {
        check_spacing(&mut self.last_hello, tick, HELLO_MIN_GAP)
    }

    fn take_due_hello(&mut self, tick: Instant) -> Option<Value> {
        if self.deferred_hello.is_some() && self.allow_hello(tick) {
            self.deferred_hello.take()
        } else {
            None
        }
    }

    fn allow_probe(&mut self, tick: Instant) -> bool {
        let (win_start, count) = self.probe_budget.get_or_insert((tick, 0));
        if tick.saturating_duration_since(*win_start) >= PROBE_WINDOW {
            (*win_start, *count) = (tick, 0);
        }
        *count += 1;
        *count <= PROBE_CAP
    }

    fn note_issue(&mut self, node_id: i64, msg: impl std::fmt::Display) {
        if std::mem::replace(&mut self.warned_bad, true) {
            debug!("node {node_id}: {msg}");
        } else {
            warn!("node {node_id}: {msg}; more of these on this connection are logged at debug");
        }
    }

    fn flush_pings(&mut self, app: &App, node_id: i64) -> Result<()> {
        let mut batch = std::mem::take(&mut self.buffered_pings);
        if batch.is_empty() {
            return Ok(());
        }
        let mut seen_later = HashMap::new();
        for (task, ts, _) in batch.iter_mut().rev() {
            if let Some(&after) = seen_later.get(task) {
                *ts = (*ts).min(after - 1);
            }
            seen_later.insert(*task, *ts);
        }
        for change in app.db.insert_pings(node_id, &batch)? {
            crate::notify::push_transition(app, &change);
        }
        Ok(())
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

pub async fn handler(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let (node_id, token) = match verify_bearer(&app, &headers) {
        Ok((id, tok)) => (id, tok.to_owned()),
        Err(msg) => return crate::api::answer(StatusCode::UNAUTHORIZED, msg),
    };
    let conn_ip = node_ip(&app, &headers, peer.ip()).to_string();
    let trusted_peer = crate::ddns::trusted_observed_address(peer.ip(), &headers);

    upgrade
        .read_buffer_size(crate::api::SOCKET_BUFFER)
        .max_message_size(crate::api::MAX_FRAME)
        .on_upgrade(move |ws| async move {
            if trusted_peer.is_some_and(|ip| crate::ddns::observe_peer(&app, node_id, ip)) {
                crate::ddns::trigger_for_node(app.clone(), node_id);
            }
            if let Err(err) = run_session(app, node_id, &token, conn_ip, trusted_peer, ws).await {
                debug!("node {node_id} disconnected: {err:#}");
            }
        })
}

pub async fn echo(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let node_id = match verify_bearer(&app, &headers) {
        Ok((id, _)) => id,
        Err(msg) => return crate::api::answer(StatusCode::UNAUTHORIZED, msg),
    };
    let ip = node_ip(&app, &headers, peer.ip());
    if public(ip) {
        if let Err(err) = app.db.set_ip_other(node_id, &ip.to_string()) {
            warn!("node {node_id}: storing the address seen in the other family failed: {err:#}");
        }
    }
    if crate::ddns::trusted_observed_address(peer.ip(), &headers)
        .is_some_and(|addr| crate::ddns::observe_peer(&app, node_id, addr))
    {
        crate::ddns::trigger_for_node(app.clone(), node_id);
    }
    upgrade.on_upgrade(|_| async {})
}

fn run_blocking<R>(op: impl FnOnce() -> R) -> R {
    tokio::task::block_in_place(op)
}

fn capabilities_frame() -> String {
    json!({"method": "capabilities", "params": {"sticky": STICKY_KEYS}}).to_string()
}

fn register_session(
    app: &App,
    node_id: i64,
    token: &str,
    tx: mpsc::Sender<()>,
    cmd_tx: mpsc::Sender<String>,
) -> Option<u64> {
    let sid = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    app.agents_mut()
        .insert(node_id, Agent::with_cmd(sid, tx, cmd_tx));
    match app.db.node_by_token(token) {
        Ok(Some(id)) if id == node_id => return Some(sid),
        Ok(_) => info!(
            "node {node_id}: refused a session whose token was reissued or node deleted during the handshake"
        ),
        Err(err) => warn!("node {node_id}: refused a session, its token could not be checked again: {err:#}"),
    }
    unregister_session(app, node_id, sid);
    None
}

fn unregister_session(app: &App, node_id: i64, sid: u64) -> Option<Agent> {
    let mut map = app.agents_mut();
    if !map.get(&node_id).is_some_and(|a| a.session == sid) {
        return None;
    }
    map.remove(&node_id)
}

fn teardown_session(app: &App, node_id: i64, dropped: Option<&Agent>, state: &mut ConnState) {
    if let Some(sid) = state.session_id {
        crate::db::lock(&app.ops_waiters).retain(|(nid, tag, _), _| (*nid, *tag) != (node_id, sid));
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
    if agent.last_seen > 0 {
        let capacity = agent.metrics.as_deref().map(Report::capacities).unwrap_or_default();
        if let Err(err) = app.db.touch_seen(node_id, agent.last_seen, capacity) {
            warn!("node {node_id}: recording when it was last seen failed: {err:#}");
        }
    }
}

async fn run_session(
    app: Shared,
    node_id: i64,
    token: &str,
    conn_ip: String,
    trusted_peer: Option<IpAddr>,
    mut ws: WebSocket,
) -> Result<()> {
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<String>(32);
    let Some(sid) = run_blocking(|| register_session(&app, node_id, token, tx, cmd_tx)) else {
        return Ok(());
    };
    info!("node {node_id} connected from {conn_ip}");

    let mut state = ConnState {
        session_id: Some(sid),
        ..ConnState::default()
    };

    let result: Result<()> = async {
        let mut hb = tokio::time::interval(HEARTBEAT_EVERY);
        hb.tick().await;
        let mut last_activity = Instant::now();
        let mut pending_geo: Option<String> = None;
        let mut tasks_err = false;

        ws.send(Message::Text(capabilities_frame().into())).await?;
        deliver_ping_tasks(&app, node_id, &mut ws, &mut tasks_err).await?;
        deliver_node_config(&app, node_id, &mut ws, "").await?;

        loop {
            tokio::select! {
                poke = rx.recv() => match poke {
                    Some(()) => deliver_ping_tasks(&app, node_id, &mut ws, &mut tasks_err).await?,
                    None => break Ok(()),
                },
                cmd = cmd_rx.recv() => {
                    if let Some(frame) = cmd {
                        if frame == CONFIG_DIRTY_SIGNAL {
                            deliver_node_config(&app, node_id, &mut ws, &state.acked_rev).await?;
                        } else if let Some(out) = app.path_probes.outbound((node_id, sid), frame) {
                            ws.send(Message::Text(out.into())).await?;
                        }
                    }
                },
                _ = hb.tick() => {
                    let idle = last_activity.elapsed();
                    if idle > SILENCE_LIMIT {
                        break Err(anyhow::anyhow!("silent for {}s", idle.as_secs()));
                    }
                    if let Some(facts) = state.take_due_hello(Instant::now()) {
                        match run_blocking(|| persist_facts(&app, node_id, &conn_ip, &facts)) {
                            Ok(Some(addr)) => pending_geo = Some(addr),
                            Ok(None) => {}
                            Err(err) => state.note_issue(node_id, format_args!("storing held facts failed: {err:#}")),
                        }
                    }
                    if let Some(addr) = &pending_geo {
                        match run_blocking(|| app.db.country_owed(node_id, addr)) {
                            Ok(true) => schedule_locate(app.clone(), node_id, addr.clone()),
                            Ok(false) => pending_geo = None,
                            Err(err) => debug!("node {node_id}: country check failed: {err:#}"),
                        }
                    }
                    if tasks_err {
                        deliver_ping_tasks(&app, node_id, &mut ws, &mut tasks_err).await?;
                    }
                    deliver_node_config(&app, node_id, &mut ws, &state.acked_rev).await?;
                    if let Some(addr) = trusted_peer {
                        crate::ddns::observe_peer(&app, node_id, addr);
                    }
                    ws.send(Message::Ping(Vec::new().into())).await?;
                },
                msg = ws.recv() => {
                    last_activity = Instant::now();
                    let Some(message) = msg.transpose()? else { break Ok(()) };
                    let arrival = Arrival::now();
                    let binary = matches!(message, Message::Binary(_));
                    let received = match message {
                        Message::Close(_) => break Ok(()),
                        Message::Text(text) => handle_frame(&app, node_id, &conn_ip, &text, &mut state, arrival),
                        Message::Binary(bin) if bin.len() > crate::api::MAX_FRAME => {
                            state.note_issue(node_id, format_args!("oversized CBOR frame ({} bytes)", bin.len()));
                            Ok(None)
                        }
                        Message::Binary(bin) => crate::cbor_wire::decode_to_json_string(&bin)
                            .and_then(|text| handle_frame(&app, node_id, &conn_ip, &text, &mut state, arrival)),
                        _ => Ok(None),
                    };
                    match received {
                        Ok(Some(addr)) => {
                            schedule_locate(app.clone(), node_id, addr.clone());
                            pending_geo = Some(addr);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            let kind = if binary { "CBOR " } else { "" };
                            state.note_issue(node_id, format_args!("unusable {kind}message: {err:#}"));
                        }
                    }
                },
            }
            if let Some(ev_id) = state.pending_ssh_ack.take() {
                let ack = json!({"method": "ssh_event_ack", "params": {"id": ev_id}}).to_string();
                ws.send(Message::Text(ack.into())).await?;
            }
        }
    }
    .await;

    let ended = unregister_session(&app, node_id, sid);
    app.path_probes.disconnect((node_id, sid));
    if ended.is_some() {
        info!("node {node_id} went offline");
    }
    run_blocking(|| teardown_session(&app, node_id, ended.as_ref(), &mut state));
    result
}

fn handle_frame(
    app: &App,
    node_id: i64,
    conn_ip: &str,
    raw: &str,
    state: &mut ConnState,
    arrival: Arrival,
) -> Result<Option<String>> {
    let env: RpcEnvelope = serde_json::from_str(raw)?;
    let params = env.params.map_or("null", RawValue::get);

    match env.method.as_ref() {
        "path_capability" => {
            if let Some(sid) = state.session_id {
                crate::path_probe::advertise(app, (node_id, sid), serde_json::from_str(params)?);
            }
            return Ok(None);
        }
        "path_result" => {
            if let Some(sid) = state.session_id {
                app.path_probes.complete((node_id, sid), serde_json::from_str(params)?);
            }
            return Ok(None);
        }
        _ => {}
    }

    let parsed_report = (env.method == "report").then(|| match Report::parse(params) {
        Ok(mut rep) => {
            rep.sync_sticky(&mut state.sticky);
            Ok(rep)
        }
        Err(err) => {
            if let Some(mut sub) = Report::extract_sticky(params) {
                sub.sync_sticky(&mut state.sticky);
            }
            Err(err)
        }
    });

    if state
        .buffered_pings
        .first()
        .is_some_and(|&(_, ts, _)| ts.div_euclid(60) != arrival.minute_slot())
    {
        if let Err(err) = run_blocking(|| state.flush_pings(app, node_id)) {
            state.note_issue(node_id, format_args!("filing probe results failed: {err:#}"));
        }
    }

    let parse_val = || serde_json::from_str::<Value>(params);

    match env.method.as_ref() {
        "hello" if !state.allow_hello(arrival.tick) => {
            debug!("node {node_id}: a hello within {HELLO_MIN_GAP:?} of the last was held");
            state.deferred_hello = Some(parse_val()?);
        }
        "hello" => {
            state.deferred_hello = None;
            let facts = parse_val()?;
            return run_blocking(|| persist_facts(app, node_id, conn_ip, &facts));
        }
        "report" if !state.allow_report(arrival.tick) => {
            debug!("node {node_id}: a report within {REPORT_MIN_GAP:?} of the last was dropped");
        }
        "report" => {
            if let Some(rep) = parsed_report {
                ingest_report(app, node_id, rep?, arrival)?;
            }
        }
        "ping.result" | "ping" if !state.allow_probe(arrival.tick) => {
            state.note_issue(
                node_id,
                format_args!("more than {PROBE_CAP} probe results within {PROBE_WINDOW:?} were dropped"),
            );
        }
        "ping.result" | "ping" => {
            handle_ping_result(app, node_id, parse_val()?, state, arrival)?;
        }
        "ssh_event" => {
            if !check_spacing(&mut state.last_ssh_at, arrival.tick, Duration::from_millis(500)) {
                return Ok(None);
            }
            let ev = parse_val()?;
            let id_ok = ev["id"].as_str().filter(|s| {
                s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            });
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
            let valid_b64 = |s: &str| {
                s.len() == 43 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            };
            if valid_b64(&ident.node) && valid_b64(&ident.deployment) {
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
                        crate::db::lock(&app.ops_waiters).remove(&(node_id, sid, reply.req_id.clone()))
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

fn handle_ping_result(
    app: &App,
    node_id: i64,
    params: Value,
    state: &mut ConnState,
    arrival: Arrival,
) -> Result<()> {
    let task_id = params.get("task_id").and_then(Value::as_i64).unwrap_or(0);
    let Some(latency) = params.get("latency_ms").and_then(Value::as_i64) else {
        return Ok(());
    };
    if task_id <= 0 {
        return Ok(());
    }
    state.buffered_pings.push((task_id, arrival.at.timestamp(), latency));

    let bounded = |field: &str, limits: std::ops::RangeInclusive<i64>| {
        params.get(field)?.as_i64().filter(|n| limits.contains(n))
    };
    let status_code = bounded("status_code", 0..=999);
    let cert_days = bounded("cert_days", -36_500..=36_500);
    let jitter_ms = bounded("jitter_ms", 0..=60_000);
    if status_code.is_some() || cert_days.is_some() || jitter_ms.is_some() {
        if let Err(err) = run_blocking(|| {
            app.db
                .update_ping_task_meta(node_id, task_id, status_code, cert_days, jitter_ms)
        }) {
            state.note_issue(node_id, format_args!("updating probe metadata failed: {err:#}"));
        }
    }

    if let Some(chain_ok) = params.get("chain_ok").and_then(Value::as_bool) {
        run_blocking(|| -> Result<()> {
            if app.db.apply_chain_alert(node_id, task_id, chain_ok, arrival.at.timestamp())? {
                if let Some(node) = app.db.node(node_id)? {
                    crate::notify::emit(
                        app,
                        "cert",
                        &node.name,
                        &node.group,
                        format!("TLS 证书链不完整：{}", node.name),
                        format!(
                            "节点「{}」的 HTTP 拨测任务 #{task_id} 未通过 TLS 证书链校验",
                            node.name
                        ),
                    );
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn persist_facts(app: &App, node_id: i64, conn_ip: &str, facts: &Value) -> Result<Option<String>> {
    let field = |k: &str| facts.get(k).and_then(Value::as_str).unwrap_or("");
    let v4 = crate::db::reported_text(field("ipv4"), 128);
    let v6 = crate::db::reported_text(field("ipv6"), 128);
    let src = pick_lookup_ip(conn_ip, &v4, &v6).map_or_else(String::new, |ip| ip.to_string());
    Ok(app.db.save_facts(node_id, facts, conn_ip, &src)?.then_some(src))
}

fn contract_fields() -> impl Iterator<Item = &'static str> {
    ["boot_id", "net_rx_total", "net_tx_total"].into_iter().chain(
        crate::api::PUBLIC_METRICS
            .iter()
            .copied()
            .filter(|k| !INJECTED.contains(k)),
    )
}

fn verify_contract(node_id: i64, rep: &Report) {
    let absent: Vec<&str> = contract_fields()
        .filter(|k| !OPTIONAL_FIELDS.contains(k) && !rep.carries(k))
        .collect();
    if !absent.is_empty() {
        // E2E smoke test asserts against the "reports without" substring.
        warn!("node {node_id} reports without {absent:?}: agent/hub field contract mismatch");
    }
}

fn lock_readings(app: &App) -> std::sync::MutexGuard<'_, HashMap<i64, Reading>> {
    let mut map = crate::db::lock(&app.readings);
    if app.db.batch_lost() {
        for r in map.values_mut() {
            r.booked = false;
        }
    }
    map
}

fn record_reading(app: &App, node_id: i64, next: Reading) -> Result<()> {
    let commit_one = |r: &Reading| {
        run_blocking(|| app.db.accumulate(node_id, &r.epoch, r.counters, r.arrival.at, r.booted_at))
            .map(|t| t.next_reset)
    };

    let (prev_pending, should_book_now, mut reset_ts) = {
        let mut held = lock_readings(app);
        let prior = held.get(&node_id);
        let (book_prev, book_cur) = match prior {
            None => (false, true),
            Some(prev) if !prev.continuous_with(&next) => (!prev.booked, true),
            Some(prev) if prev.arrival.minute_slot() != next.arrival.minute_slot() => (!prev.booked, prev.booked),
            Some(prev) if next.arrival.at.timestamp() >= prev.next_reset => (!prev.booked, false),
            Some(_) => (false, false),
        };
        let cur_reset = prior.map_or(i64::MAX, |r| r.next_reset);
        if !book_prev && !book_cur {
            held.insert(node_id, Reading { booked: false, next_reset: cur_reset, ..next });
            return Ok(());
        }
        (prior.filter(|_| book_prev).cloned(), book_cur, cur_reset)
    };

    let gen_snap = app.db.rollback_gen();
    if let Some(prev) = &prev_pending {
        reset_ts = commit_one(prev)?;
        if should_book_now {
            let mut held = lock_readings(app);
            if app.db.rollback_gen() == gen_snap {
                if let Some(cur) = held.get_mut(&node_id).filter(|c| c.arrival.tick == prev.arrival.tick) {
                    (cur.booked, cur.next_reset) = (true, reset_ts);
                }
            }
        }
    }
    if should_book_now {
        reset_ts = commit_one(&next)?;
    }

    let mut held = lock_readings(app);
    let intact = app.db.rollback_gen() == gen_snap;
    if held.get(&node_id).is_none_or(|cur| cur.arrival.tick <= next.arrival.tick) {
        held.insert(node_id, Reading { booked: should_book_now && intact, next_reset: reset_ts, ..next });
    }
    Ok(())
}

pub fn book_held(app: &App, target_node: Option<i64>) {
    // A single disconnect should not scan the entire fleet. Copy only pending
    // readings and release the lock before any database work.
    let todo: Vec<_> = {
        let held = lock_readings(app);
        match target_node {
            Some(id) => match held.get(&id) {
                Some(value) if !value.booked => vec![(id, value.clone())],
                _ => return,
            },
            None => held.iter()
                .filter(|(_, value)| !value.booked)
                .map(|(&key, value)| (key, value.clone()))
                .collect(),
        }
    };
    if todo.is_empty() { return; }
    let gen_snap = app.db.rollback_gen();
    let mut done = Vec::with_capacity(todo.len());
    for (id, r) in todo {
        match app.db.accumulate(id, &r.epoch, r.counters, r.arrival.at, r.booted_at) {
            Ok(_) => done.push((id, r.arrival.tick)),
            Err(err) => warn!("node {id}: booking its last reading failed: {err:#}"),
        }
    }
    if done.is_empty() { return; }
    let mut held = lock_readings(app);
    if app.db.rollback_gen() == gen_snap {
        for (id, tick) in done {
            if let Some(cur) = held.get_mut(&id).filter(|c| c.arrival.tick == tick) {
                cur.booked = true;
            }
        }
    }
}

fn ingest_report(app: &App, node_id: i64, mut rep: Report, arrival: Arrival) -> Result<()> {
    let ssh_ip = rep.ssh_alert_ip.take().unwrap_or_default();

    let is_valid_num = |n: &Number| n.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0);
    for (k, val) in rep.numeric_entries() {
        anyhow::ensure!(val.as_ref().is_none_or(is_valid_num), "invalid report field {k}");
    }
    if let Some(load) = &rep.load {
        anyhow::ensure!(load.iter().all(is_valid_num), "invalid load");
    }

    let as_counter = |opt: &Option<Number>| opt.as_ref().and_then(Number::as_i64).filter(|&v| v >= 0);
    let span_info = rep.boot_id.as_ref().and_then(Value::as_str)
        .filter(|epoch| !epoch.is_empty())
        .zip(as_counter(&rep.net_rx_total).zip(as_counter(&rep.net_tx_total)));
    if let Some((boot, counters)) = span_info {
        let uptime = as_counter(&rep.uptime).filter(|seconds| *seconds > 0);
        let reading = Reading {
            epoch: boot.to_owned(),
            counters,
            arrival,
            booted_at: uptime.map(|seconds| arrival.at.timestamp() - seconds),
            booked: false,
            next_reset: i64::MAX,
        };
        record_reading(app, node_id, reading)?;
    }

    let min_slot = arrival.minute_slot();
    let mut agents = app.agents_mut();
    let Some(entry) = agents.get_mut(&node_id) else {
        return Ok(());
    };
    let is_first = entry.last_seen == 0;
    if is_first {
        verify_contract(node_id, &rep);
    }

    let previous = entry.last_minute.replace(min_slot);
    let emit_row = previous.is_some_and(|slot| slot != min_slot);
    entry.last_seen = arrival.at.timestamp();
    entry.cadence = Some(match entry.cadence {
        Some((first, _, n)) => (first, arrival.tick, n + 1),
        None => (arrival.tick, arrival.tick, 0),
    });
    entry.rollup.fold(&rep);

    let history_row = emit_row.then(|| {
        let rates = match (span_info, &entry.anchor) {
            (Some((epoch, (rx, tx))), Some(anchor)) if epoch == anchor.epoch => {
                let seconds = arrival.tick.saturating_duration_since(anchor.tick).as_secs_f64().max(1.0);
                let rate = |delta: i64| (delta.max(0) as f64 / seconds) as i64;
                (rate(rx - anchor.counters.0), rate(tx - anchor.counters.1))
            }
            _ => rep.instantaneous_rates(),
        };
        std::mem::take(&mut entry.rollup).finish(min_slot * 60, rates)
    });

    if let Some((epoch, counters)) = span_info {
        if history_row.is_some() || entry.anchor.as_ref().is_none_or(|a| a.epoch != epoch) {
            entry.anchor = Some(RateAnchor {
                tick: arrival.tick,
                epoch: epoch.to_owned(),
                counters,
            });
        }
    }

    let capacities = (emit_row || is_first).then(|| rep.capacities());
    entry.publish_report(rep);
    drop(agents);

    if let Some(row) = &history_row {
        run_blocking(|| app.db.insert_metric(node_id, row))?;
    }
    if let Some(seen) = capacities {
        run_blocking(|| app.db.touch_seen(node_id, arrival.at.timestamp(), seen))?;
    }
    if !ssh_ip.is_empty() {
        run_blocking(|| notify_root_login(app, node_id, &ssh_ip, arrival.at.timestamp()));
    }
    Ok(())
}

fn notify_root_login(app: &App, node_id: i64, ip: &str, now: i64) {
    if app.db.get("notify_ssh").as_deref() == Some("off") {
        return;
    }
    if let Ok(Some(node)) = app.db.node(node_id) {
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

fn build_ping_tasks_frame(app: &App, node_id: i64) -> Result<String> {
    let tasks = app.db.ping_tasks_for(node_id)?;
    Ok(json!({"method": "ping.tasks", "params": tasks}).to_string())
}

fn next_tasks_frame(app: &App, node_id: i64, failing: &mut bool) -> Option<String> {
    match build_ping_tasks_frame(app, node_id) {
        Ok(frame) => {
            if std::mem::replace(failing, false) {
                info!("node {node_id}: its probe list was read and sent after failing");
            }
            if frame.len() > crate::api::MAX_FRAME {
                warn!(
                    "node {node_id}: probe list ({} bytes) exceeds 64 KiB frame limit",
                    frame.len()
                );
            }
            Some(frame)
        }
        Err(err) if *failing => {
            debug!("node {node_id}: reading its probe list failed again: {err:#}");
            None
        }
        Err(err) => {
            *failing = true;
            warn!("node {node_id}: reading its probe list failed; retried each heartbeat: {err:#}");
            None
        }
    }
}

async fn deliver_ping_tasks(
    app: &App,
    node_id: i64,
    ws: &mut WebSocket,
    failing: &mut bool,
) -> Result<()> {
    if let Some(frame) = run_blocking(|| next_tasks_frame(app, node_id, failing)) {
        ws.send(Message::Text(frame.into())).await?;
    }
    Ok(())
}

pub fn push_ping_tasks(app: &App, only: Option<i64>) {
    let agents = app.agents();
    for (&id, agent) in agents.iter() {
        if only.is_none_or(|want| want == id) {
            let _ = agent.tx.try_send(());
        }
    }
}

fn pending_node_config(app: &App, node_id: i64, acknowledged: &str) -> Result<Option<String>> {
    let Some((raw_targets, flags)) = app.db.probe_config(node_id)? else {
        return Ok(None);
    };
    let targets: Vec<_> = raw_targets.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut params = json!({
        "watch_targets": targets,
        "enable_route_check": (flags & 1) != 0,
        "enable_unlock_check": (flags & 2) != 0,
        "enable_ssh_audit": (flags & 4) != 0,
        "enable_homelab": (flags & 8) != 0,
    });
    let rev = crate::auth::sha256(&params.to_string());
    if rev == acknowledged {
        return Ok(None);
    }
    params["revision"] = Value::String(rev);
    Ok(Some(
        json!({"jsonrpc": "2.0", "method": "node_config", "params": params}).to_string(),
    ))
}

async fn deliver_node_config(
    app: &App,
    node_id: i64,
    ws: &mut WebSocket,
    acked_rev: &str,
) -> Result<()> {
    match run_blocking(|| pending_node_config(app, node_id, acked_rev)) {
        Ok(Some(frame)) => ws.send(Message::Text(frame.into())).await?,
        Ok(None) => {}
        Err(err) => warn!("node {node_id}: reading node_config failed: {err:#}"),
    }
    Ok(())
}

fn enqueue_commands(app: &App, ids: &[i64], message: &str) -> usize {
    let agents = app.agents();
    ids.iter()
        .filter_map(|node| agents.get(node)?.cmd_tx.as_ref())
        .filter(|queue| queue.try_send(message.to_owned()).is_ok())
        .count()
}

pub fn push_reprobe(app: &App, ids: &[i64]) -> usize {
    let frame = json!({"jsonrpc": "2.0", "method": "reprobe", "params": {}}).to_string();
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
    let frame = json!({
        "jsonrpc": "2.0",
        "method": "ops_exec",
        "params": {
            "payload_b64": payload_b64,
            "sig_b64": sig_b64,
            "pubkey_b64": pubkey_b64,
        }
    })
    .to_string();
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
        IFACE_MAX_BYTES, MAX_CONTAINERS, MAX_DISKS, MAX_GPUS, MAX_SMART,
    };
    use crate::db::{Node, NodePatch, PingTask, Span, TrafficPatch};

    fn test_app() -> App {
        App::for_test(Db::open(":memory:").unwrap())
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

        let cleared = Report::parse(r#"{"disks":[],"routes":[],"zfs":null}"#)?;
        assert!(cleared.disks().unwrap().is_empty());
        assert!(cleared.routes().is_none() && cleared.zfs().is_none());
        assert!(Report::parse("{}")?.disks().is_none());
        assert!(Report::parse(r#"{"disks":null}"#).is_err());
        Ok(())
    }

    fn add_node(app: &App) -> i64 {
        app.db
            .create_node(
                &Node {
                    name: "n".into(),
                    traffic_reset_day: 1,
                    ..Default::default()
                },
                &crate::auth::random_token(),
            )
            .unwrap()
    }

    fn connect_node(app: &App) -> (i64, mpsc::Receiver<()>) {
        let id = add_node(app);
        let (tx, rx) = mpsc::channel(4);
        app.agents.write().unwrap().insert(id, Agent::new(1, tx));
        (id, rx)
    }

    fn arrival_ms(ms: u64) -> Arrival {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let origin = *EPOCH.get_or_init(Instant::now);
        let wall = Local.with_ymd_and_hms(2026, 1, 31, 23, 58, 0).unwrap();
        Arrival {
            tick: origin + Duration::from_millis(ms),
            at: (wall + chrono::Duration::milliseconds(ms as i64)).with_timezone(&Utc),
        }
    }

    fn arrival_sec(secs: u64) -> Arrival {
        arrival_ms(secs * 1_000)
    }

    fn feed(app: &App, id: i64, st: &mut ConnState, secs: u64, frame: &str) -> Result<Option<String>> {
        handle_frame(app, id, "ip", frame, st, arrival_sec(secs))
    }

    fn mk_report(boot: &str, rx: i64, tx: i64) -> String {
        json!({
            "jsonrpc": "2.0",
            "method": "report",
            "params": {
                "boot_id": boot,
                "cpu": 12.5,
                "load": [0.5, 0.4, 0.3],
                "mem_used": 100,
                "net_rx_total": rx,
                "net_tx_total": tx
            }
        })
        .to_string()
    }

    fn add_probe(app: &App, node_id: i64, name: &str) -> i64 {
        app.db
            .save_ping_task(&PingTask {
                name: name.into(),
                target: "1.1.1.1:443".into(),
                interval: 60,
                nodes: vec![node_id],
                ..Default::default()
            })
            .unwrap()
    }

    fn mk_ping(task: i64, latency: i64) -> String {
        json!({
            "jsonrpc": "2.0",
            "method": "ping.result",
            "params": {"task_id": task, "latency_ms": latency}
        })
        .to_string()
    }

    fn recorded_pings(app: &App, id: i64) -> Vec<(i64, i64)> {
        let mut rows: Vec<(i64, i64)> = app
            .db
            .ping_records(id, Span::minutes(0, 60))
            .unwrap()
            .0
            .iter()
            .map(|r| (r["task_id"].as_i64().unwrap(), r["latency"].as_i64().unwrap()))
            .collect();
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
        let id = app
            .db
            .create_node(&Node { name: "n".into(), ..Default::default() }, &tok)
            .unwrap();

        let mk_hdr = |val: &str| {
            let mut h = HeaderMap::new();
            h.insert("authorization", val.parse().unwrap());
            h
        };
        assert_eq!(verify_bearer(&app, &mk_hdr(&format!("Bearer {tok}"))).ok(), Some((id, tok.as_str())));
        assert!(verify_bearer(&app, &HeaderMap::new()).is_err());
        assert!(verify_bearer(&app, &mk_hdr("Bearer wrong")).is_err());
        assert_eq!(bearer(&mk_hdr("Bearer ")), None);

        assert!(register_session(&app, id, &tok, mpsc::channel(1).0, mpsc::channel(1).0).is_some());
        app.db.reset_token(id, &crate::auth::random_token()).unwrap();
        app.agents.write().unwrap().remove(&id);
        assert!(register_session(&app, id, &tok, mpsc::channel(1).0, mpsc::channel(1).0).is_none());

        // Stale release must never evict newer session
        let (t1, _) = mpsc::channel(1);
        let (t2, _) = mpsc::channel(1);
        app.agents.write().unwrap().insert(id, Agent::new(1, t1));
        app.agents.write().unwrap().insert(id, Agent::new(2, t2));
        assert!(unregister_session(&app, id, 1).is_none());
        assert!(app.agents.read().unwrap().contains_key(&id));
    }

    #[test]
    fn reports_validation_counters_and_contract_coverage() {
        let app = test_app();
        let (id, _rx) = connect_node(&app);
        let mut st = ConnState::default();
        feed(&app, id, &mut st, 0, &mk_report("b1", 1_000, 500)).unwrap();
        let snap = app.agents.read().unwrap()[&id].metrics_json();
        for bad in [
            json!({"load": null}),
            json!({"load": [1, "x", 3]}),
            json!({"cpu": -1}),
            json!([]),
        ] {
            assert!(Report::parse(&bad.to_string())
                .and_then(|r| ingest_report(&app, id, r, arrival_sec(15)))
                .is_err());
            assert_eq!(app.agents.read().unwrap()[&id].metrics_json(), snap);
        }

        // Counter saturation & ignoring missing epoch/counters
        app.db
            .set_traffic(id, &TrafficPatch { total_rx: Some(i64::MAX - 5), ..Default::default() })
            .unwrap();
        let r0 = Report::parse(&json!({"boot_id": "sat", "net_rx_total": 0, "net_tx_total": 0}).to_string()).unwrap();
        let r1 = Report::parse(&json!({"boot_id": "sat", "net_rx_total": i64::MAX, "net_tx_total": 0}).to_string()).unwrap();
        ingest_report(&app, id, r0, arrival_sec(120)).unwrap();
        ingest_report(&app, id, r1, arrival_sec(180)).unwrap();
        assert_eq!(rx_total(&app, id), i64::MAX);

        // Contract check matches Report numeric fields
        let fields: Vec<&str> = contract_fields().collect();
        for req in ["uptime", "mem_total", "swap_total", "disk_total", "boot_id", "net_rx_total"] {
            assert!(fields.contains(&req));
        }
        let mut numeric: Vec<&str> = Report::default().numeric_entries().map(|(k, _)| k).to_vec();
        let mut expected: Vec<&str> = fields
            .into_iter()
            .filter(|k| {
                !matches!(
                    *k,
                    "boot_id" | "load" | "disks" | "containers" | "gpus" | "smart" | "routes"
                        | "services" | "unlocks" | "pve" | "ups" | "zfs"
                )
            })
            .collect();
        numeric.sort_unstable();
        expected.sort_unstable();
        assert_eq!(numeric, expected);
    }

    #[test]
    fn typed_minutes_keep_sparse_means_peaks_and_latest_live_values() -> Result<()> {
        let app = test_app();
        let (node, _rx) = connect_node(&app);
        let mut state = ConnState::default();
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
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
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
    fn minute_aggregation_traffic_booking_and_teardown() {
        let app = test_app();
        let (id, _rx) = connect_node(&app);
        let task = add_probe(&app, id, "p1");
        let mut st = ConnState::default();

        for sec in 0..60 {
            feed(&app, id, &mut st, sec, &mk_report("b1", 1_000 + sec as i64 * 100, 0)).unwrap();
        }
        assert_eq!(rx_total(&app, id), 0);
        assert!(app.db.metrics(id, Span::minutes(0, 60)).unwrap().is_empty());

        feed(&app, id, &mut st, 60, &mk_report("b1", 7_000, 0)).unwrap();
        assert_eq!(rx_total(&app, id), 5_900);
        assert_eq!(app.db.metrics(id, Span::minutes(0, 60)).unwrap().len(), 1);

        // Held reading & pings flush on teardown
        feed(&app, id, &mut st, 70, &mk_report("b1", 9_000, 0)).unwrap();
        feed(&app, id, &mut st, 71, &mk_ping(task, 33)).unwrap();
        let ended = unregister_session(&app, id, 1).unwrap();
        teardown_session(&app, id, Some(&ended), &mut st);
        assert_eq!(rx_total(&app, id), 8_000);
        assert_eq!(recorded_pings(&app, id), vec![(task, 33)]);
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
    fn holding_readings_matches_immediate_booking_and_recovers_on_rollback() {
        let app = test_app();
        let (held, immediate) = (add_node(&app), add_node(&app));
        app.db
            .update_nodes(
                &[held, immediate],
                &NodePatch { traffic_reset_time: Some(17), ..Default::default() },
            )
            .unwrap();
        for sec in 0..200u64 {
            let (ep, rx, tx) = if sec < 150 {
                ("a", 10_000 + sec as i64 * 1000, 5_000 + sec as i64 * 300)
            } else {
                ("b", 100 + (sec - 150) as i64 * 700, 50 + (sec - 150) as i64 * 200)
            };
            let arr = arrival_sec(sec);
            record_reading(
                &app,
                held,
                Reading {
                    epoch: ep.into(),
                    counters: (rx, tx),
                    arrival: arr,
                    booted_at: None,
                    booked: false,
                    next_reset: i64::MAX,
                },
            )
            .unwrap();
            app.db.accumulate(immediate, ep, (rx, tx), arr.at, None).unwrap();
        }
        book_held(&app, Some(held));
        assert_eq!(app.db.stored_traffic(held), app.db.stored_traffic(immediate));

        // Rollback recovery
        let (rb_id, _rx) = connect_node(&app);
        let mut st = ConnState::default();
        feed(&app, rb_id, &mut st, 0, &mk_report("rb-a", 1_000, 0)).unwrap();
        app.db.execute_for_test(
            "CREATE TRIGGER fail_m BEFORE INSERT ON metric BEGIN SELECT RAISE(ROLLBACK, 'full'); END",
        );
        assert!(feed(&app, rb_id, &mut st, 60, &mk_report("rb-a", 5_000, 0)).is_err());
        app.db.execute_for_test("DROP TRIGGER fail_m");
        feed(&app, rb_id, &mut st, 70, &mk_report("rb-b", 100, 0)).unwrap();
        assert_eq!(rx_total(&app, rb_id), 4_000);
    }

    #[test]
    fn sticky_fields_spacing_geo_and_extended_telemetry_roundtrip() {
        let app = test_app();
        let (id, _rx) = connect_node(&app);
        let mut st = ConnState::default();

        // Sticky fields survive dropped & refused reports
        let full = json!({
            "method": "report",
            "params": {
                "boot_id": "b1", "iface": "eth0", "mem_total": 1000, "swap_total": 0,
                "disk_total": 5000, "cpu": 1.0, "net_rx_total": 10, "net_tx_total": 10
            }
        })
        .to_string();
        handle_frame(&app, id, "ip", &full, &mut st, arrival_ms(0)).unwrap();
        let too_fast = json!({
            "method": "report",
            "params": {"disk_total": 6000, "cpu": 2.0, "net_rx_total": 20, "net_tx_total": 20}
        })
        .to_string();
        handle_frame(&app, id, "ip", &too_fast, &mut st, arrival_ms(200)).unwrap();
        let sparse = json!({
            "method": "report",
            "params": {"cpu": 3.0, "iface": "x".repeat(IFACE_MAX_BYTES + 5), "net_rx_total": 30, "net_tx_total": 30}
        })
        .to_string();
        handle_frame(&app, id, "ip", &sparse, &mut st, arrival_ms(1_000)).unwrap();
        let live = app.agents.read().unwrap()[&id].metrics_json();
        assert_eq!(live["disk_total"], 6000);
        assert_eq!(live["iface"], "eth0");
        assert_eq!(live["boot_id"], "b1");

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
        let disks: Vec<Value> = (0..20)
            .map(|i| json!({"mount": format!("/d{i}<x>"), "fs": "ext4", "total": 100u64, "used": 50u64}))
            .collect();
        let containers: Vec<Value> = (0..40)
            .map(|i| json!({"name": format!("c{i}"), "image": "img", "state": "running", "status": "Up", "cpu": 1.0, "mem": 10u64}))
            .collect();
        let gpus: Vec<Value> = (0..12)
            .map(|i| json!({"name": format!("g{i}"), "util": 120.0, "mem_used": 1u64, "mem_total": 2u64, "temp": 50.0, "power_w": 100.0}))
            .collect();
        let smart: Vec<Value> = (0..20)
            .map(|i| json!({"device": format!("nvme{i}"), "model": "m", "health": "ok", "temp": 40.0, "wear_pct": 120}))
            .collect();
        let cbor = crate::cbor_wire::encode(&json!({
            "jsonrpc": "2.0",
            "method": "report",
            "params": {
                "boot_id": "b2",
                "cpu": 10.0,
                "disks": disks,
                "containers": containers,
                "gpus": gpus,
                "smart": smart,
                "ssh_alert_ip": "198.51.100.200",
                "net_rx_total": 100,
                "net_tx_total": 100
            }
        }));
        let decoded = crate::cbor_wire::decode_to_json_string(&cbor).unwrap();
        feed(&app, id, &mut st, 10, &decoded).unwrap();
        let m = app.agents.read().unwrap()[&id].metrics_json();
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
        app.agents.write().unwrap().insert(id, Agent::with_cmd(5, tx, cmd_tx));
        st.session_id = Some(5);
        push_node_config(&app, &[id]);
        assert_eq!(cmd_rx.try_recv().unwrap(), CONFIG_DIRTY_SIGNAL);
        let (wtx, mut wrx) = tokio::sync::oneshot::channel();
        app.ops_waiters.lock().unwrap().insert((id, 5, "r1".into()), wtx);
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
    }
}
