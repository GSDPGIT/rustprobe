//! RustProbe Agent entrypoint (`rustprobe-agent`): collects telemetry across
//! Linux, Windows, macOS, and FreeBSD and streams signed/CBOR updates to the Hub.

#[macro_use]
#[path = "../../test-support/scenarios.rs"]
mod scenarios;

#[cfg(test)]
#[path = "../../test-support/scratch.rs"]
mod scratch;

mod cbor_wire;
mod cli;
mod collect;
mod homelab;
mod inspect;
mod ops;
mod path_exit;
mod path_probe;
mod probe;
#[cfg(windows)]
mod service_win;
mod session;
mod sticky;
mod transport;

use anyhow::{bail, Context as _};
use tokio::sync::watch;

fn agent_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .build()
}

fn main() -> anyhow::Result<()> {
    cli::init_crypto();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let identity_only = match args.first().map(String::as_str) {
        Some("ops-keygen") => match args.as_slice() {
            [_, key] => return ops::generate_signing_key(key.as_ref()),
            _ => bail!("usage: rustprobe-agent ops-keygen <new-key.pem>"),
        },
        Some("ops-sign") => match args.as_slice() {
            [_, key, identity, action, tail @ ..] if tail.len() <= 1 => {
                let target = tail.first().map_or("", String::as_str);
                return ops::sign_operation(key.as_ref(), identity.as_ref(), action, target);
            }
            _ => bail!("usage: rustprobe-agent ops-sign <key.pem> <trusted-node-identity.json> <action> [target]"),
        },
        command => command == Some("ops-identity"),
    };
    let cfg = cli::parse_cli(args.into_iter().skip(usize::from(identity_only)))?;
    if identity_only {
        let dir = cfg.ops_state_dir.as_deref().context("set RUSTPROBE_OPS_STATE_DIR")?;
        let install_id = ops::installation_id(dir, false)
            .context("run the Agent once before exporting its operations identity")?;
        let id = ops::identity_for(&cfg.hub.token, &cfg.hub.url, &install_id);
        return write_identity(&mut std::io::stdout().lock(), &id);
    }

    #[cfg(windows)]
    if cfg.service {
        return service_win::run_as_windows_service(move |stop_rx| {
            if let Err(err) = serve(cfg, stop_rx) {
                eprintln!("Windows Agent stopped: {err:#}");
            }
        });
    }
    let (_stop_tx, stop_rx) = watch::channel(false);
    serve(cfg, stop_rx)
}

fn write_identity(out: &mut impl std::io::Write, identity: &ops::OpsIdentity) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *out, identity)?;
    out.write_all(b"\n").map_err(Into::into)
}

fn serve(cfg: cli::AgentConfig, stop_rx: watch::Receiver<bool>) -> anyhow::Result<()> {
    let rt = agent_runtime().context("tokio runtime")?;
    #[cfg(windows)]
    let service = cfg.service;
    let session = session::run_agent_loop(cfg, stop_rx);
    #[cfg(windows)]
    if service {
        let outcome = rt.block_on(session);
        rt.shutdown_timeout(std::time::Duration::from_secs(3));
        return outcome;
    }
    rt.block_on(session)
}

scenarios! {
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    shared {
        pub(crate) async fn loopback() -> (tokio::net::TcpListener, SocketAddr) {
            let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let address = socket.local_addr().unwrap();
            (socket, address)
        }

        use std::{
            net::SocketAddr, pin::Pin, task::{Context as TaskCtx, Poll}, time::Duration,
        };

        use anyhow::anyhow;
        use futures_util::Sink;
        use tokio::{sync::mpsc, time::Instant};
        use super::transport::{Message, WsError};

        use super::cli::{
            append_pem_roots, append_webpki_roots, build_auth_request, build_ws_url, cbor_flag_enabled,
            parse_env_file, parse_truthy, shared_tls_config, ws_buffer_config, MAX_MESSAGE,
        };
        use super::collect::{Metrics, PveInfo, RouteInfo, SmartInfo};
        use super::probe::{handshake, tcp_ping, PingTask, HANDSHAKE_DEADLINE, MAX_PING_TASKS};
        use super::session::{
            connect_any, decode_task_list, derive_echo_url, dial_hub, format_error_chain,
            next_backoff_secs, secondary_echo_is_v6, HubClock, sync_ping_workers,
            ProbeRunnerCtx, HUB_SILENCE,
        };
        use super::sticky::{encode_rpc, StickyEncoder};

        struct StalledSink;

        impl Sink<Message> for StalledSink {
            type Error = super::transport::WsError;
            fn poll_ready(self: Pin<&mut Self>, _: &mut TaskCtx<'_>) -> Poll<Result<(), WsError>> {
                Poll::Pending
            }
            fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), WsError> {
                unreachable!()
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut TaskCtx<'_>) -> Poll<Result<(), WsError>> {
                Poll::Pending
            }
            fn poll_close(self: Pin<&mut Self>, _: &mut TaskCtx<'_>) -> Poll<Result<(), WsError>> {
                Poll::Pending
            }
        }
    }

    @check {
        identity_export_writes_one_complete_record {
            let id = ops::identity_for("demo", "wss://example.com", "fixture");
            let mut buf = Vec::new();
            write_identity(&mut buf, &id)?;
            assert_eq!(buf, format!("{}\n", serde_json::to_string(&id)?).as_bytes());
        }

        backoff_glimpse_url_and_env_parsing {
            let mut secs = 0;
            for expected in [1, 2, 4, 8, 16, 32, 60, 60] {
                secs = next_backoff_secs(secs, Duration::ZERO);
                assert_eq!(secs, expected);
            }
            for (wait, up, next) in [(60, 3600, 1), (4, 29, 8), (4, 30, 1)] {
                assert_eq!(next_backoff_secs(wait, Duration::from_secs(up)), next);
            }
            for (primary, v4, v6, expected) in [
                (false, "10.0.0.5", "fd00::5", Some(true)),
                (false, "10.0.0.5", "", None),
                (true, "10.0.0.5", "2606:4700:4700::1111", Some(false)),
                (true, "1.1.1.1", "2001:db8::5", None),
            ] {
                assert_eq!(secondary_echo_is_v6(primary, v4, v6), expected);
            }

            let url = build_ws_url("https://hub.example.com/", false).unwrap();
            assert_eq!(url, "wss://hub.example.com/api/agent/ws");
            assert_eq!(derive_echo_url(&url).unwrap(), "wss://hub.example.com/api/agent/echo");
            assert!(derive_echo_url("wss://hub.example.com/other").is_err());

            for host in ["127.0.0.1", "[::1]", "localhost"] {
                let base = format!("{host}:28080");
                let parsed = build_ws_url(&format!("http://{base}"), false).unwrap();
                assert_eq!(parsed, format!("ws://{base}/api/agent/ws"));
            }
            for remote in [
                "http://hub.example.com",
                "http://127.attacker.example/",
                "http://[::ffff:127.0.0.1]:28080",
                "https://hub.example.com@evil.example.com/",
            ] {
                assert!(build_ws_url(remote, false).is_err(), "{remote}");
            }
            let allowed = build_ws_url("203.0.113.10:28080", true).unwrap();
            assert_eq!(allowed, "ws://203.0.113.10:28080/api/agent/ws");

            let auth = build_auth_request(&url, "s3cret").unwrap();
            assert_eq!(auth.headers()["authorization"], "Bearer s3cret");
            assert!(!auth.uri().to_string().contains("s3cret"));

            let env = parse_env_file("# c\nRUSTPROBE_SERVER = https://a.test\nRUSTPROBE_TOKEN=\"tk\"\nRUSTPROBE_IFACE='eth0'\nRUSTPROBE_ALLOW_PRIVATE_PING=1\n");
            for (key, expected) in [("SERVER", "https://a.test"), ("TOKEN", "tk"), ("IFACE", "eth0")] {
                let name = format!("RUSTPROBE_{key}");
                assert_eq!(env.get(&name).map(String::as_str), Some(expected));
            }
            assert!(parse_truthy(env.get("RUSTPROBE_ALLOW_PRIVATE_PING").unwrap()));
            assert!(cbor_flag_enabled(None) && cbor_flag_enabled(Some("true")) && !cbor_flag_enabled(Some("OFF")));
        }

        sticky_codec_task_envelopes_and_tls_store {
            let longest = format!("https://{}:65535/health", "a".repeat(253));
            let tasks = (0..MAX_PING_TASKS).map(|i| {
                serde_json::json!({"id": i64::MAX - i as i64, "target": longest, "interval": 3600, "kind": "icmp"})
            }).collect::<Vec<_>>();
            let wrapped = serde_json::json!({"tasks": tasks});
            let txt = encode_rpc("tasks", &wrapped, false).unwrap();
            let bin = encode_rpc("tasks", &wrapped, true).unwrap();
            assert!(txt.len() <= MAX_MESSAGE && bin.len() < txt.len());
            for request in [wrapped, serde_json::json!(tasks)] {
                let jobs = decode_task_list(request).unwrap();
                assert_eq!(jobs.len(), MAX_PING_TASKS);
                assert_eq!(jobs[0].id, i64::MAX);
            }

            let rt = super::agent_runtime().unwrap();
            let _guard = rt.enter();
            let (sender, _rx) = mpsc::channel(8);
            let mut ctx = ProbeRunnerCtx::new(sender, true, false, shared_tls_config());
            let mk = |id, target: &str| PingTask::fixture(id, target, 60);
            let mut workers = std::collections::HashMap::new();
            sync_ping_workers(&mut workers, vec![mk(1, "a:1"), mk(2, "b:2")], &ctx);
            let (id1, id2) = (workers[&1].handle.id(), workers[&2].handle.id());
            sync_ping_workers(&mut workers, vec![mk(1, "a:1"), mk(2, "c:3"), mk(3, "d:4")], &ctx);
            assert_eq!(workers.len(), 3);
            assert_eq!(workers[&1].handle.id(), id1);
            assert_ne!(workers[&2].handle.id(), id2);
            sync_ping_workers(&mut workers, (0..200).map(|i| mk(i, "f:6")).collect(), &ctx);
            assert_eq!(workers.len(), MAX_PING_TASKS);
            let previous = workers[&1].handle.id();
            ctx.reply_method = "ping.result";
            sync_ping_workers(&mut workers, vec![mk(1, "f:6")], &ctx);
            assert_eq!(workers.len(), 1);
            assert_ne!(workers[&1].handle.id(), previous);

            let mut sample = Metrics {
                containers_running: Some(2),
                containers_total: Some(3),
                smart: Some([SmartInfo { device: "nvme0n1".into(), model: "SSD".into(), health: "ok".into(), temp: Some(38.0), wear_pct: Some(1), power_hours: Some(100) }].into()),
                oom_kills: Some(0),
                routes: Some([RouteInfo { carrier: "CT".into(), detail: "59.43.*".into(), line: "CN2".into(), rtt_ms: Some(34) }].into()),
                pve: Some(PveInfo { lxc_running: 2, lxc_total: 3, qemu_running: 1, qemu_total: 1 }),
                ssh_failed: Some(7),
                ..Metrics::sample_frame((1.0, Some(0.3), Some(0.2)), [0.1, 0.2, 0.3], (100, 40, Some(20)))
            };
            (sample.uptime, sample.procs) = (10, 5);
            sample.boot_id = "b".into();
            sample.tcp = 1;
            (sample.disk_total, sample.disk_used) = (5, 2);
            let decode = |m: Message| -> serde_json::Value {
                let mut v: serde_json::Value = match m {
                    Message::Text(t) => serde_json::from_str(&t).unwrap(),
                    Message::Binary(b) => cbor_wire::decode(&b).unwrap(),
                    other => panic!("{other:?}"),
                };
                assert_eq!(v["method"].as_str(), Some("report"));
                v["params"].take()
            };
            let mut buf = Vec::new();
            let mut plain = StickyEncoder::default();
            let [text, binary] = [false, true].map(|cbor| decode(plain.encode_report(&sample, &mut buf, cbor).unwrap()));
            assert_eq!(text, binary);

            let full = serde_json::to_value(&sample).unwrap();
            for key in ["boot_id", "iface", "mem_total", "swap_total", "disk_total", "smart"] {
                let mut one = StickyEncoder::from_keys(&[key, key]);
                let first = decode(one.encode_report(&sample, &mut buf, true).unwrap());
                assert_eq!(first, full, "first report for {key}");
                let mut expected = full.clone();
                assert!(expected.as_object_mut().unwrap().remove(key).is_some());
                for cbor in [false, true] {
                    let delta = decode(one.encode_report(&sample, &mut buf, cbor).unwrap());
                    assert_eq!(delta["cpu"], 1.0);
                    assert_eq!(delta, expected, "only {key} should be omitted, cbor={cbor}");
                }
            }

            let mut enc = StickyEncoder::from_keys(&["boot_id", "disk_total", "smart"]);
            let f1 = decode(enc.encode_report(&sample, &mut buf, true).unwrap());
            assert_eq!(f1["boot_id"], "b");
            assert!(f1.get("smart").is_some());
            let f2 = decode(enc.encode_report(&sample, &mut buf, true).unwrap());
            assert!(f2.get("boot_id").is_none() && f2.get("disk_total").is_none() && f2.get("smart").is_none());
            sample.disk_total = 6;
            let f3 = decode(enc.encode_report(&sample, &mut buf, false).unwrap());
            assert!(f3.get("boot_id").is_none() && f3["disk_total"] == 6);

            let ws = ws_buffer_config();
            assert_eq!((ws.read_buffer_size, ws.write_buffer_size, ws.max_write_buffer_size), (4096, 4096, 16384));
            assert_eq!(ws.max_frame_size, Some(MAX_MESSAGE));
            assert_eq!(ws.max_message_size, Some(MAX_MESSAGE));
            let mut roots = rustls::RootCertStore::empty();
            assert_eq!(append_pem_roots(&mut roots, super::probe::UTC_CERT_PEM), 1);
            append_webpki_roots(&mut roots);
            let n = roots.len();
            append_webpki_roots(&mut roots);
            assert_eq!(roots.len(), n);
        }
    }

    @task {
        dual_stack_dial_prefers_ipv4_without_rewriting_ipv6_literals {
            let (_v4, endpoint) = loopback().await;
            let port = endpoint.port();
            let Ok(_v6) = tokio::net::TcpListener::bind(("::1", port)).await else {
                eprintln!("skipped: no IPv6 loopback on the same port");
                return anyhow::Ok(());
            };
            assert!(dial_hub("::1", port, true).await.unwrap().peer_addr().unwrap().is_ipv6());
            let addresses: Vec<_> = tokio::net::lookup_host(("localhost", port)).await?.collect();
            if !addresses.iter().any(SocketAddr::is_ipv4) || !addresses.iter().any(SocketAddr::is_ipv6) {
                eprintln!("skipped: localhost is not dual-stack");
                return anyhow::Ok(());
            }
            let native = dial_hub("localhost", port, false).await?;
            assert_eq!(native.peer_addr().unwrap(), addresses[0]);
            assert!(dial_hub("localhost", port, true).await.unwrap().peer_addr().unwrap().is_ipv4());
        }

        tcp_ping_dial_and_fallback_behavior {
            let (srv, addr) = loopback().await;
            tokio::spawn(async move { while srv.accept().await.is_ok() {} });
            let closed = SocketAddr::from(([127, 0, 0, 1], 1));
            for (endpoint, reachable) in [(addr, true), (closed, false)] {
                let elapsed = tcp_ping(&endpoint.to_string(), true).await.unwrap();
                assert!(if reachable { elapsed >= 0 } else { elapsed == -1 });
            }

            assert!(handshake([closed, addr].into_iter()).await >= 0);
            assert_eq!(handshake([closed, closed, closed, addr].into_iter()).await, -1);

            let err_line = format_error_chain(&dial_hub("127.0.0.1", 1, false).await.unwrap_err());
            assert!(err_line.starts_with("connect: 127.0.0.1:1: "));
            assert_eq!(err_line.matches("127.0.0.1").count(), 1);
        }
    }

    @paused {
        zero_interval_worker_ticks_at_floor_and_stops_on_removal {
            let (tx, mut rx) = mpsc::channel(4);
            let ctx = ProbeRunnerCtx::new(tx, false, false, shared_tls_config());
            // A filtered literal produces a result without DNS or a network connection.
            let task = PingTask::fixture(1, "127.0.0.1:1", 0);
            let mut workers = std::collections::HashMap::new();
            let conflict = task.clone().with_interval(60);
            sync_ping_workers(&mut workers, vec![task.clone(), conflict], &ctx);
            let original = workers[&1].handle.abort_handle();
            let timeout = Duration::from_secs(6);
            let mut next = async || tokio::time::timeout(timeout, rx.recv()).await.unwrap();
            next().await.unwrap();
            let start = Instant::now();
            next().await.unwrap();
            assert_eq!(start.elapsed(), Duration::from_secs(5));
            assert!(!original.is_finished());

            let changed = task.with_interval(60);
            sync_ping_workers(&mut workers, vec![changed.clone()], &ctx);
            next().await.unwrap();
            assert!(original.is_finished());
            let updated = workers[&1].handle.abort_handle();
            assert!(!updated.is_finished());
            let conflict = changed.clone().with_interval(9);
            sync_ping_workers(&mut workers, vec![conflict, changed.clone()], &ctx);
            assert_eq!(workers[&1].handle.id(), updated.id());
            updated.abort();
            let stopped = &mut workers.get_mut(&1).unwrap().handle;
            assert!(stopped.await.unwrap_err().is_cancelled());
            assert!(updated.is_finished());
            sync_ping_workers(&mut workers, vec![changed], &ctx);
            assert_ne!(workers[&1].handle.id(), updated.id());
            next().await.unwrap();
            sync_ping_workers(&mut workers, Vec::new(), &ctx);
            drop(ctx);
            assert!(next().await.is_none());
        }

        dial_fallback_and_write_silence_budget {
            #[cfg(target_os = "linux")]
            let (_hole, _q, dead) = {
                let sock = tokio::net::TcpSocket::new_v4().unwrap();
                sock.bind("127.0.0.1:0".parse().unwrap()).unwrap();
                let l = sock.listen(0).unwrap();
                let a = l.local_addr().unwrap();
                let q = std::net::TcpStream::connect(a);
                (l, q, a)
            };
            #[cfg(not(target_os = "linux"))]
            let dead = SocketAddr::from(([127, 0, 0, 1], 1));

            let (_live_srv, live) = loopback().await;
            #[cfg(target_os = "linux")]
            let start = Instant::now();
            let peer = connect_any(&[dead, live]).await.unwrap().peer_addr().unwrap();
            assert_eq!(peer, live);
            #[cfg(target_os = "linux")]
            assert_eq!(start.elapsed(), super::session::DIAL_FALLBACK);

            let mark = Instant::now();
            let frame = encode_rpc("hello", serde_json::json!({}), true).unwrap();
            assert!(HubClock(mark + HUB_SILENCE).send(&mut StalledSink, frame).await.is_err());
            assert_eq!(mark.elapsed(), HUB_SILENCE);
            for (budget, upper) in [(HANDSHAKE_DEADLINE, 1), (HUB_SILENCE, 120)] {
                assert!(budget < Duration::from_secs(upper));
            }
            assert!(HUB_SILENCE.as_secs() > 60);
            assert_eq!(format_error_chain(&anyhow!("reset").context("write")), "write: reset");
            // Equal Jitter stays exact at 1s and spreads [base/2, base] for higher bases
            assert_eq!(super::session::jittered_backoff(1, 12345), Duration::from_secs(1));
            assert_eq!(super::session::jittered_backoff(60, 0), Duration::from_secs(30));
            assert_eq!(super::session::jittered_backoff(60, 30_000), Duration::from_secs(60));
            let mid = super::session::jittered_backoff(60, 15_000);
            assert!(mid >= Duration::from_secs(30) && mid <= Duration::from_secs(60));
        }
    }
}
