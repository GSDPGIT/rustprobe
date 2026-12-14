//! v4.0 Background Inspector:
//! 1. Watched service / process / local-port health checks (`services`, every 10s)
//! 2. Carrier return-route ASN/hop fingerprinting (`routes`, opt-in every 12h)
//! 3. Non-intrusive Streaming & AI region unlock checks (`unlocks`, opt-in every 12h)

use std::net::IpAddr;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::pki_types::ServerName;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio_rustls::TlsConnector;

use crate::collect::{RouteInfo, ServiceStatus, UnlockInfo};

const MAX_WATCH_TARGETS: usize = 16;
const SERVICE_CHECK_INTERVAL: Duration = Duration::from_secs(10);
const DEEP_PROBE_INTERVAL: Duration = Duration::from_secs(12 * 3600);
const TRACE_DEADLINE: Duration = Duration::from_secs(10);
const UNLOCK_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct NodeConfig {
    #[serde(default)]
    pub watch_targets: Vec<String>,
    #[serde(default)]
    pub enable_route_check: bool,
    #[serde(default)]
    pub enable_unlock_check: bool,
    #[serde(default)]
    pub enable_ssh_audit: bool,
    #[serde(default)]
    pub enable_homelab: bool,
}

#[derive(Default, Clone)]
pub struct InspectorSnapshot {
    pub services: Vec<ServiceStatus>,
    pub routes: Vec<RouteInfo>,
    pub unlocks: Vec<UnlockInfo>,
}

pub type SharedInspector = Arc<Mutex<InspectorSnapshot>>;

pub fn new_shared_inspector() -> SharedInspector {
    Arc::new(Mutex::new(InspectorSnapshot::default()))
}

pub fn read_snapshot(shared: &SharedInspector) -> InspectorSnapshot {
    shared.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Spawns or replaces the background inspector tasks for the active `NodeConfig`.
/// When `immediate` is true (e.g. on an admin `reprobe` RPC), route and unlock
/// checks start immediately without the initial startup stagger delay.
pub fn respawn_inspector(
    handles: &mut Vec<tokio::task::JoinHandle<()>>,
    cfg: NodeConfig,
    shared: &SharedInspector,
    tls_cfg: &Arc<rustls::ClientConfig>,
    immediate: bool,
) {
    for h in handles.drain(..) {
        h.abort();
    }

    let targets: Vec<String> = cfg
        .watch_targets
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.len() <= 96)
        .take(MAX_WATCH_TARGETS)
        .collect();

    if targets.is_empty() {
        if let Ok(mut g) = shared.lock() {
            g.services.clear();
        }
    } else {
        let state = Arc::clone(shared);
        handles.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SERVICE_CHECK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let results = check_all_services(&targets).await;
                if let Ok(mut g) = state.lock() {
                    g.services = results;
                }
            }
        }));
    }

    if cfg.enable_route_check {
        let state = Arc::clone(shared);
        handles.push(tokio::spawn(async move {
            if !immediate {
                tokio::time::sleep(Duration::from_secs(12)).await;
            }
            let mut ticker = tokio::time::interval(DEEP_PROBE_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let routes = probe_carrier_routes().await;
                if !routes.is_empty() {
                    if let Ok(mut g) = state.lock() {
                        g.routes = routes;
                    }
                }
            }
        }));
    } else if let Ok(mut g) = shared.lock() {
        g.routes.clear();
    }

    if cfg.enable_unlock_check {
        let state = Arc::clone(shared);
        let tls = Arc::clone(tls_cfg);
        handles.push(tokio::spawn(async move {
            if !immediate {
                tokio::time::sleep(Duration::from_secs(16)).await;
            }
            let mut ticker = tokio::time::interval(DEEP_PROBE_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let unlocks = probe_unlocks(&tls).await;
                if !unlocks.is_empty() {
                    if let Ok(mut g) = state.lock() {
                        g.unlocks = unlocks;
                    }
                }
            }
        }));
    } else if let Ok(mut g) = shared.lock() {
        g.unlocks.clear();
    }
}

// ---- 1. Service / Process / Port Health Watcher ----

fn is_safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
}

async fn check_all_services(targets: &[String]) -> Vec<ServiceStatus> {
    #[cfg(target_os = "linux")]
    let linux_ports = read_linux_listening_ports();
    #[cfg(target_os = "linux")]
    let linux_procs = read_linux_process_names();
    #[cfg(windows)]
    let win_procs = read_windows_process_names();

    let mut out = Vec::with_capacity(targets.len());
    for raw in targets {
        let (kind, name) = match raw.split_once(':') {
            Some((k, n)) => (k.trim().to_ascii_lowercase(), n.trim()),
            None => {
                if raw.bytes().all(|b| b.is_ascii_digit()) {
                    ("port".to_owned(), raw.as_str())
                } else {
                    ("proc".to_owned(), raw.as_str())
                }
            }
        };
        if name.is_empty() {
            continue;
        }

        let (ok, detail) = match kind.as_str() {
            "port" => {
                if let Some(port) = name.parse::<u16>().ok().filter(|&p| p > 0) {
                    #[cfg(target_os = "linux")]
                    let listening = linux_ports.contains(&port);
                    #[cfg(not(target_os = "linux"))]
                    let listening = probe_local_port(port).await;
                    (listening, if listening { format!("listening :{port}") } else { format!("closed :{port}") })
                } else {
                    (false, "invalid port".into())
                }
            }
            "systemd" => {
                if is_safe_identifier(name) {
                    let active = check_systemd_unit(name).await;
                    (active, if active { "active".into() } else { "inactive".into() })
                } else {
                    (false, "invalid unit".into())
                }
            }
            "win_svc" => {
                if is_safe_identifier(name) {
                    let running = check_windows_service(name);
                    (running, if running { "running".into() } else { "stopped".into() })
                } else {
                    (false, "invalid service".into())
                }
            }
            _ => {
                if is_safe_identifier(name) {
                    #[cfg(target_os = "linux")]
                    let alive = linux_procs.iter().any(|p| p.eq_ignore_ascii_case(name));
                    #[cfg(windows)]
                    let alive = win_procs.iter().any(|p| p.eq_ignore_ascii_case(name) || p.eq_ignore_ascii_case(&format!("{name}.exe")));
                    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
                    let alive = check_bsd_proc(name).await;
                    (alive, if alive { "running".into() } else { "not found".into() })
                } else {
                    (false, "invalid process".into())
                }
            }
        };

        let norm_kind = match kind.as_str() {
            "port" | "systemd" | "win_svc" => kind,
            _ => "proc".into(),
        };
        out.push(ServiceStatus {
            detail,
            kind: norm_kind,
            name: name.to_owned(),
            ok,
            target: raw.clone(),
        });
    }
    out
}

#[cfg(target_os = "linux")]
pub(crate) fn read_linux_listening_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for line in text.lines().skip(1) {
            let mut cols = line.split_ascii_whitespace();
            let _slot = cols.next();
            let Some(local) = cols.next() else { continue };
            let _rem = cols.next();
            let Some(state) = cols.next() else { continue };
            // `0A` == `TCP_LISTEN`
            if state != "0A" {
                continue;
            }
            if let Some((_, hex_port)) = local.rsplit_once(':') {
                if let Ok(port) = u16::from_str_radix(hex_port, 16) {
                    if !ports.contains(&port) {
                        ports.push(port);
                    }
                }
            }
        }
    }
    ports
}

#[cfg(target_os = "linux")]
fn read_linux_process_names() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else { return out };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        if !fname.as_encoded_bytes().iter().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
            let trimmed = comm.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
async fn probe_local_port(port: u16) -> bool {
    let v4 = tokio::time::timeout(
        Duration::from_millis(200),
        TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
    )
    .await;
    if matches!(v4, Ok(Ok(_))) {
        return true;
    }
    let v6 = tokio::time::timeout(
        Duration::from_millis(200),
        TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port)),
    )
    .await;
    matches!(v6, Ok(Ok(_)))
}

async fn check_systemd_unit(unit: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let full = if unit.contains('.') { unit.to_owned() } else { format!("{unit}.service") };
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            Command::new("systemctl")
                .args(["is-active", "--quiet", "--", &full])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await;
        matches!(res, Ok(Ok(st)) if st.success())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = unit;
        false
    }
}

fn check_windows_service(name: &str) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
            SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
        };
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return false;
            }
            let wide: Vec<u16> = format!("{name}\0").encode_utf16().collect();
            let svc = OpenServiceW(scm, wide.as_ptr(), SERVICE_QUERY_STATUS);
            if svc.is_null() {
                let _ = CloseServiceHandle(scm);
                return false;
            }
            let mut status: SERVICE_STATUS = std::mem::zeroed();
            let ok = QueryServiceStatus(svc, &raw mut status);
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            ok != 0 && status.dwCurrentState == SERVICE_RUNNING
        }
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        false
    }
}

#[cfg(windows)]
pub(crate) fn read_windows_process_names() -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut names = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return names;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &raw mut entry) != 0 {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if !exe.is_empty() {
                    names.push(exe);
                }
                if Process32NextW(snap, &raw mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    names
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
async fn check_bsd_proc(name: &str) -> bool {
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("pgrep")
            .args(["-x", "--", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await;
    matches!(res, Ok(Ok(st)) if st.success())
}

// ---- 2. Carrier Return-Route Fingerprinting ----

const CARRIER_TARGETS: &[(&str, &str)] = &[
    ("CT", "113.108.81.189"),
    ("CU", "210.21.196.6"),
    ("CM", "120.196.165.24"),
];

/// Classifies an ordered list of return-route hop IPs into well-known carrier
/// backbone / premium route tiers (`CN2 GIA`, `163`, `CU 9929`, `CU 4837`, `CMIN2`, `CMI`, etc.).
pub fn classify_route_hops(carrier: &str, hops: &[IpAddr]) -> (&'static str, &'static str) {
    let mut has_59_43 = false;
    let mut has_202_97 = false;
    let mut has_9929 = false;
    let mut has_4837 = false;
    let mut has_cmin2 = false;
    let mut has_cmi = false;
    let mut has_ctg = false;

    for ip in hops {
        let IpAddr::V4(v4) = ip else { continue };
        let [a, b, c, _] = v4.octets();
        if a == 59 && b == 43 {
            has_59_43 = true;
        } else if a == 202 && b == 97 {
            has_202_97 = true;
        } else if (a == 218 && b == 105) || (a == 210 && b == 51) {
            has_9929 = true;
        } else if a == 219 && b == 158 {
            has_4837 = true;
        } else if (a == 223 && b == 118) || (a == 223 && b == 120 && matches!(c, 2 | 16 | 17 | 19)) {
            has_cmin2 = true;
        } else if (a == 223 && b == 120) || (a == 221 && b == 183) || (a == 221 && b == 176) {
            has_cmi = true;
        } else if a == 203 && b == 22 {
            has_ctg = true;
        }
    }

    if has_59_43 && has_202_97 {
        return ("CN2 GT", "AS4809/AS4134 混合半程");
    }
    if has_59_43 {
        return ("CN2 GIA", "59.43.* 全程精品网");
    }
    if has_9929 {
        return ("CU 9929", "AS9929 联通精品网");
    }
    if has_cmin2 {
        return ("CMIN2", "AS58807 移动精品网");
    }
    if has_ctg {
        return ("CTGNet", "AS23764 电信国际精品");
    }
    if has_202_97 {
        return ("163 骨干", "AS4134 202.97.* 普通直连");
    }
    if has_4837 {
        return ("CU 4837", "AS4837 联通普通骨干");
    }
    if has_cmi {
        return ("CMI", "AS58453 移动国际直连");
    }

    match carrier {
        "CT" => ("CT 国际", "国际 BGP 路由"),
        "CU" => ("CU 国际", "国际 BGP 路由"),
        "CM" => ("CM 国际", "国际 BGP 路由"),
        _ => ("BGP", "国际直连路由"),
    }
}

async fn probe_carrier_routes() -> Vec<RouteInfo> {
    let (ct, cu, cm) = tokio::join!(
        probe_one_carrier(CARRIER_TARGETS[0].0, CARRIER_TARGETS[0].1),
        probe_one_carrier(CARRIER_TARGETS[1].0, CARRIER_TARGETS[1].1),
        probe_one_carrier(CARRIER_TARGETS[2].0, CARRIER_TARGETS[2].1),
    );
    [ct, cu, cm].into_iter().flatten().collect()
}

async fn probe_one_carrier(carrier: &str, target: &str) -> Option<RouteInfo> {
    let (hops, rtt_ms) = run_traceroute(target).await?;
    if hops.is_empty() {
        return None;
    }
    let (line, detail) = classify_route_hops(carrier, &hops);
    Some(RouteInfo {
        carrier: carrier.to_owned(),
        detail: detail.to_owned(),
        line: line.to_owned(),
        rtt_ms,
    })
}

/// Zero-dependency Linux native UDP traceroute using unprivileged `IP_RECVERR` +
/// incrementing `IP_TTL`. Works inside `NoNewPrivileges=yes` / non-root systemd
/// sandboxes without `CAP_NET_RAW` or any external `traceroute`/`mtr` binary.
#[cfg(target_os = "linux")]
fn native_udp_traceroute_linux(target: &str) -> Option<(Vec<IpAddr>, Option<u32>)> {
    use std::net::Ipv4Addr;
    use std::time::Instant;

    let dst_ip: Ipv4Addr = target.parse().ok()?;
    let dst_octets = dst_ip.octets();

    struct FdGuard(libc::c_int);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: `self.0` is an owned socket file descriptor created by `libc::socket`.
                unsafe {
                    libc::close(self.0);
                }
            }
        }
    }

    // SAFETY: Standard POSIX socket creation with valid AF_INET/SOCK_DGRAM arguments.
    let raw_fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if raw_fd < 0 {
        return None;
    }
    let fd = FdGuard(raw_fd);

    let one: libc::c_int = 1;
    // SAFETY: `fd.0` is valid and `one` points to a properly aligned `c_int`.
    let recverr_rc = unsafe {
        libc::setsockopt(
            fd.0,
            libc::IPPROTO_IP,
            libc::IP_RECVERR,
            (&raw const one).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if recverr_rc != 0 {
        return None;
    }

    let mut hops: Vec<IpAddr> = Vec::new();
    let mut last_rtt: Option<u32> = None;
    let mut silent_streak = 0u8;
    let payload = b"leep";

    for ttl in 1..=18u8 {
        let ttl_val: libc::c_int = i32::from(ttl);
        // SAFETY: `fd.0` is valid and `ttl_val` is a valid `c_int`.
        let rc = unsafe {
            libc::setsockopt(
                fd.0,
                libc::IPPROTO_IP,
                libc::IP_TTL,
                (&raw const ttl_val).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            break;
        }

        // SAFETY: Zero-initialized `sockaddr_in` populated with valid IPv4 address and port.
        let mut dst_sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        dst_sa.sin_family = libc::AF_INET as libc::sa_family_t;
        dst_sa.sin_port = (33434u16 + u16::from(ttl)).to_be();
        dst_sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(dst_octets) };

        let t0 = Instant::now();
        // SAFETY: `payload` and `dst_sa` are valid initialized buffers for the duration of `sendto`.
        let sent = unsafe {
            libc::sendto(
                fd.0,
                payload.as_ptr().cast::<libc::c_void>(),
                payload.len(),
                0,
                (&raw const dst_sa).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if sent < 0 {
            break;
        }

        let mut pfd = libc::pollfd {
            fd: fd.0,
            events: libc::POLLERR | libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` entry.
        let ready = unsafe { libc::poll(&raw mut pfd, 1, 450) };
        if ready <= 0 {
            silent_streak = silent_streak.saturating_add(1);
            if silent_streak >= 4 && !hops.is_empty() {
                break;
            }
            continue;
        }

        let mut data_buf = [0u8; 256];
        let mut ctrl_buf = [0u8; 512];
        let mut iov = libc::iovec {
            iov_base: data_buf.as_mut_ptr().cast::<libc::c_void>(),
            iov_len: data_buf.len(),
        };
        // SAFETY: Zero-initialized `msghdr` avoids musl/glibc private padding mismatches.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl_buf.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = ctrl_buf.len() as _;

        // SAFETY: All pointers in `msg` point to valid stack buffers for the duration of `recvmsg`.
        let got = unsafe { libc::recvmsg(fd.0, &raw mut msg, libc::MSG_ERRQUEUE) };
        if got < 0 {
            silent_streak = silent_streak.saturating_add(1);
            continue;
        }
        let rtt_ms = t0.elapsed().as_millis().min(5000) as u32;
        let mut hop_ip: Option<Ipv4Addr> = None;

        // SAFETY: Iterates kernel-populated control messages strictly via POSIX CMSG macros.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::IPPROTO_IP && (*cmsg).cmsg_type == libc::IP_RECVERR {
                    let data_ptr = libc::CMSG_DATA(cmsg);
                    let ee_size = std::mem::size_of::<libc::sock_extended_err>();
                    let sa_size = std::mem::size_of::<libc::sockaddr_in>();
                    let needed = libc::CMSG_LEN((ee_size + sa_size) as u32) as usize;
                    if ((*cmsg).cmsg_len as usize) >= needed {
                        let ee = std::ptr::read_unaligned(data_ptr.cast::<libc::sock_extended_err>());
                        if ee.ee_origin == libc::SO_EE_ORIGIN_ICMP {
                            let offender_ptr = data_ptr.add(ee_size).cast::<libc::sockaddr_in>();
                            let offender = std::ptr::read_unaligned(offender_ptr);
                            if offender.sin_family as i32 == libc::AF_INET {
                                let ip = Ipv4Addr::from(offender.sin_addr.s_addr.to_ne_bytes());
                                if !ip.is_unspecified() {
                                    hop_ip = Some(ip);
                                    break;
                                }
                            }
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
            }
        }

        if let Some(ip) = hop_ip {
            silent_streak = 0;
            let addr = IpAddr::V4(ip);
            if !hops.contains(&addr) {
                hops.push(addr);
            }
            last_rtt = Some(rtt_ms);
            if ip == dst_ip {
                break;
            }
        } else {
            silent_streak = silent_streak.saturating_add(1);
        }
    }

    if hops.is_empty() { None } else { Some((hops, last_rtt)) }
}

async fn run_cmd_traceroute(program: &str, args: &[&str]) -> Option<(Vec<IpAddr>, Option<u32>)> {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let out = tokio::time::timeout(TRACE_DEADLINE, cmd.output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let parsed = parse_traceroute_output(&text);
    if parsed.0.is_empty() { None } else { Some(parsed) }
}

async fn run_traceroute(target: &str) -> Option<(Vec<IpAddr>, Option<u32>)> {
    #[cfg(target_os = "linux")]
    {
        let owned = target.to_owned();
        let native = tokio::time::timeout(
            TRACE_DEADLINE,
            tokio::task::spawn_blocking(move || native_udp_traceroute_linux(&owned)),
        )
        .await
        .ok()
        .and_then(|res| res.ok())
        .flatten();
        if native.is_some() {
            return native;
        }
    }

    #[cfg(windows)]
    {
        return run_cmd_traceroute("tracert", &["-d", "-h", "18", "-w", "600", target]).await;
    }

    #[cfg(not(windows))]
    {
        if let Some(res) = run_cmd_traceroute("traceroute", &["-n", "-q", "1", "-w", "1", "-m", "18", target]).await {
            return Some(res);
        }
        if let Some(res) = run_cmd_traceroute("tracepath", &["-n", "-m", "18", target]).await {
            return Some(res);
        }
        run_cmd_traceroute("mtr", &["-n", "-c", "1", "-r", target]).await
    }
}

pub fn parse_traceroute_output(text: &str) -> (Vec<IpAddr>, Option<u32>) {
    let mut hops = Vec::new();
    let mut last_rtt = None;
    for line in text.lines().skip(1) {
        for tok in line.split_ascii_whitespace() {
            let cleaned = tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ':'));
            if let Ok(ip) = cleaned.parse::<IpAddr>() {
                if !hops.contains(&ip) {
                    hops.push(ip);
                }
            }
            if let Some(ms_part) = cleaned.strip_suffix("ms") {
                if let Ok(ms) = ms_part.trim_start_matches('<').parse::<f64>() {
                    if (0.0..5000.0).contains(&ms) {
                        last_rtt = Some(ms.round() as u32);
                    }
                }
            }
        }
        let tokens: Vec<&str> = line.split_ascii_whitespace().collect();
        for win in tokens.windows(2) {
            if win[1].eq_ignore_ascii_case("ms") {
                let num_str = win[0].trim_start_matches('<');
                if let Ok(ms) = num_str.parse::<f64>() {
                    if (0.0..5000.0).contains(&ms) {
                        last_rtt = Some(ms.round() as u32);
                    }
                }
            }
        }
    }
    (hops, last_rtt)
}

// ---- 3. Non-Intrusive Streaming & AI Unlock Prober (12 Services) ----

const AI_BLOCKED_REGIONS: &[&str] = &["CN", "HK", "MO", "RU", "BY", "IR", "KP", "CU", "SY"];
const TIKTOK_BLOCKED_REGIONS: &[&str] = &["CN", "HK", "MO", "IN", "RU", "IR", "KP", "SY"];
const DISNEY_BLOCKED_REGIONS: &[&str] = &["CN", "RU", "BY", "IR", "KP", "SY", "CU"];

async fn probe_unlocks(tls_cfg: &Arc<rustls::ClientConfig>) -> Vec<UnlockInfo> {
    let (nf, disney, yt, tiktok, spotify, prime, gpt, claude, gemini, grok, bili, bahamut) = tokio::join!(
        check_netflix(tls_cfg),
        check_disney(tls_cfg),
        check_youtube(tls_cfg),
        check_tiktok(tls_cfg),
        check_spotify(tls_cfg),
        check_prime_video(tls_cfg),
        check_cf_trace_unlock(tls_cfg, "ChatGPT", "chatgpt.com"),
        check_cf_trace_unlock(tls_cfg, "Claude", "claude.ai"),
        check_gemini(tls_cfg),
        check_cf_trace_unlock(tls_cfg, "Grok", "grok.com"),
        check_bilibili_hktw(tls_cfg),
        check_bahamut(tls_cfg),
    );

    // Best-effort observed region from Cloudflare trace or YouTube GL to enrich
    // services whose 200 OK page does not redirect to a country-prefixed URL.
    let fallback_region = [&gpt, &claude, &grok, &yt, &tiktok]
        .into_iter()
        .flatten()
        .find_map(|u| (!u.region.is_empty()).then(|| u.region.clone()))
        .unwrap_or_default();

    let mut out = Vec::with_capacity(12);
    for item in [nf, disney, yt, tiktok, spotify, prime, gpt, claude, gemini, grok, bili, bahamut]
        .into_iter()
        .flatten()
    {
        let mut enriched = item;
        if enriched.region.is_empty()
            && enriched.status != "no"
            && !fallback_region.is_empty()
            && !matches!(enriched.service.as_str(), "Bilibili 港澳台" | "Bahamut")
        {
            enriched.region = fallback_region.clone();
        }
        // Apply regional AI/Disney/TikTok blocks when edge HTTP returned 200 without redirect.
        if enriched.service == "Gemini"
            && enriched.status == "ok"
            && AI_BLOCKED_REGIONS.contains(&enriched.region.as_str())
        {
            enriched.status = "no".into();
        }
        if enriched.service == "Disney+"
            && enriched.status == "ok"
            && DISNEY_BLOCKED_REGIONS.contains(&enriched.region.as_str())
        {
            enriched.status = "no".into();
        }
        if enriched.service == "TikTok"
            && enriched.status == "ok"
            && TIKTOK_BLOCKED_REGIONS.contains(&enriched.region.as_str())
        {
            enriched.status = "no".into();
        }
        out.push(enriched);
    }
    out
}

async fn https_fetch_limited(
    tls_cfg: &Arc<rustls::ClientConfig>,
    host: &str,
    path: &str,
    max_bytes: usize,
) -> Option<(u16, String, String)> {
    let fut = async {
        let stream = TcpStream::connect((host, 443)).await.ok()?;
        let server_name = ServerName::try_from(host.to_owned()).ok()?;
        let connector = TlsConnector::from(Arc::clone(tls_cfg));
        let mut tls = connector.connect(server_name, stream).await.ok()?;
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36\r\nAccept: text/html,application/json,*/*\r\nAccept-Language: en-US,en;q=0.9\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(req.as_bytes()).await.ok()?;
        tls.flush().await.ok()?;

        let mut buf = Vec::with_capacity(max_bytes.min(16384));
        let mut chunk = [0u8; 4096];
        while buf.len() < max_bytes {
            let Ok(n) = tls.read(&mut chunk).await else { break };
            if n == 0 {
                break;
            }
            let take = n.min(max_bytes - buf.len());
            buf.extend_from_slice(&chunk[..take]);
        }
        let raw = String::from_utf8_lossy(&buf).into_owned();
        let (hdr, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let code = hdr
            .lines()
            .next()?
            .split_ascii_whitespace()
            .nth(1)?
            .parse::<u16>()
            .ok()?;
        Some((code, hdr.to_owned(), body.to_owned()))
    };
    tokio::time::timeout(UNLOCK_DEADLINE, fut).await.ok().flatten()
}

fn extract_header_region(headers: &str) -> String {
    for line in headers.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(loc) = lower.strip_prefix("location:") {
            // Handles redirects like `/sg-en/title/...`, `/hk/title/...`, `/en-jp`, `/zh-hk`
            for seg in loc.trim().split('/') {
                let seg = seg.split('?').next().unwrap_or(seg);
                if seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic()) {
                    let up = seg.to_ascii_uppercase();
                    if !matches!(up.as_str(), "EN" | "ZH" | "JA" | "KO") {
                        return up;
                    }
                }
                if seg.len() == 5 && seg.as_bytes()[2] == b'-' {
                    let first = &seg[..2];
                    let second = &seg[3..5];
                    if first.bytes().all(|b| b.is_ascii_alphabetic()) && second.bytes().all(|b| b.is_ascii_alphabetic()) {
                        let f_up = first.to_ascii_uppercase();
                        let s_up = second.to_ascii_uppercase();
                        if matches!(f_up.as_str(), "EN" | "ZH" | "JA" | "KO" | "FR" | "DE" | "ES") {
                            return s_up;
                        }
                        return f_up;
                    }
                }
            }
        }
    }
    String::new()
}

fn extract_json_region(body: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    if let Some(idx) = body.find(&needle) {
        let rest = &body[idx + needle.len()..];
        if rest.len() >= 3 && rest.as_bytes()[2] == b'"' && rest.as_bytes()[..2].iter().all(u8::is_ascii_alphabetic) {
            return rest[..2].to_ascii_uppercase();
        }
    }
    String::new()
}

async fn check_netflix(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    // `81280792` = non-original licensed title, `80018499` = Netflix Original test title.
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "www.netflix.com", "/title/81280792", 16384).await?;
    let mut region = extract_header_region(&hdr);
    if region.is_empty() {
        region = extract_json_region(&body, "currentCountry");
    }
    if matches!(code, 200 | 301 | 302) && !hdr.to_ascii_lowercase().contains("notavailable") {
        return Some(UnlockInfo {
            region,
            service: "Netflix".into(),
            status: "ok".into(),
        });
    }
    let (orig_code, orig_hdr, _) = https_fetch_limited(tls_cfg, "www.netflix.com", "/title/80018499", 8192).await?;
    if matches!(orig_code, 200 | 301 | 302) {
        Some(UnlockInfo {
            region: extract_header_region(&orig_hdr),
            service: "Netflix".into(),
            status: "org".into(),
        })
    } else {
        Some(UnlockInfo {
            region: String::new(),
            service: "Netflix".into(),
            status: "no".into(),
        })
    }
}

async fn check_disney(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "www.disneyplus.com", "/", 24576).await?;
    if code >= 500 {
        return None;
    }
    let lower_hdr = hdr.to_ascii_lowercase();
    let lower_body = body.to_ascii_lowercase();
    let blocked = code == 403
        || code == 451
        || lower_hdr.contains("unavailable")
        || lower_body.contains("sorry, disney+ is not available in your region");
    let mut region = extract_header_region(&hdr);
    if region.is_empty() {
        region = extract_json_region(&body, "countryCode");
    }
    Some(UnlockInfo {
        region,
        service: "Disney+".into(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_cf_trace_unlock(
    tls_cfg: &Arc<rustls::ClientConfig>,
    service: &str,
    host: &str,
) -> Option<UnlockInfo> {
    let (code, _, body) = https_fetch_limited(tls_cfg, host, "/cdn-cgi/trace", 4096).await?;
    if code >= 500 {
        return None;
    }
    let mut loc = String::new();
    for line in body.lines() {
        if let Some(v) = line.strip_prefix("loc=") {
            loc = v.trim().to_ascii_uppercase();
            break;
        }
    }
    if loc.is_empty() {
        return None;
    }
    let blocked = AI_BLOCKED_REGIONS.contains(&loc.as_str()) || code == 403;
    Some(UnlockInfo {
        region: loc,
        service: service.to_owned(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_youtube(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, _, body) = https_fetch_limited(tls_cfg, "www.youtube.com", "/premium", 163_840).await?;
    if code >= 500 {
        return None;
    }
    let restricted = body.contains("YouTube Premium is not available in your country");
    let mut region = extract_json_region(&body, "INNERTUBE_CONTEXT_GL");
    if region.is_empty() {
        region = extract_json_region(&body, "GL");
    }
    if region.is_empty() {
        region = extract_json_region(&body, "countryCode");
    }
    Some(UnlockInfo {
        region,
        service: "YouTube".into(),
        status: if restricted { "no".into() } else { "ok".into() },
    })
}

async fn check_tiktok(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, _, body) = https_fetch_limited(tls_cfg, "www.tiktok.com", "/", 163_840).await?;
    if code >= 500 {
        return None;
    }
    let region = extract_json_region(&body, "region");
    let blocked = code == 403 || code == 451 || TIKTOK_BLOCKED_REGIONS.contains(&region.as_str());
    Some(UnlockInfo {
        region,
        service: "TikTok".into(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_spotify(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "open.spotify.com", "/", 16384).await?;
    if code >= 500 {
        return None;
    }
    let blocked = code == 403
        || code == 451
        || body.to_ascii_lowercase().contains("spotify is currently not available in your country");
    let region = extract_header_region(&hdr);
    Some(UnlockInfo {
        region,
        service: "Spotify".into(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_prime_video(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "www.primevideo.com", "/", 65536).await?;
    if code >= 500 {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let blocked = code == 403
        || code == 451
        || lower.contains("not available in your location")
        || lower.contains("service area restriction");
    let mut region = extract_json_region(&body, "currentTerritory");
    if region.is_empty() {
        region = extract_header_region(&hdr);
    }
    Some(UnlockInfo {
        region,
        service: "Prime Video".into(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_gemini(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "gemini.google.com", "/app", 32768).await?;
    if code >= 500 {
        return None;
    }
    let lower_hdr = hdr.to_ascii_lowercase();
    let lower_body = body.to_ascii_lowercase();
    let blocked = code == 403
        || lower_hdr.contains("not-available")
        || lower_hdr.contains("unavailable")
        || lower_body.contains("isn't currently supported in your country")
        || lower_body.contains("gemini isn’t currently supported");
    Some(UnlockInfo {
        region: String::new(),
        service: "Gemini".into(),
        status: if blocked { "no".into() } else { "ok".into() },
    })
}

async fn check_bilibili_hktw(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, _, body) = https_fetch_limited(
        tls_cfg,
        "api.bilibili.com",
        "/pgc/player/web/playurl?avid=18281381&cid=29892777&qn=0&type=&otype=json&ep_id=183799&fourk=1&fnver=0&fnval=16&module=bangumi",
        4096,
    )
    .await?;
    if code >= 500 {
        return None;
    }
    let ok = body.contains("\"code\":0");
    Some(UnlockInfo {
        region: if ok { "HKTW".into() } else { String::new() },
        service: "Bilibili 港澳台".into(),
        status: if ok { "ok".into() } else { "no".into() },
    })
}

async fn check_bahamut(tls_cfg: &Arc<rustls::ClientConfig>) -> Option<UnlockInfo> {
    let (code, _, body) = https_fetch_limited(
        tls_cfg,
        "ani.gamer.com.tw",
        "/ajax/token.php?adID=89422&sn=14667",
        4096,
    )
    .await?;
    if code >= 500 {
        return None;
    }
    let ok = code == 200 && body.contains("\"animeSn\"");
    Some(UnlockInfo {
        region: if ok { "TW".into() } else { String::new() },
        service: "Bahamut".into(),
        status: if ok { "ok".into() } else { "no".into() },
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn route_hop_classifier_distinguishes_premium_and_standard_carrier_tiers() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(
            classify_route_hops("CT", &[ip("10.0.0.1"), ip("59.43.187.21"), ip("113.108.81.189")]),
            ("CN2 GIA", "59.43.* 全程精品网")
        );
        assert_eq!(
            classify_route_hops("CT", &[ip("202.97.34.1"), ip("59.43.130.2")]),
            ("CN2 GT", "AS4809/AS4134 混合半程")
        );
        assert_eq!(
            classify_route_hops("CT", &[ip("202.97.51.9"), ip("113.108.81.189")]),
            ("163 骨干", "AS4134 202.97.* 普通直连")
        );
        assert_eq!(
            classify_route_hops("CU", &[ip("218.105.2.1"), ip("210.21.196.6")]),
            ("CU 9929", "AS9929 联通精品网")
        );
        assert_eq!(
            classify_route_hops("CU", &[ip("219.158.10.1"), ip("210.21.196.6")]),
            ("CU 4837", "AS4837 联通普通骨干")
        );
        assert_eq!(
            classify_route_hops("CM", &[ip("223.118.10.5"), ip("120.196.165.24")]),
            ("CMIN2", "AS58807 移动精品网")
        );
        assert_eq!(
            classify_route_hops("CM", &[ip("221.183.55.1"), ip("120.196.165.24")]),
            ("CMI", "AS58453 移动国际直连")
        );
    }

    #[test]
    fn traceroute_parser_extracts_hop_ips_and_last_rtt() {
        let sample = "\
traceroute to 113.108.81.189 (113.108.81.189), 18 hops max, 60 byte packets
 1  103.214.20.1  0.612 ms
 2  59.43.246.197  1.402 ms
 3  *
 4  59.43.138.58  33.78 ms
 5  113.108.81.189  34.21 ms
";
        let (hops, rtt) = parse_traceroute_output(sample);
        assert_eq!(hops.len(), 4);
        assert_eq!(rtt, Some(34));
        assert_eq!(classify_route_hops("CT", &hops).0, "CN2 GIA");

        let tracepath = "\
 1?: [LOCALHOST]                        0.031ms pmtu 1500
 1:  10.0.0.1                                              0.420ms
 2:  59.43.187.21                                         128.6ms
";
        let (tp_hops, tp_rtt) = parse_traceroute_output(tracepath);
        assert_eq!(tp_hops.len(), 2);
        assert_eq!(tp_rtt, Some(129));
        assert_eq!(classify_route_hops("CT", &tp_hops).0, "CN2 GIA");
    }

    #[test]
    fn unlock_helpers_extract_region_from_headers_and_json() {
        assert_eq!(extract_header_region("HTTP/1.1 302\r\nLocation: https://www.netflix.com/sg-en/title/1\r\n"), "SG");
        assert_eq!(extract_header_region("HTTP/1.1 302\r\nLocation: https://www.disneyplus.com/en-jp\r\n"), "JP");
        assert_eq!(extract_json_region(r#"{"INNERTUBE_CONTEXT_GL":"US","region":"JP"}"#, "INNERTUBE_CONTEXT_GL"), "US");
        assert_eq!(extract_json_region(r#"{"region":"TW"}"#, "region"), "TW");
    }

    #[test]
    fn safe_identifier_rejects_leading_dash_flags() {
        assert!(is_safe_identifier("nginx"));
        assert!(is_safe_identifier("docker-proxy"));
        assert!(!is_safe_identifier(""));
        assert!(!is_safe_identifier("-f"));
        assert!(!is_safe_identifier("--exact"));
    }
}
