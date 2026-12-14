//! Hub WebSocket lifecycle, dual-stack address glimpse, backoff dialing,
//! probe worker scheduling, and inbound RPC command dispatch.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{Sink, SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::cli::{build_auth_request, shared_tls_config, ws_buffer_config, ws_tls_connector, AgentConfig};
use crate::collect::{self, Collector, Facts};
use crate::probe::{self, JitterEstimator, PingTask, HANDSHAKE_DEADLINE, MAX_PING_TASKS};
use crate::sticky::{encode_rpc, StickyEncoder};
use crate::{cbor_wire, homelab, inspect, ops, path_probe};

pub const CONNECT_DEADLINE: Duration = Duration::from_secs(120);
pub const DIAL_FALLBACK: Duration = Duration::from_secs(5);
pub const HUB_SILENCE: Duration = Duration::from_secs(90);
const FACTS_INTERVAL: Duration = Duration::from_secs(60);
const ECHO_DEADLINE: Duration = Duration::from_secs(15);
const ECHO_ATTEMPTS: u32 = 3;
const ECHO_RETRY_GAP: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct InboundRpc {
    method: String,
    #[serde(default)]
    params: serde_json::Value,
}

#[derive(Deserialize)]
struct TaskEnvelope {
    tasks: Vec<PingTask>,
}

#[derive(Deserialize)]
struct HubCapabilities {
    #[serde(default)]
    sticky: Vec<String>,
}

#[derive(Serialize)]
struct InitialHello<'a> {
    #[serde(flatten)]
    facts: &'a Facts,
    #[serde(flatten)]
    capacities: collect::Capacities,
}

#[derive(Clone)]
pub struct ProbeRunnerCtx {
    pub tx: mpsc::Sender<Message>,
    pub reply_method: &'static str,
    pub allow_private: bool,
    pub use_cbor: bool,
    pub tls_cfg: Arc<rustls::ClientConfig>,
}

struct SessionServices<'a> {
    collector: &'a Arc<Mutex<Collector>>,
    ops_verifier: &'a Arc<ops::OpsVerifier>,
    ops_identity: &'a ops::OpsIdentity,
    ops_gate: &'a Arc<Semaphore>,
    homelab_state: &'a homelab::SharedHomelab,
    path_node: Option<&'a Arc<path_probe::Node>>,
}

pub fn decode_task_list(params: serde_json::Value) -> Option<Vec<PingTask>> {
    if params.is_array() {
        serde_json::from_value::<Vec<PingTask>>(params).ok()
    } else {
        serde_json::from_value::<TaskEnvelope>(params).ok().map(|env| env.tasks)
    }
}

pub async fn send_bounded(
    sink: &mut (impl Sink<Message, Error = WsError> + Unpin),
    frame: Message,
    budget: Duration,
) -> Result<()> {
    tokio::time::timeout(budget, sink.send(frame))
        .await
        .map_err(|_| anyhow!("write stalled for {}s", budget.as_secs()))?
        .context("write")
}

pub fn format_error_chain(err: &anyhow::Error) -> String {
    let mut joined = String::new();
    for part in err.chain().map(ToString::to_string) {
        if joined.ends_with(&part) {
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(": ");
        }
        joined.push_str(&part);
    }
    joined
}

pub fn silence_budget(last_frame: Instant) -> Duration {
    HUB_SILENCE.saturating_sub(last_frame.elapsed())
}

pub fn next_backoff_secs(prev_secs: u64, session_duration: Duration) -> u64 {
    if session_duration >= Duration::from_secs(30) {
        1
    } else {
        (prev_secs * 2).clamp(1, 60)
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
    ws_url: String,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    log_linux_mount_warnings();

    let path_svc = init_path_service(&cfg, &ws_url).await;
    let collector = Arc::new(Mutex::new(Collector::new(cfg.ifaces)));
    #[cfg(windows)]
    wait_windows_disk_ready(&collector, &stop_rx).await;

    let tracked = collector.lock().unwrap_or_else(|e| e.into_inner()).counted_ifaces();
    eprintln!(
        "counting traffic on: {}",
        if tracked.is_empty() { "none".to_string() } else { tracked.join(" ") }
    );

    let ops_identity = cfg
        .admin_pubkey
        .and_then(|_| {
            cfg.ops_state_dir.as_deref().and_then(|dir| match ops::installation_id(dir, true) {
                Ok(id) => Some(ops::OpsIdentity::new(&cfg.token, &ws_url, &id)),
                Err(err) => {
                    eprintln!("signed operations unavailable: {err:#}");
                    None
                }
            })
        })
        .unwrap_or_else(|| ops::OpsIdentity { node: String::new(), deployment: String::new() });

    let homelab_state = homelab::new_shared_homelab(cfg.ops_state_dir.as_deref());
    let ops_verifier = Arc::new(ops::OpsVerifier::new(
        cfg.admin_pubkey,
        ops_identity.clone(),
        cfg.ops_state_dir,
        cfg.ops_restart_allowlist,
    ));
    let ops_gate = Arc::new(Semaphore::new(1));
    let services = SessionServices {
        collector: &collector,
        ops_verifier: &ops_verifier,
        ops_identity: &ops_identity,
        ops_gate: &ops_gate,
        homelab_state: &homelab_state,
        path_node: path_svc.as_ref().map(|svc| &svc.node),
    };

    let mut backoff = 0u64;
    loop {
        if *stop_rx.borrow() {
            return Ok(());
        }
        let mut established = None;
        let outcome = run_single_session(
            &ws_url,
            &cfg.token,
            &services,
            cfg.interval,
            cfg.allow_private_ping,
            cfg.use_cbor,
            &mut established,
            &mut stop_rx,
        )
        .await;
        if *stop_rx.borrow() {
            return Ok(());
        }
        if let Err(err) = outcome {
            eprintln!("session ended: {}", format_error_chain(&err));
        }
        backoff = next_backoff_secs(backoff, established.map_or(Duration::ZERO, |t: Instant| t.elapsed()));
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn log_linux_mount_warnings() {
    let own = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    match std::fs::read_to_string("/proc/1/mounts") {
        Ok(host) => {
            for mp in collect::hidden_mounts(&host, &own) {
                eprintln!("{mp} is not visible to this service and is not counted toward disk totals");
            }
        }
        Err(_) => {
            for mp in collect::shadowed_mounts(&own) {
                eprintln!("{mp} is covered by another mount and is not counted toward disk totals");
            }
        }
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

async fn init_path_service(cfg: &AgentConfig, ws_url: &str) -> Option<path_probe::Service> {
    let inferred = cfg
        .ops_state_dir
        .as_deref()
        .and_then(Path::parent)
        .map(|parent| parent.join("path-probe.json"));
    let path = cfg.path_config.as_deref().or(inferred.as_deref())?;
    if cfg.path_config.is_none() && !path.exists() {
        return None;
    }
    let secure_or_local = ws_url.parse::<tokio_tungstenite::tungstenite::http::Uri>().is_ok_and(|uri| {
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

#[allow(clippy::too_many_arguments)]
async fn run_single_session(
    ws_url: &str,
    token: &str,
    svc: &SessionServices<'_>,
    interval_secs: u64,
    allow_private_ping: bool,
    use_cbor: bool,
    connected_at: &mut Option<Instant>,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let req = build_auth_request(ws_url, token)?;
    let uri = req.uri();
    let is_tls = uri.scheme_str() == Some("wss");
    let host = uri
        .host()
        .context("server URL has no host")?
        .trim_matches(['[', ']'])
        .to_string();
    let port = uri.port_u16().unwrap_or(if is_tls { 443 } else { 80 });
    let base_path = uri
        .path()
        .strip_suffix("/api/agent/ws")
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();

    let col = Arc::clone(svc.collector);
    let mut facts = tokio::task::spawn_blocking(move || col.lock().unwrap_or_else(|e| e.into_inner()).facts())
        .await
        .context("facts collection failed")?;
    let prefer_v4 = facts.ipv4.parse::<IpAddr>().is_ok_and(|ip| !collect::is_public(ip));

    let handshake_fut = async {
        let tcp = dial_hub(&host, port, prefer_v4).await?;
        let peer = tcp.peer_addr()?;
        let (ws, _) = tokio_tungstenite::client_async_tls_with_config(
            req,
            tcp,
            Some(ws_buffer_config()),
            ws_tls_connector(is_tls),
        )
        .await
        .context("handshake")?;
        anyhow::Ok((ws, peer))
    };
    let (mut ws, peer) = tokio::select! {
        res = tokio::time::timeout(CONNECT_DEADLINE, handshake_fut) => {
            res.map_err(|_| anyhow!("no connection after {}s", CONNECT_DEADLINE.as_secs()))??
        }
        _ = stop_rx.changed() => return Ok(()),
    };
    eprintln!("connected to {peer}");
    *connected_at = Some(Instant::now());

    let mut echo_task: Option<JoinHandle<()>> = None;
    let trigger_echo = |slot: &mut Option<JoinHandle<()>>, f: &Facts| {
        if let Some(use_v6) = secondary_echo_is_v6(peer.is_ipv6(), &f.ipv4, &f.ipv6) {
            if let Some(old) = slot.take() {
                old.abort();
            }
            *slot = Some(tokio::spawn(run_echo_probe(
                ws_url.to_string(),
                token.to_string(),
                host.clone(),
                port,
                use_v6,
            )));
        }
    };
    trigger_echo(&mut echo_task, &facts);

    let mut last_frame = Instant::now();
    let col = Arc::clone(svc.collector);
    let caps = tokio::task::spawn_blocking(move || col.lock().unwrap_or_else(|e| e.into_inner()).capacities())
        .await
        .context("capacity collection failed")?;
    let hello = InitialHello { facts: &facts, capacities: caps };
    send_bounded(&mut ws, encode_rpc("hello", &hello, use_cbor)?, silence_budget(last_frame)).await?;

    svc.ops_verifier.mark_connected();
    if svc.ops_verifier.available() {
        send_bounded(
            &mut ws,
            encode_rpc("ops_identity", svc.ops_identity, use_cbor)?,
            silence_budget(last_frame),
        )
        .await?;
    }
    if let Some(node) = svc.path_node {
        send_bounded(
            &mut ws,
            encode_rpc("path_capability", node.capability(), use_cbor)?,
            silence_budget(last_frame),
        )
        .await?;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Message>(64);
    let (restart_tx, mut restart_rx) = mpsc::channel::<()>(1);
    let mut path_jobs = JoinSet::<()>::new();
    let mut ping_workers: Vec<(PingTask, &'static str, JoinHandle<()>)> = Vec::new();
    let mut inspect_workers: Vec<JoinHandle<()>> = Vec::new();
    let inspect_state = inspect::new_shared_inspector();
    let mut homelab_workers: Vec<JoinHandle<()>> = Vec::new();
    let mut next_ssh_push = Instant::now();
    let mut active_node_cfg: Option<inspect::NodeConfig> = None;
    let mut sticky = StickyEncoder::default();
    let mut report_scratch = Vec::with_capacity(512);
    let tls_cfg = shared_tls_config();

    let col = Arc::clone(svc.collector);
    if let Err(err) = tokio::task::spawn_blocking(move || col.lock().unwrap_or_else(|e| e.into_inner()).collect()).await {
        eprintln!("initial metrics baseline collection failed: {err}");
    }

    let mut report_tick =
        tokio::time::interval_at(Instant::now() + Duration::from_secs(1), Duration::from_secs(interval_secs));
    report_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut facts_tick = tokio::time::interval_at(Instant::now() + FACTS_INTERVAL, FACTS_INTERVAL);
    facts_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut consecutive_collect_err = 0u8;

    let session_result = loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                    break Ok(());
                }
            }
            _ = report_tick.tick() => {
                let col = Arc::clone(svc.collector);
                let mut metrics = match tokio::task::spawn_blocking(move || {
                    col.lock().unwrap_or_else(|e| e.into_inner()).collect()
                }).await {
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

                if let Some(cfg) = &active_node_cfg {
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
                                if let Err(err) = send_bounded(&mut ws, frame, silence_budget(last_frame)).await {
                                    break Err(err);
                                }
                                next_ssh_push = Instant::now() + Duration::from_secs(15);
                            }
                        }
                    }
                }
                let frame = sticky.encode_report(&metrics, &mut report_scratch, use_cbor)?;
                if let Err(err) = send_bounded(&mut ws, frame, silence_budget(last_frame)).await {
                    break Err(err);
                }
            }
            _ = facts_tick.tick() => {
                let col = Arc::clone(svc.collector);
                let fresh = match tokio::task::spawn_blocking(move || {
                    col.lock().unwrap_or_else(|e| e.into_inner()).facts()
                }).await {
                    Ok(f) => f,
                    Err(err) => {
                        eprintln!("facts recheck task failed: {err}");
                        continue;
                    }
                };
                if fresh == facts {
                    continue;
                }
                if (&fresh.ipv4, &fresh.ipv6) != (&facts.ipv4, &facts.ipv6) {
                    trigger_echo(&mut echo_task, &fresh);
                }
                let frame = encode_rpc("hello", &fresh, use_cbor)?;
                if let Err(err) = send_bounded(&mut ws, frame, silence_budget(last_frame)).await {
                    break Err(err);
                }
                facts = fresh;
            }
            _ = tokio::time::sleep(silence_budget(last_frame)) => {
                break Err(anyhow!("no frame from the hub in {}s", HUB_SILENCE.as_secs()));
            }
            Some(_) = path_jobs.join_next() => {}
            Some(msg) = out_rx.recv() => {
                if let Err(err) = send_bounded(&mut ws, msg, silence_budget(last_frame)).await {
                    break Err(err);
                }
            }
            Some(()) = restart_rx.recv() => {
                while let Ok(pending) = out_rx.try_recv() {
                    let _ = send_bounded(&mut ws, pending, Duration::from_secs(3)).await;
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                std::process::exit(0);
            }
            frame = ws.next() => {
                last_frame = Instant::now();
                let rpc = match frame {
                    Some(Ok(Message::Text(txt))) => serde_json::from_str::<InboundRpc>(&txt).ok(),
                    Some(Ok(Message::Binary(bin))) => {
                        cbor_wire::decode(&bin).ok().and_then(|v| serde_json::from_value::<InboundRpc>(v).ok())
                    }
                    Some(Ok(_)) => None,
                    Some(Err(err)) => break Err(err.into()),
                    None => break Ok(()),
                };
                let Some(rpc) = rpc else { continue };
                match rpc.method.as_str() {
                    "tasks" | "ping.tasks" => {
                        let reply = if rpc.method == "tasks" { "ping" } else { "ping.result" };
                        if let Some(tasks) = decode_task_list(rpc.params) {
                            let ctx = ProbeRunnerCtx {
                                tx: out_tx.clone(),
                                reply_method: reply,
                                allow_private: allow_private_ping,
                                use_cbor,
                                tls_cfg: Arc::clone(&tls_cfg),
                            };
                            sync_ping_workers(&mut ping_workers, tasks, &ctx);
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
                                active_node_cfg = Some(cfg.clone());
                                inspect::respawn_inspector(&mut inspect_workers, cfg, &inspect_state, &tls_cfg, false);
                                if hl_changed {
                                    homelab::respawn_homelab(&mut homelab_workers, ssh_on, hl_on, svc.homelab_state);
                                }
                            }
                            if let Some(revision) = rev {
                                let ack = encode_rpc("node_config_ack", serde_json::json!({"revision": revision}), use_cbor)?;
                                if let Err(err) = send_bounded(&mut ws, ack, silence_budget(last_frame)).await {
                                    break Err(err);
                                }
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
                                let tx = out_tx.clone();
                                path_jobs.spawn(async move {
                                    let result = node.measure(&cmd).await;
                                    let report = path_probe::Report { id: cmd.id, result };
                                    if let Ok(msg) = encode_rpc("path_result", report, use_cbor) {
                                        let _ = tx.send(msg).await;
                                    }
                                });
                            } else {
                                let busy = path_probe::Report { id: cmd.id, result: path_probe::Measurement::busy() };
                                let frame = encode_rpc("path_result", busy, use_cbor)?;
                                if let Err(err) = send_bounded(&mut ws, frame, silence_budget(last_frame)).await {
                                    break Err(err);
                                }
                            }
                        }
                    }
                    "reprobe" => {
                        if let Some(cfg) = active_node_cfg.clone() {
                            if cfg.enable_route_check || cfg.enable_unlock_check {
                                inspect::respawn_inspector(&mut inspect_workers, cfg, &inspect_state, &tls_cfg, true);
                            }
                        }
                    }
                    "ops_exec" => {
                        if let Ok(params) = serde_json::from_value::<ops::OpsExecParams>(rpc.params) {
                            if let Ok(permit) = Arc::clone(svc.ops_gate).try_acquire_owned() {
                                let verifier = Arc::clone(svc.ops_verifier);
                                let tx = out_tx.clone();
                                let upg = ops::UpgradeContext {
                                    host: host.clone(),
                                    port,
                                    is_tls,
                                    base_path: base_path.clone(),
                                    tls_cfg: Arc::clone(&tls_cfg),
                                };
                                let restart = restart_tx.clone();
                                tokio::spawn(async move {
                                    let (reply, needs_restart) =
                                        ops::handle_ops_exec_with_upgrade(&verifier, params, Some(&upg)).await;
                                    drop(permit);
                                    if let Ok(msg) = encode_rpc("ops_result", &reply, use_cbor) {
                                        let _ = tx.send(msg).await;
                                    }
                                    if needs_restart {
                                        let _ = restart.send(()).await;
                                    }
                                });
                            } else if let Ok(msg) = encode_rpc("ops_result", ops::busy_result(&params), use_cbor) {
                                if let Err(err) = send_bounded(&mut ws, msg, silence_budget(last_frame)).await {
                                    break Err(err);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    if let Some(h) = echo_task {
        h.abort();
    }
    for (_, _, h) in ping_workers {
        h.abort();
    }
    for h in inspect_workers {
        h.abort();
    }
    for h in homelab_workers {
        h.abort();
    }
    session_result
}

enum EchoOutcome {
    Done,
    Rejected(u16),
}

async fn run_echo_probe(ws_url: String, token: String, host: String, port: u16, v6: bool) {
    let fam = if v6 { "IPv6" } else { "IPv4" };
    for try_no in 1..=ECHO_ATTEMPTS {
        match tokio::time::timeout(ECHO_DEADLINE, probe_echo_once(&ws_url, &token, &host, port, v6)).await {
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

async fn probe_echo_once(ws_url: &str, token: &str, host: &str, port: u16, v6: bool) -> Result<EchoOutcome> {
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_ipv6() == v6 { vec![SocketAddr::new(ip, port)] } else { Vec::new() }
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .with_context(|| format!("resolve {host}"))?
            .filter(|sa| sa.is_ipv6() == v6)
            .collect()
    };
    if addrs.is_empty() {
        return Ok(EchoOutcome::Done);
    }
    let tcp = connect_any(&addrs).await?;
    let req = build_auth_request(&derive_echo_url(ws_url)?, token)?;
    let use_tls = req.uri().scheme_str() == Some("wss");
    match tokio_tungstenite::client_async_tls_with_config(
        req,
        tcp,
        Some(ws_buffer_config()),
        ws_tls_connector(use_tls),
    )
    .await
    {
        Ok(_) => Ok(EchoOutcome::Done),
        Err(WsError::Http(resp)) => Ok(EchoOutcome::Rejected(resp.status().as_u16())),
        Err(err) => Err(anyhow::Error::new(err).context("handshake")),
    }
}

pub async fn dial_hub(host: &str, port: u16, prefer_v4: bool) -> Result<TcpStream> {
    let mut addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port)).await.with_context(|| format!("resolve {host}"))?.collect()
    };
    if prefer_v4 {
        addrs.sort_by_key(|sa| !sa.is_ipv4());
    }
    connect_any(&addrs).await.context("connect")
}

pub async fn connect_any(addrs: &[SocketAddr]) -> Result<TcpStream> {
    let mut errors = Vec::new();
    for (idx, addr) in addrs.iter().enumerate() {
        let fut = TcpStream::connect(addr);
        let res = if idx + 1 < addrs.len() {
            tokio::time::timeout(DIAL_FALLBACK, fut)
                .await
                .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
        } else {
            fut.await
        };
        match res {
            Ok(stream) => return Ok(stream),
            Err(err) => errors.push(format!("{addr}: {err}")),
        }
    }
    if errors.is_empty() {
        bail!("no address");
    }
    bail!("{}", errors.join("; "))
}

pub fn sync_ping_workers(
    active: &mut Vec<(PingTask, &'static str, JoinHandle<()>)>,
    mut desired: Vec<PingTask>,
    ctx: &ProbeRunnerCtx,
) {
    if desired.len() > MAX_PING_TASKS {
        eprintln!("hub asked for {} ping tasks, capping at {MAX_PING_TASKS}", desired.len());
        desired.truncate(MAX_PING_TASKS);
    }
    active.retain(|(task, method, handle)| {
        let keep = *method == ctx.reply_method && desired.contains(task);
        if !keep {
            handle.abort();
        }
        keep
    });
    for task in desired {
        if active.iter().any(|(existing, _, _)| existing.id == task.id) {
            continue;
        }
        let job = task.clone();
        let runner = ctx.clone();
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(job.interval.clamp(5, 3600)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut warned = false;
            let mut jitter = JitterEstimator::default();
            loop {
                ticker.tick().await;
                let Some(mut res) = probe::execute_probe(&job, runner.allow_private, &runner.tls_cfg).await
                else {
                    if !std::mem::replace(&mut warned, true) {
                        eprintln!(
                            "{}: DNS resolution exceeded {}ms; omitting sample",
                            job.target,
                            HANDSHAKE_DEADLINE.as_millis()
                        );
                    }
                    continue;
                };
                res.jitter_ms = jitter.update(res.latency_ms);
                let Ok(frame) = encode_rpc(runner.reply_method, &res, runner.use_cbor) else {
                    continue;
                };
                if runner.tx.send(frame).await.is_err() {
                    return;
                }
            }
        });
        active.push((task, ctx.reply_method, handle));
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
