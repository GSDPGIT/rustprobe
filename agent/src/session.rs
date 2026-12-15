//! Hub WebSocket lifecycle, dual-stack address glimpse, backoff dialing,
//! probe worker scheduling, and inbound RPC command dispatch.

use crate::transport::*;
use std::{collections::HashMap, path::Path, sync::Mutex};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    sync::{mpsc, watch, Semaphore},
    task::{JoinHandle, JoinSet},
    time::Instant,
};

use crate::cli::{build_auth_request, shared_tls_config, upgrade, AgentConfig, Hub};
use crate::collect::{self, Collector, Facts};
use crate::probe::{PingTask, HANDSHAKE_DEADLINE, MAX_PING_TASKS};
use crate::sticky::{encode_rpc, StickyEncoder};
use crate::{cbor_wire, homelab, inspect, ops, path_probe};

pub const CONNECT_DEADLINE: Duration = Duration::from_secs(120);
pub const DIAL_FALLBACK: Duration = Duration::from_secs(5);
pub const HUB_SILENCE: Duration = Duration::from_secs(90);
const FACTS_INTERVAL: Duration = Duration::from_secs(60);
const ECHO_DEADLINE: Duration = Duration::from_secs(15);
const ECHO_ATTEMPTS: u32 = 3;
const ECHO_RETRY_GAP: Duration = Duration::from_secs(30);

type InboundRpc = crate::sticky::RpcEnvelope<String, serde_json::Value>;

fn inbound(message: Message) -> Option<InboundRpc> {
    match message {
        Message::Text(body) => serde_json::from_str(&body).ok(),
        Message::Binary(bytes) => serde_json::from_value(cbor_wire::decode(&bytes).ok()?).ok(),
        _ => None,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HubCapabilities {
    sticky: Vec<String>,
}

#[derive(Serialize)]
struct InitialHello<'a> {
    #[serde(flatten)]
    facts: &'a Facts,
    #[serde(flatten)]
    capacities: collect::Capacities,
}

/// Workers only own the reply channel. They never hold a session or its socket.
#[derive(Clone)]
struct Replies {
    tx: mpsc::Sender<Message>,
    cbor: bool,
}

impl Replies {
    async fn post(&self, method: &str, value: impl Serialize) -> bool {
        // Malformed individual samples are skipped; a closed session ends the worker.
        match encode_rpc(method, value, self.cbor) {
            Ok(frame) => self.tx.send(frame).await.is_ok(),
            Err(_) => true,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProbeRunnerCtx {
    replies: Replies,
    pub(crate) reply_method: &'static str,
    allow_private: bool,
    tls_cfg: ClientTls,
}

struct SessionServices<'a> {
    report_period: Duration,
    collector: &'a Arc<Mutex<Collector>>,
    ops_verifier: &'a Arc<ops::OpsVerifier>,
    ops_identity: &'a ops::OpsIdentity,
    ops_gate: &'a Arc<Semaphore>,
    homelab_state: &'a homelab::SharedHomelab,
    path_node: Option<&'a Arc<path_probe::Node>>,
}

impl SessionServices<'_> {
    async fn sample<T: Send + 'static>(
        &self,
        read: impl FnOnce(&mut Collector) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let source = Arc::clone(self.collector);
        let sample = move || {
            let mut guard = source.lock().unwrap_or_else(|err| err.into_inner());
            read(&mut guard)
        };
        tokio::task::spawn_blocking(sample).await
    }
}

/// Delay after a missed tick rather than replaying work in a burst.
pub(crate) fn cadence(delay: Duration, period: Duration) -> tokio::time::Interval {
    let mut timer = tokio::time::interval_at(Instant::now() + delay, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}

// Delay the first deep poll, then run one sample at a time. Cancellation
// is owned by the caller's JoinSet, including while a sample is in flight.
pub(crate) async fn periodic(delay: Duration, interval: Duration, mut poll: impl AsyncFnMut()) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let mut ticks = cadence(Duration::ZERO, interval);
    loop {
        ticks.tick().await;
        poll().await;
    }
}

pub fn decode_task_list(mut params: serde_json::Value) -> Option<Vec<PingTask>> {
    if params.is_object() {
        params = params.get_mut("tasks")?.take();
    }
    serde_json::from_value(params).ok()
}

// Outbound traffic does not extend the receive deadline.
pub struct HubClock(pub Instant);

impl HubClock {
    fn inbound() -> Self {
        Self(Instant::now() + HUB_SILENCE)
    }

    fn remaining(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }

    fn expired() -> anyhow::Error {
        anyhow!("no frame from the hub in {}s", HUB_SILENCE.as_secs())
    }

    pub(crate) async fn send(&self, sink: &mut (impl futures_util::Sink<Message, Error = WsError> + Unpin), frame: Message) -> Result<()> {
        let budget = self.remaining();
        match tokio::time::timeout(budget, sink.send(frame)).await {
            Ok(written) => written.context("write"),
            Err(_) => bail!("write stalled for {}s", budget.as_secs()),
        }
    }
}

pub fn format_error_chain(err: &anyhow::Error) -> String {
    let mut joined = String::new();
    for part in err.chain().map(ToString::to_string) {
        if !joined.ends_with(&part) {
            if !joined.is_empty() {
                joined.push_str(": ");
            }
            joined.push_str(&part);
        }
    }
    joined
}

pub fn next_backoff_secs(prev_secs: u64, session_duration: Duration) -> u64 {
    match session_duration.as_secs() {
        0..30 => (prev_secs * 2).clamp(1, 60),
        _ => 1,
    }
}

pub fn secondary_echo_is_v6(primary_v6: bool, ipv4: &str, ipv6: &str) -> Option<bool> {
    let other = if primary_v6 { ipv4 } else { ipv6 };
    other.parse::<IpAddr>().is_ok_and(|ip| !collect::is_public(ip)).then_some(!primary_v6)
}

pub fn derive_echo_url(ws_session_url: &str) -> Result<String> {
    let prefix = ws_session_url.strip_suffix("/ws").context("server URL is not a session route")?;
    Ok(format!("{prefix}/echo"))
}

pub async fn run_agent_loop(
    cfg: AgentConfig,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    log_linux_mount_warnings();

    let path_svc = init_path_service(&cfg).await;
    let collector = Collector::new(cfg.ifaces);
    let interfaces = collector.counted_ifaces();
    let collector = Arc::new(Mutex::new(collector));
    #[cfg(windows)]
    wait_windows_disk_ready(&collector, &stop_rx).await;

    let tracked = interfaces.join(" ");
    eprintln!("counting traffic on: {}", if interfaces.is_empty() { "none" } else { &tracked });

    let ops_identity = cfg
        .admin_pubkey
        .and_then(|_| {
            cfg.ops_state_dir.as_deref().and_then(|dir| match ops::installation_id(dir, true) {
                Ok(id) => Some(ops::OpsIdentity::new(&cfg.hub.token, &cfg.hub.url, &id)),
                Err(err) => {
                    eprintln!("signed operations unavailable: {err:#}");
                    None
                }
            })
        })
        .unwrap_or_default();

    let homelab_state = homelab::new_shared_homelab(cfg.ops_state_dir.as_deref());
    let ops_verifier = Arc::new(ops::OpsVerifier::new(
        cfg.admin_pubkey,
        ops_identity.clone(),
        cfg.ops_state_dir,
        cfg.ops_restart_allowlist,
    ));
    let ops_gate = Arc::new(Semaphore::new(1));
    let services = SessionServices {
        report_period: cfg.report_period,
        collector: &collector,
        ops_verifier: &ops_verifier,
        ops_identity: &ops_identity,
        ops_gate: &ops_gate,
        homelab_state: &homelab_state,
        path_node: path_svc.as_ref().map(|svc| &svc.node),
    };

    let mut backoff = 0u64;
    while !*stop_rx.borrow() {
        let mut established = None;
        let outcome = run_single_session(&cfg.hub, &services, &mut established, &mut stop_rx).await;
        if *stop_rx.borrow() {
            break;
        }
        if let Err(err) = outcome {
            eprintln!("session ended: {}", format_error_chain(&err));
        }
        backoff = next_backoff_secs(backoff, established.map_or(Duration::ZERO, |t: Instant| t.elapsed()));
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
            _ = stop_rx.changed() => {}
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn log_linux_mount_warnings() {
    let own = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let (missing, reason) = std::fs::read_to_string("/proc/1/mounts").map_or_else(
        |_| (collect::shadowed_mounts(&own), "covered by another mount"),
        |host| (collect::hidden_mounts(&host, &own), "not visible to this service"),
    );
    for mp in missing {
        eprintln!("{mp} is {reason} and is not counted toward disk totals");
    }
    for (mp, err) in collect::unreadable_mounts(&own) {
        eprintln!("{mp} cannot be read ({err}) and is not counted toward disk totals");
    }
}

#[cfg(windows)]
async fn wait_windows_disk_ready(collector: &Arc<Mutex<Collector>>, stop_rx: &watch::Receiver<bool>) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while !collector.lock().unwrap_or_else(|e| e.into_inner()).disk_metrics_ready()
        && Instant::now() < deadline
        && !*stop_rx.borrow()
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn init_path_service(cfg: &AgentConfig) -> Option<path_probe::Service> {
    let inferred = cfg
        .ops_state_dir
        .as_deref()
        .and_then(Path::parent)
        .map(|parent| parent.join("path-probe.json"));
    let path = cfg.path_config.as_deref().or(inferred.as_deref())?;
    (cfg.path_config.is_some() || path.exists()).then_some(())?;
    let secure_or_local = cfg.hub.url.parse::<tokio_tungstenite::tungstenite::http::Uri>().is_ok_and(|uri| {
        uri.scheme_str() == Some("wss")
            || uri.host().is_some_and(|h| {
                h.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            })
    });
    if !secure_or_local {
        eprintln!("path probing disabled: use a TLS Hub or a local loopback Hub");
        return None;
    }
    match path_probe::open(path, cfg.path_config.is_none()).await {
        Ok(svc) => svc,
        Err(err) => {
            eprintln!("path probing disabled: {err:#}");
            None
        }
    }
}

async fn run_single_session(
    hub: &Hub,
    svc: &SessionServices<'_>,
    connected_at: &mut Option<Instant>,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let use_cbor = hub.use_cbor;
    let req = build_auth_request(&hub.url, &hub.token)?;
    let uri = req.uri();
    let secure = uri.scheme_str() == Some("wss");
    let host = uri.host().context("server URL has no host")?.trim_matches(['[', ']']);
    let route = ops::UpgradeContext {
        host: host.to_owned(),
        is_tls: secure,
        port: uri.port_u16().unwrap_or(if secure { 443 } else { 80 }),
        base_path: uri.path().strip_suffix("/api/agent/ws").unwrap_or_default().trim_end_matches('/').to_owned(),
        tls_cfg: shared_tls_config(),
    };

    let mut facts = svc.sample(Collector::facts).await.context("facts collection failed")?;
    let prefer_v4 = facts.ipv4.parse::<IpAddr>().is_ok_and(|ip| !collect::is_public(ip));

    let handshake_fut = async {
        let tcp = dial_hub(&route.host, route.port, prefer_v4).await?;
        let peer = tcp.peer_addr()?;
        upgrade(req, tcp).await.context("handshake").map(|ws| (ws, peer))
    };
    let (mut ws, peer) = tokio::select! {
        res = tokio::time::timeout(CONNECT_DEADLINE, handshake_fut) => {
            res.map_err(|_| anyhow!("no connection after {}s", CONNECT_DEADLINE.as_secs()))??
        }
        _ = stop_rx.changed() => return Ok(()),
    };
    eprintln!("connected to {peer}");
    *connected_at = Some(Instant::now());

    let mut echoes = JoinSet::new();
    let mut trigger_echo = |f: &Facts| {
        if let Some(use_v6) = secondary_echo_is_v6(peer.is_ipv6(), &f.ipv4, &f.ipv6) {
            echoes = JoinSet::new();
            let echo = run_echo_probe(hub.clone(), route.host.clone(), route.port, use_v6);
            echoes.spawn(echo);
        }
    };
    trigger_echo(&facts);

    let mut clock = HubClock::inbound();
    let caps = svc.sample(Collector::capacities).await.context("capacity collection failed")?;
    let hello = InitialHello { facts: &facts, capacities: caps };
    clock.send(&mut ws, encode_rpc("hello", &hello, use_cbor)?).await?;

    svc.ops_verifier.mark_connected();
    if svc.ops_verifier.available() {
        let identity = encode_rpc("ops_identity", svc.ops_identity, use_cbor)?;
        clock.send(&mut ws, identity).await?;
    }
    if let Some(node) = svc.path_node {
        let capability = encode_rpc("path_capability", node.capability(), use_cbor)?;
        clock.send(&mut ws, capability).await?;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Message>(64);
    let (restart_tx, mut restart_rx) = mpsc::channel::<()>(1);
    let mut path_jobs = JoinSet::<()>::new();
    let mut ping_workers = HashMap::new();
    let mut inspect_workers = JoinSet::new();
    let inspect_state = inspect::new_shared_inspector();
    let mut homelab_workers = JoinSet::new();
    let mut next_ssh_push = Instant::now();
    let mut active_node_cfg: Option<inspect::NodeConfig> = None;
    let mut sticky = StickyEncoder::default();
    let mut report_scratch = Vec::with_capacity(512);
    let mut runner = ProbeRunnerCtx::new(out_tx, use_cbor, hub.allow_private_ping, route.tls_cfg.clone());
    let tls_cfg = &route.tls_cfg;

    if let Err(err) = svc.sample(Collector::collect).await {
        eprintln!("initial metrics baseline collection failed: {err}");
    }

    let mut report_tick = cadence(Duration::from_secs(1), svc.report_period);
    let mut facts_tick = cadence(FACTS_INTERVAL, FACTS_INTERVAL);
    let mut consecutive_collect_err = 0u8;

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                    break Ok(());
                }
            }
            _ = report_tick.tick() => {
                let mut metrics = match svc.sample(Collector::collect).await {
                    Ok(m) => {
                        consecutive_collect_err = 0;
                        m
                    }
                    Err(err) => {
                        consecutive_collect_err = consecutive_collect_err.saturating_add(1);
                        eprintln!("metrics collection task failed ({consecutive_collect_err}/3): {err}");
                        if consecutive_collect_err >= 3 {
                            break Err(anyhow!("metrics collection failed 3 times consecutively: {err}"));
                        }
                        continue;
                    }
                };
                let snap = inspect::read_snapshot(&inspect_state);
                metrics.services = snap.services;
                metrics.routes = snap.routes;
                metrics.unlocks = snap.unlocks;

                if let Some(cfg) = active_node_cfg.as_ref().filter(|cfg| cfg.enable_homelab || cfg.enable_ssh_audit) {
                    let hl = homelab::take_snapshot(svc.homelab_state);
                    if cfg.enable_homelab {
                        metrics.pve = hl.pve;
                        metrics.ups = hl.ups;
                        metrics.zfs = hl.zfs;
                    }
                    if cfg.enable_ssh_audit {
                        metrics.ssh_failed = hl.ssh_failed;
                        metrics.ssh_status = hl.ssh_status;
                        if Instant::now() >= next_ssh_push {
                            if let Some(ev) = homelab::pending_ssh_event(svc.homelab_state) {
                                let frame = encode_rpc("ssh_event", ev, use_cbor)?;
                                clock.send(&mut ws, frame).await?;
                                next_ssh_push = Instant::now() + Duration::from_secs(15);
                            }
                        }
                    }
                }
                let frame = sticky.encode_report(&metrics, &mut report_scratch, use_cbor)?;
                clock.send(&mut ws, frame).await?;
            }
            _ = facts_tick.tick() => {
                match svc.sample(Collector::facts).await {
                    Err(err) => eprintln!("facts recheck task failed: {err}"),
                    Ok(fresh) if !Arc::ptr_eq(&fresh, &facts) && fresh != facts => {
                        if fresh.ipv4 != facts.ipv4 || fresh.ipv6 != facts.ipv6 {
                            trigger_echo(&fresh);
                        }
                        let frame = encode_rpc("hello", fresh.as_ref(), use_cbor)?;
                        clock.send(&mut ws, frame).await?;
                        facts = fresh;
                    }
                    Ok(_) => {}
                }
            }
            _ = tokio::time::sleep(clock.remaining()) => {
                break Err(HubClock::expired());
            }
            Some(_) = path_jobs.join_next() => {}
            Some(msg) = out_rx.recv() => {
                clock.send(&mut ws, msg).await?;
            }
            Some(()) = restart_rx.recv() => {
                while let Ok(pending) = out_rx.try_recv() {
                    let drain = HubClock(Instant::now() + Duration::from_secs(3));
                    let _ = drain.send(&mut ws, pending).await;
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                std::process::exit(0);
            }
            frame = ws.next() => {
                clock = HubClock::inbound();
                let Some(message) = frame.transpose()? else { return Ok(()) };
                let Some(rpc) = inbound(message) else { continue };
                match rpc.method.as_str() {
                    "tasks" | "ping.tasks" => {
                        if let Some(tasks) = decode_task_list(rpc.params) {
                            runner.reply_method = if rpc.method == "tasks" { "ping" } else { "ping.result" };
                            sync_ping_workers(&mut ping_workers, tasks, &runner);
                        }
                    }
                    "capabilities" => {
                        if let Ok(caps) = serde_json::from_value::<HubCapabilities>(rpc.params) {
                            sticky = StickyEncoder::from_keys(caps.sticky);
                        }
                    }
                    "node_config" => {
                        let rev = rpc.params.get("revision").and_then(serde_json::Value::as_str).map(str::to_string);
                        if let Ok(cfg) = serde_json::from_value::<inspect::NodeConfig>(rpc.params) {
                            if active_node_cfg.as_ref() != Some(&cfg) {
                                let (ssh_on, hl_on) = (cfg.enable_ssh_audit, cfg.enable_homelab);
                                let hl_changed = active_node_cfg.as_ref().is_none_or(|prev| {
                                    (prev.enable_ssh_audit, prev.enable_homelab) != (ssh_on, hl_on)
                                });
                                inspect::respawn_inspector(&mut inspect_workers, &cfg, &inspect_state, tls_cfg, false);
                                active_node_cfg = Some(cfg);
                                if hl_changed {
                                    homelab::respawn_homelab(&mut homelab_workers, ssh_on, hl_on, svc.homelab_state);
                                }
                            }
                            if let Some(revision) = rev {
                                let ack = encode_rpc("node_config_ack", serde_json::json!({"revision": revision}), use_cbor)?;
                                clock.send(&mut ws, ack).await?;
                            }
                        }
                    }
                    "ssh_event_ack" => {
                        if let Some(id) = rpc.params.get("id").and_then(serde_json::Value::as_str) {
                            homelab::acknowledge_ssh_event(svc.homelab_state, id);
                            next_ssh_push = Instant::now();
                        }
                    }
                    "path_probe" => {
                        if let (Some(node), Ok(cmd)) = (
                            svc.path_node,
                            serde_json::from_value::<path_probe::Command>(rpc.params),
                        ) {
                            if !path_probe::valid_id(&cmd.id) {
                                continue;
                            }
                            while path_jobs.try_join_next().is_some() {}
                            if path_jobs.is_empty() {
                                let node = Arc::clone(node);
                                let replies = runner.replies.clone();
                                path_jobs.spawn(async move {
                                    let result = node.measure(&cmd).await;
                                    let report = path_probe::Report { id: cmd.id, result };
                                    replies.post("path_result", report).await;
                                });
                            } else {
                                let busy = path_probe::Report { id: cmd.id, result: path_probe::Measurement::busy() };
                                let frame = encode_rpc("path_result", busy, use_cbor)?;
                                clock.send(&mut ws, frame).await?;
                            }
                        }
                    }
                    "reprobe" => {
                        if let Some(cfg) = &active_node_cfg {
                            if cfg.enable_route_check || cfg.enable_unlock_check {
                                inspect::respawn_inspector(&mut inspect_workers, cfg, &inspect_state, tls_cfg, true);
                            }
                        }
                    }
                    "ops_exec" => {
                        if let Ok(params) = serde_json::from_value::<ops::OpsExecParams>(rpc.params) {
                            if let Ok(permit) = Arc::clone(svc.ops_gate).try_acquire_owned() {
                                let verifier = Arc::clone(svc.ops_verifier);
                                let replies = runner.replies.clone();
                                let upg = route.clone();
                                let restart = restart_tx.clone();
                                tokio::spawn(async move {
                                    let (reply, needs_restart) =
                                        ops::handle_ops_exec_with_upgrade(&verifier, params, Some(&upg)).await;
                                    drop(permit);
                                    replies.post("ops_result", &reply).await;
                                    if needs_restart {
                                        let _ = restart.send(()).await;
                                    }
                                });
                            } else if let Ok(msg) = encode_rpc("ops_result", ops::busy_result(&params), use_cbor) {
                                clock.send(&mut ws, msg).await?;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

enum EchoOutcome {
    Done,
    Rejected(u16),
}

async fn run_echo_probe(hub: Hub, host: String, port: u16, v6: bool) {
    let fam = if v6 { "IPv6" } else { "IPv4" };
    for try_no in 1..=ECHO_ATTEMPTS {
        match tokio::time::timeout(ECHO_DEADLINE, probe_echo_once(&hub, &host, port, v6)).await {
            Ok(Ok(EchoOutcome::Done)) => return,
            Ok(Ok(EchoOutcome::Rejected(code))) => {
                eprintln!("hub answered {code} on echo route over {fam}; exit address not recorded");
                return;
            }
            Ok(Err(err)) => eprintln!("hub unreachable over {fam}: {}", format_error_chain(&err)),
            Err(_) => eprintln!("hub unreachable over {fam}: timed out"),
        }
        if try_no < ECHO_ATTEMPTS {
            tokio::time::sleep(ECHO_RETRY_GAP).await;
        }
    }
}

async fn hub_endpoints(host: &str, port: u16, family_v6: Option<bool>) -> Result<Vec<SocketAddr>> {
    let wanted = |addr: &SocketAddr| family_v6.is_none_or(|v6| addr.is_ipv6() == v6);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(std::iter::once(SocketAddr::new(ip, port)).filter(wanted).collect());
    }
    let resolved = tokio::net::lookup_host((host, port)).await.with_context(|| format!("resolve {host}"))?;
    Ok(resolved.filter(wanted).collect())
}

async fn probe_echo_once(hub: &Hub, host: &str, port: u16, v6: bool) -> Result<EchoOutcome> {
    let addrs = hub_endpoints(host, port, Some(v6)).await?;
    if addrs.is_empty() {
        return Ok(EchoOutcome::Done);
    }
    let tcp = connect_any(&addrs).await?;
    let req = build_auth_request(&derive_echo_url(&hub.url)?, &hub.token)?;
    match upgrade(req, tcp).await {
        Ok(_) => Ok(EchoOutcome::Done),
        Err(WsError::Http(resp)) => Ok(EchoOutcome::Rejected(resp.status().as_u16())),
        Err(err) => Err(anyhow::Error::new(err).context("handshake")),
    }
}

pub async fn dial_hub(host: &str, port: u16, prefer_v4: bool) -> Result<TcpStream> {
    let mut addrs = hub_endpoints(host, port, None).await?;
    if prefer_v4 && addrs.len() > 1 {
        addrs.sort_by_key(|sa| !sa.is_ipv4());
    }
    connect_any(&addrs).await.context("connect")
}

pub async fn connect_any(addrs: &[SocketAddr]) -> Result<TcpStream> {
    use std::fmt::Write;

    let Some((last, candidates)) = addrs.split_last() else { bail!("no address") };
    let mut errors = String::new();
    for addr in candidates {
        let attempt = tokio::time::timeout(DIAL_FALLBACK, TcpStream::connect(addr)).await;
        match attempt.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into())) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                let _ = write!(errors, "{addr}: {err}; ");
            }
        }
    }
    // The enclosing handshake, not the per-address fallback, bounds the last attempt.
    TcpStream::connect(last).await.map_err(|err| anyhow!("{errors}{last}: {err}"))
}

// A worker belongs to one session. Removing it or dropping the session
// (including early returns from serialization or I/O) always cancels it.
pub struct Worker {
    job: Arc<PingTask>,
    method: &'static str,
    matched: bool,
    pub handle: JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub fn sync_ping_workers(
    active: &mut HashMap<i64, Worker>,
    mut desired: Vec<PingTask>,
    ctx: &ProbeRunnerCtx,
) {
    if desired.len() > MAX_PING_TASKS {
        eprintln!("hub asked for {} ping tasks, capping at {MAX_PING_TASKS}", desired.len());
        desired.truncate(MAX_PING_TASKS);
    }
    // Drop exact matches from the launch list, including duplicates. A
    // stopped worker is never a match, even if the next schedule is identical.
    desired.retain(|task| {
        let Some(running) = active.get_mut(&task.id) else { return true };
        running.matched |= running.method == ctx.reply_method
            && running.job.as_ref() == task
            && !running.handle.is_finished();
        !running.matched
    });
    active.retain(|_, running| std::mem::take(&mut running.matched));
    for job in desired {
        active.entry(job.id).or_insert_with(|| ctx.launch(job));
    }
}

impl ProbeRunnerCtx {
    pub(crate) fn new(tx: mpsc::Sender<Message>, cbor: bool, allow_private: bool, tls_cfg: ClientTls) -> Self {
        let replies = Replies { tx, cbor };
        Self { replies, reply_method: "ping", allow_private, tls_cfg }
    }

    fn launch(&self, task: PingTask) -> Worker {
        let job = Arc::new(task);
        let handle = tokio::spawn(self.clone().run(job.clone()));
        Worker { job, method: self.reply_method, matched: false, handle }
    }

    async fn run(self, job: Arc<PingTask>) {
        let mut ticker = cadence(Duration::ZERO, job.period());
        let mut warned = false;
        let mut schedule = job.schedule(self.allow_private, &self.tls_cfg);
        while !self.replies.tx.is_closed() {
            ticker.tick().await;
            if let Some(result) = schedule.sample().await {
                if !self.replies.post(self.reply_method, result).await {
                    return;
                }
            } else if !warned {
                warned = true;
                let target = schedule.target();
                let ms = HANDSHAKE_DEADLINE.as_millis();
                eprintln!("{target}: DNS resolution exceeded {ms}ms; omitting sample");
            }
        }
    }
}

#[test]
fn initial_hello_keeps_flat_capacity_fields_in_both_formats() -> Result<()> {
    let facts = Facts { hostname: "edge".into(), ..Facts::default() };
    let capacities = collect::Capacities { mem_total: 13, swap_total: 2, disk_total: 55 };
    let hello = InitialHello { facts: &facts, capacities };
    let json = serde_json::to_value(&hello)?;
    assert_eq!(json["hostname"], "edge");
    assert_eq!(json["mem_total"], 13);
    assert_eq!(json["swap_total"], 2);
    assert_eq!(json["disk_total"], 55);
    assert!(json.get("capacities").is_none());
    assert_eq!(cbor_wire::decode(&cbor_wire::encode(&json)?)?, json);
    Ok(())
}
