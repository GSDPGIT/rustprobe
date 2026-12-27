//! v4.0 Background Inspector:
//! 1. Watched service / process / local-port health checks (`services`, every 10s)
//! 2. Carrier return-route ASN/hop fingerprinting (`routes`, opt-in every 12h)
//! 3. Non-intrusive Streaming & AI region unlock checks (`unlocks`, opt-in every 12h)

use crate::{
    homelab::{respawn_homelab, take_snapshot, SharedHomelab},
    collect::{shared, Metrics, RouteInfo, Samples, ServiceStatus, UnlockInfo},
    session::periodic,
    transport::*,
};
use std::{
    process::{Output, Stdio},
    sync::Mutex,
};
use tokio::process::Command;

fn diagnostic(program: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd.args(args).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    cmd
}

pub(crate) async fn output(program: &str, args: &[&str], limit: Duration) -> Option<Output> {
    let mut cmd = diagnostic(program, args);
    tokio::time::timeout(limit, cmd.stdout(Stdio::piped()).output()).await.ok()?.ok()
}

#[cfg(target_family = "unix")]
async fn successful(program: &str, args: &[&str]) -> bool {
    let mut cmd = diagnostic(program, args);
    let exit = tokio::time::timeout(Duration::from_secs(2), cmd.stdout(Stdio::null()).status()).await;
    matches!(exit, Ok(Ok(status)) if status.success())
}

const MAX_WATCH_TARGETS: usize = 16;
const SERVICE_CHECK_INTERVAL: Duration = Duration::from_secs(10);
const DEEP_PROBE_INTERVAL: Duration = Duration::from_secs(12 * 3600);
const TRACE_DEADLINE: Duration = Duration::from_secs(10);
const UNLOCK_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
struct NodeConfig {
    watch_targets: Vec<String>,
    enable_route_check: bool,
    enable_unlock_check: bool,
    enable_ssh_audit: bool,
    enable_homelab: bool,
}

// Each feed publishes an immutable batch. A tick copies only the Arc,
// even for the first sticky report after a configuration change.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    services: Samples<ServiceStatus>,
    routes: Samples<RouteInfo>,
    unlocks: Samples<UnlockInfo>,
}

#[derive(Debug, Default)]
pub(crate) struct Survey {
    config: Option<NodeConfig>,
    snapshot: Arc<Mutex<Snapshot>>,
    checks: tokio::task::JoinSet<()>,
    devices: tokio::task::JoinSet<()>,
}

impl Survey {
    // A repeated valid revision still needs its acknowledgement. Only
    // changed settings replace workers; explicit reprobes keep device state.
    pub(crate) fn configure(&mut self, raw: serde_json::Value, tls: &ClientTls, state: &SharedHomelab) -> Option<String> {
        let revision = raw.get("revision").and_then(|r| r.as_str()).map(str::to_owned);
        let next: NodeConfig = serde_json::from_value(raw).ok()?;
        if self.config.as_ref() != Some(&next) {
            let switches = |cfg: &NodeConfig| (cfg.enable_ssh_audit, cfg.enable_homelab);
            let (audit, devices) = switches(&next);
            let new_session = self.config.is_none();
            let changed = self.config.as_ref().map(switches) != Some((audit, devices));
            self.config = Some(next);
            self.schedule(tls, false);
            if changed {
                respawn_homelab(&mut self.devices, audit, devices, state, new_session);
            }
        }
        revision
    }

    pub(crate) fn reprobe(&mut self, tls: &ClientTls) {
        if self.config.as_ref().is_some_and(|cfg| cfg.enable_route_check || cfg.enable_unlock_check) {
            self.schedule(tls, true);
        }
    }

    // Return the audit switch used for this frame's event delivery.
    pub(crate) fn project(&self, frame: &mut Metrics, state: &SharedHomelab) -> bool {
        let Some(cfg) = &self.config else { return false };
        if let Ok(current) = self.snapshot.lock() {
            frame.services = current.services.clone();
            frame.routes = current.routes.clone();
            frame.unlocks = current.unlocks.clone();
        }
        if cfg.enable_homelab || cfg.enable_ssh_audit {
            let details = take_snapshot(state);
            if cfg.enable_homelab {
                frame.pve = details.pve;
                frame.ups = details.ups;
                frame.zfs = details.zfs;
            }
            if cfg.enable_ssh_audit {
                frame.ssh_failed = details.ssh_failed;
                frame.ssh_status = details.ssh_status;
            }
        }
        cfg.enable_ssh_audit
    }

    fn schedule(&mut self, tls: &ClientTls, immediate: bool) {
        let Some(cfg) = &self.config else { return };
        self.checks = tokio::task::JoinSet::new();
        let targets = prepare_checks(&mut self.snapshot, cfg);
        let delay = |seconds| if immediate { Duration::ZERO } else { Duration::from_secs(seconds) };
        if !targets.is_empty() {
            let state = self.snapshot.clone();
            self.checks.spawn(periodic(Duration::ZERO, SERVICE_CHECK_INTERVAL, async move || {
                let services = shared(check_all_services(&targets).await);
                if let Ok(mut data) = state.lock() {
                    data.services = services;
                }
            }));
        }
        // Empty deep polls keep the last successful observation.
        if cfg.enable_route_check {
            let state = self.snapshot.clone();
            self.checks.spawn(periodic(delay(12), DEEP_PROBE_INTERVAL, async move || {
                if let Some(routes) = shared(probe_carrier_routes().await) {
                    if let Ok(mut data) = state.lock() {
                        data.routes = Some(routes);
                    }
                }
            }));
        }
        if cfg.enable_unlock_check {
            let state = self.snapshot.clone();
            let client = tls.clone();
            self.checks.spawn(periodic(delay(16), DEEP_PROBE_INTERVAL, async move || {
                if let Some(unlocks) = shared(probe_unlocks(&client).await) {
                    if let Ok(mut data) = state.lock() {
                        data.unlocks = Some(unlocks);
                    }
                }
            }));
        }
    }
}

fn prepare_checks(snapshot: &mut Arc<Mutex<Snapshot>>, cfg: &NodeConfig) -> Vec<ServiceStatus> {
    let targets: Vec<_> = cfg.watch_targets.iter().filter_map(|s| watch_spec(s)).take(MAX_WATCH_TARGETS).collect();
    // Dropping a JoinSet requests cancellation, but a previous poll may
    // still publish. Only new jobs can write to the replacement snapshot.
    let mut data = snapshot.lock().map(|s| s.clone()).unwrap_or_default();
    data.services = if cfg.watch_targets.is_empty() {
        // An explicit removal is distinct from awaiting an observation.
        Some(Arc::from([]))
    } else {
        data.services.filter(|rows| !targets.is_empty() &&
            rows.iter().map(|s| &s.target).eq(targets.iter().map(|s| &s.target)))
    };
    if !cfg.enable_route_check { data.routes = None; }
    if !cfg.enable_unlock_check { data.unlocks = None; }
    *snapshot = Arc::new(Mutex::new(data));
    targets
}

// ---- 1. Service / Process / Port Health Watcher ----

pub(crate) fn is_safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
}

// Compile the stable part of a service report once per configuration.
fn watch_spec(input: &str) -> Option<ServiceStatus> {
    let target = input.trim();
    (1..=96).contains(&target.len()).then_some(())?;
    let (prefix, name) = match target.split_once(':') {
        Some((kind, name)) => (kind.trim(), name.trim()),
        None if target.bytes().all(|b| b.is_ascii_digit()) => ("port", target),
        None => ("proc", target),
    };
    let kinds = ["port", "systemd", "win_svc"];
    let kind = kinds.into_iter().find(|k| k.eq_ignore_ascii_case(prefix)).unwrap_or("proc");
    let mut row = ServiceStatus { kind: kind.into(), ..ServiceStatus::default() };
    row.name = name.into();
    row.target = target.into();
    Some(row)
}

async fn check_all_services(targets: &[ServiceStatus]) -> Vec<ServiceStatus> {
    #[cfg(target_os = "linux")]
    let mut ports = std::collections::HashSet::new();
    #[cfg(target_os = "linux")]
    if targets.iter().any(|t| t.kind == "port") {
        visit_listeners(|_, local| {
            if let Some(port) = local.rsplit_once(':').and_then(|(_, hex)| u16::from_str_radix(hex, 16).ok())
            {
                ports.insert(port);
            }
            true
        });
    }
    #[cfg(any(target_os = "linux", windows))]
    let mut names = std::collections::HashSet::new();
    #[cfg(any(target_os = "linux", windows))]
    if targets.iter().any(|t| t.kind == "proc") {
        #[cfg(target_os = "linux")]
        for (_, path) in processes() {
            if let Ok(comm) = std::fs::read_to_string(path.join("comm")) {
                names.insert(comm.trim().to_ascii_lowercase());
            }
        }
        #[cfg(windows)]
        visit_processes(|_, exe| {
            names.insert(exe.to_ascii_lowercase());
        });
    }

    let status = |ok, yes: &str, no: &str| (ok, (if ok { yes } else { no }).to_owned());
    let mut results = Vec::with_capacity(targets.len());
    for item in targets.iter().filter(|t| !t.name.is_empty()) {
        let name = item.name.as_str();
        let (ok, detail) = match item.kind.as_str() {
            "port" => match name.parse::<u16>().ok().filter(|&n| n > 0) {
                Some(port) => {
                    #[cfg(target_os = "linux")]
                    let live = ports.contains(&port);
                    #[cfg(not(target_os = "linux"))]
                    let live = probe_local_port(port).await;
                    let state = if live { "listening" } else { "closed" };
                    (live, format!("{state} :{port}"))
                }
                None => (false, "invalid port".into()),
            },
            kind if !is_safe_identifier(name) => {
                let label = match kind {
                    "systemd" => "unit",
                    "win_svc" => "service",
                    _ => "process",
                };
                (false, format!("invalid {label}"))
            }
            "systemd" => status(check_systemd_unit(name).await, "active", "inactive"),
            "win_svc" => status(check_windows_service(name), "running", "stopped"),
            _other => {
                #[cfg(target_os = "linux")]
                let live = names.contains(&name.to_ascii_lowercase());
                #[cfg(windows)]
                let live = {
                    let key = name.to_ascii_lowercase();
                    names.contains(&key) || names.contains(&format!("{key}.exe"))
                };
                #[cfg(any(target_os = "macos", target_os = "freebsd"))]
                let live = successful("pgrep", &["-x", "--", name]).await;
                status(live, "running", "not found")
            }
        };
        results.push(ServiceStatus { detail, ok, ..item.clone() });
    }
    results
}

#[cfg(target_os = "linux")]
pub(crate) fn visit_listeners(mut visit: impl FnMut(bool, &str) -> bool) {
    'tables: for (v6, file) in [(false, "/proc/net/tcp"), (true, "/proc/net/tcp6")] {
        let Ok(table) = std::fs::read_to_string(file) else { continue };
        let listening = table.lines().skip(1).filter_map(|row| {
            let mut fields = row.split_ascii_whitespace();
            let local = fields.nth(1)?;
            (fields.nth(1)? == "0A").then_some(local)
        });
        for local in listening {
            if !visit(v6, local) {
                break 'tables;
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn processes() -> impl Iterator<Item = (u32, std::path::PathBuf)> {
    std::fs::read_dir("/proc").into_iter().flatten().filter_map(|entry| {
        let item = entry.ok()?;
        let pid = item.file_name().to_str()?.parse().ok()?;
        Some((pid, item.path()))
    })
}

#[cfg(not(target_os = "linux"))]
async fn probe_local_port(port: u16) -> bool {
    let v4 = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let v6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
    let reachable = async |host| {
        let attempt = TcpStream::connect((host, port));
        matches!(tokio::time::timeout(Duration::from_millis(200), attempt).await, Ok(Ok(_)))
    };
    reachable(v4).await || reachable(v6).await
}

async fn check_systemd_unit(unit: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let full = if unit.contains('.') { unit.to_owned() } else { format!("{unit}.service") };
        successful("systemctl", &["is-active", "--quiet", "--", &full]).await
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
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
            SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
        };
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            let running = |manager| {
                let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
                let svc = OpenServiceW(manager, wide.as_ptr(), SERVICE_QUERY_STATUS);
                let is_live = !svc.is_null() && {
                    let mut status: SERVICE_STATUS = std::mem::zeroed();
                    let ok = QueryServiceStatus(svc, &raw mut status);
                    let _ = CloseServiceHandle(svc);
                    ok != 0 && status.dwCurrentState == SERVICE_RUNNING
                };
                let _ = CloseServiceHandle(manager);
                is_live
            };
            !scm.is_null() && running(scm)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        false
    }
}

#[cfg(windows)]
pub(crate) fn visit_processes(mut accept: impl FnMut(u32, String)) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap != INVALID_HANDLE_VALUE && !snap.is_null() {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ready = Process32FirstW(snap, &raw mut entry);
            while ready != 0 {
                let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                accept(entry.th32ProcessID, String::from_utf16_lossy(&entry.szExeFile[..end]));
                ready = Process32NextW(snap, &raw mut entry);
            }
            let _ = CloseHandle(snap);
        }
    }
}

// ---- 2. Carrier Return-Route Fingerprinting ----

const CARRIER_TARGETS: &[(&str, &str)] =
    &[("CT", "113.108.81.189"), ("CU", "210.21.196.6"), ("CM", "120.196.165.24")];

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
        match v4.octets() {
            [59, 43, ..] => has_59_43 = true,
            [202, 97, ..] => has_202_97 = true,
            [218, 105, ..] | [210, 51, ..] => has_9929 = true,
            [219, 158, ..] => has_4837 = true,
            [223, 118, ..] | [223, 120, 2 | 16 | 17 | 19, _] => has_cmin2 = true,
            [223, 120, ..] | [221, 183, ..] | [221, 176, ..] => has_cmi = true,
            [203, 22, ..] => has_ctg = true,
            _ => (),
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
    (!hops.is_empty()).then_some(())?;
    let (line, detail) = classify_route_hops(carrier, &hops);
    Some(RouteInfo { carrier: carrier.to_owned(), detail: detail.to_owned(), line: line.to_owned(), rtt_ms })
}

/// Zero-dependency Linux native UDP traceroute using unprivileged `IP_RECVERR` +
/// incrementing `IP_TTL`. Works inside `NoNewPrivileges=yes` / non-root systemd
/// sandboxes without `CAP_NET_RAW` or any external `traceroute`/`mtr` binary.
#[cfg(target_os = "linux")]
enum UdpHopReply {
    Stop,
    Silent,
    Replied(std::net::Ipv4Addr, u32),
}

#[cfg(target_os = "linux")]
fn probe_linux_udp_hop(raw_fd: libc::c_int, dst_octets: [u8; 4], ttl: u8) -> UdpHopReply {
    use std::net::Ipv4Addr;

    let ttl_val: libc::c_int = i32::from(ttl);
    // SAFETY: `raw_fd` is valid and `ttl_val` is a valid `c_int`.
    let rc = unsafe {
        libc::setsockopt(
            raw_fd,
            libc::IPPROTO_IP,
            libc::IP_TTL,
            (&raw const ttl_val).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return UdpHopReply::Stop;
    }

    // SAFETY: Zero-initialized `sockaddr_in` populated with valid IPv4 address and port.
    let mut dst_sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    dst_sa.sin_family = libc::AF_INET as libc::sa_family_t;
    dst_sa.sin_port = (33434u16 + u16::from(ttl)).to_be();
    dst_sa.sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(dst_octets) };

    let payload = b"RPrb";
    let sent_at = std::time::Instant::now();
    // SAFETY: `payload` and `dst_sa` are valid initialized buffers for the duration of `sendto`.
    let sent = unsafe {
        libc::sendto(
            raw_fd,
            payload.as_ptr().cast::<libc::c_void>(),
            payload.len(),
            0,
            (&raw const dst_sa).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return UdpHopReply::Stop;
    }

    let mut pfd = libc::pollfd { fd: raw_fd, events: libc::POLLERR | libc::POLLIN, revents: 0 };
    // SAFETY: `pfd` points to a single valid `pollfd` entry.
    let ready = unsafe { libc::poll(&raw mut pfd, 1, 450) };
    if ready <= 0 {
        return UdpHopReply::Silent;
    }

    let mut data_buf = [0u8; 256];
    let mut ctrl_buf = [0u8; 512];
    let mut iov =
        libc::iovec { iov_base: data_buf.as_mut_ptr().cast::<libc::c_void>(), iov_len: data_buf.len() };
    // SAFETY: Zero-initialized `msghdr` avoids musl/glibc private padding mismatches.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = ctrl_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = ctrl_buf.len() as _;

    // SAFETY: All pointers in `msg` point to valid stack buffers for the duration of `recvmsg`.
    let got = unsafe { libc::recvmsg(raw_fd, &raw mut msg, libc::MSG_ERRQUEUE) };
    if got < 0 {
        return UdpHopReply::Silent;
    }
    let rtt_ms = sent_at.elapsed().as_millis().min(5000) as u32;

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
                                return UdpHopReply::Replied(ip, rtt_ms);
                            }
                        }
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
        }
    }
    UdpHopReply::Silent
}

#[cfg(target_os = "linux")]
fn native_udp_traceroute_linux(target: &str) -> Option<(Vec<IpAddr>, Option<u32>)> {
    use std::net::Ipv4Addr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let dst_ip: Ipv4Addr = target.parse().ok()?;
    let dst_octets = dst_ip.octets();

    // SAFETY: Standard POSIX socket creation with valid AF_INET/SOCK_DGRAM arguments.
    let raw_fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    (raw_fd >= 0).then_some(())?;
    // SAFETY: `raw_fd` is a newly created valid owned file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let one: libc::c_int = 1;
    // SAFETY: `fd` is valid and `one` points to a properly aligned `c_int`.
    let recverr_rc = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_RECVERR,
            (&raw const one).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    (recverr_rc == 0).then_some(())?;

    let mut hops: Vec<IpAddr> = Vec::new();
    let mut last_rtt: Option<u32> = None;
    let mut silent_streak = 0u8;

    'ttl: for ttl in 1..=18u8 {
        match probe_linux_udp_hop(fd.as_raw_fd(), dst_octets, ttl) {
            UdpHopReply::Stop => break 'ttl,
            UdpHopReply::Silent => {
                silent_streak = silent_streak.saturating_add(1);
                if silent_streak >= 4 && !hops.is_empty() {
                    break 'ttl;
                }
            }
            UdpHopReply::Replied(ip, rtt_ms) => {
                silent_streak = 0;
                let addr = IpAddr::V4(ip);
                if !hops.contains(&addr) {
                    hops.push(addr);
                }
                last_rtt = Some(rtt_ms);
                if ip == dst_ip {
                    break 'ttl;
                }
            }
        }
    }

    (!hops.is_empty()).then_some((hops, last_rtt))
}

async fn run_cmd_traceroute(program: &str, args: &[&str]) -> Option<(Vec<IpAddr>, Option<u32>)> {
    let out = output(program, args, TRACE_DEADLINE).await?;
    let text = String::from_utf8_lossy(&out.stdout);
    let parsed = parse_traceroute_output(&text);
    (!parsed.0.is_empty()).then_some(parsed)
}

async fn run_traceroute(target: &str) -> Option<(Vec<IpAddr>, Option<u32>)> {
    #[cfg(target_os = "linux")]
    {
        let owned = target.to_owned();
        let worker = tokio::task::spawn_blocking(move || native_udp_traceroute_linux(&owned));
        let native = tokio::time::timeout(TRACE_DEADLINE, worker).await.ok().and_then(|res| res.ok()).flatten();
        if native.is_some() {
            return native;
        }
    }

    #[cfg(windows)]
    let readers: &[(&str, &[&str])] = &[("tracert", &["-d", "-h", "18", "-w", "600", target])];
    #[cfg(not(windows))]
    let readers: &[(&str, &[&str])] = &[
        ("traceroute", &["-n", "-q", "1", "-w", "1", "-m", "18", target]),
        ("tracepath", &["-n", "-m", "18", target]),
        ("mtr", &["-n", "-c", "1", "-r", target]),
    ];
    for &(program, args) in readers {
        if let Some(route) = run_cmd_traceroute(program, args).await {
            return Some(route);
        }
    }
    None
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

async fn probe_unlocks(tls_cfg: &ClientTls) -> Vec<UnlockInfo> {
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
    let region_sources = [&gpt, &claude, &grok, &yt, &tiktok];
    let fallback = region_sources.into_iter().find_map(|entry| {
        entry.as_ref().map(|u| &u.region).filter(|s| !s.is_empty()).cloned()
    });
    let rows = [nf, disney, yt, tiktok, spotify, prime, gpt, claude, gemini, grok, bili, bahamut];
    let mut results = Vec::with_capacity(rows.len());
    for mut item in rows.into_iter().flatten() {
        if item.region.is_empty()
            && item.status != "no"
            && !matches!(item.service.as_str(), "Bilibili 港澳台" | "Bahamut")
        {
            if let Some(region) = &fallback {
                item.region.clone_from(region);
            }
        }
        let excluded = match item.service.as_str() {
            "Gemini" => AI_BLOCKED_REGIONS,
            "Disney+" => DISNEY_BLOCKED_REGIONS,
            "TikTok" => TIKTOK_BLOCKED_REGIONS,
            _ => &[],
        };
        if item.status == "ok" && excluded.contains(&item.region.as_str()) {
            item.status = "no".into();
        }
        results.push(item);
    }
    results
}

async fn https_fetch_limited(
    tls_cfg: &ClientTls,
    host: &str,
    uri: &str,
    max_bytes: usize,
) -> Option<(u16, String, String)> {
    let fut = async {
        let stream = TcpStream::connect((host, 443)).await.ok()?;
        let server_name = ServerName::try_from(host.to_owned()).ok()?;
        let tls_client = TlsConnector::from(Arc::clone(tls_cfg));
        let mut tls = tls_client.connect(server_name, stream).await.ok()?;
        let req = format!(
            "GET {uri} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36\r\nAccept: text/html,application/json,*/*\r\nAccept-Language: en-US,en;q=0.9\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(req.as_bytes()).await.ok()?;
        tls.flush().await.ok()?;

        let mut buf = Vec::with_capacity(max_bytes.min(16384));
        // Like the previous incremental reader, keep a useful partial response.
        let _ = tls.take(max_bytes as u64).read_to_end(&mut buf).await;
        let raw = String::from_utf8_lossy(&buf);
        let (hdr, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_ref(), ""));
        let code = hdr.lines().next()?.split_ascii_whitespace().nth(1)?.parse::<u16>().ok()?;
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
                    if first.bytes().all(|b| b.is_ascii_alphabetic())
                        && second.bytes().all(|b| b.is_ascii_alphabetic())
                    {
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
        if rest.len() >= 3
            && rest.as_bytes()[2] == b'"'
            && rest.as_bytes()[..2].iter().all(u8::is_ascii_alphabetic)
        {
            return rest[..2].to_ascii_uppercase();
        }
    }
    String::new()
}

fn availability(service: &str, region: String, blocked: bool) -> UnlockInfo {
    let status = if blocked { "no" } else { "ok" };
    UnlockInfo { service: service.to_owned(), region, status: status.to_owned() }
}

fn header_or_json(header: &str, body: &str, field: &str) -> String {
    let region = extract_header_region(header);
    match region.is_empty() {
        true => extract_json_region(body, field),
        false => region,
    }
}

async fn check_netflix(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    // `81280792` = non-original licensed title, `80018499` = Netflix Original test title.
    let (code, hdr, body) = https_fetch_limited(tls_cfg, "www.netflix.com", "/title/81280792", 16384).await?;
    let region = header_or_json(&hdr, &body, "currentCountry");
    if matches!(code, 200 | 301 | 302) && !hdr.to_ascii_lowercase().contains("notavailable") {
        return Some(UnlockInfo { region, service: "Netflix".into(), status: "ok".into() });
    }
    let (orig_code, orig_hdr, _) =
        https_fetch_limited(tls_cfg, "www.netflix.com", "/title/80018499", 8192).await?;
    Some(match orig_code {
        200 | 301 | 302 => UnlockInfo {
            region: extract_header_region(&orig_hdr),
            service: "Netflix".into(),
            status: "org".into(),
        },
        _ => availability("Netflix", String::new(), true),
    })
}

// Transient server failures must not be reported as a service decision.
// The two-title check has its own fallback and keeps the raw response.
async fn service_response(
    tls: &ClientTls,
    host: &str,
    uri: &str,
    limit: usize,
) -> Option<(u16, String, String)> {
    https_fetch_limited(tls, host, uri, limit).await.filter(|(status, ..)| *status < 500)
}

async fn check_disney(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, hdr, body) = service_response(tls_cfg, "www.disneyplus.com", "/", 24576).await?;
    let lower_hdr = hdr.to_ascii_lowercase();
    let lower_body = body.to_ascii_lowercase();
    let blocked = code == 403
        || code == 451
        || lower_hdr.contains("unavailable")
        || lower_body.contains("sorry, disney+ is not available in your region");
    let region = header_or_json(&hdr, &body, "countryCode");
    Some(availability("Disney+", region, blocked))
}

async fn check_cf_trace_unlock(tls_cfg: &ClientTls, service: &str, host: &str) -> Option<UnlockInfo> {
    let (code, _, body) = service_response(tls_cfg, host, "/cdn-cgi/trace", 4096).await?;
    let loc = body.lines().find_map(|row| row.strip_prefix("loc="))?.trim().to_ascii_uppercase();
    (!loc.is_empty()).then_some(())?;
    let blocked = AI_BLOCKED_REGIONS.contains(&loc.as_str()) || code == 403;
    Some(availability(service, loc, blocked))
}

async fn check_youtube(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (_, _, body) = service_response(tls_cfg, "www.youtube.com", "/premium", 163_840).await?;
    let restricted = body.contains("YouTube Premium is not available in your country");
    let keys = ["INNERTUBE_CONTEXT_GL", "GL", "countryCode"];
    let found = keys.into_iter().map(|key| extract_json_region(&body, key)).find(|r| !r.is_empty());
    Some(availability("YouTube", found.unwrap_or_default(), restricted))
}

async fn check_tiktok(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, _, body) = service_response(tls_cfg, "www.tiktok.com", "/", 163_840).await?;
    let region = extract_json_region(&body, "region");
    let blocked = code == 403 || code == 451 || TIKTOK_BLOCKED_REGIONS.contains(&region.as_str());
    Some(availability("TikTok", region, blocked))
}

async fn check_spotify(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, hdr, body) = service_response(tls_cfg, "open.spotify.com", "/", 16384).await?;
    let blocked = code == 403
        || code == 451
        || body.to_ascii_lowercase().contains("spotify is currently not available in your country");
    let region = extract_header_region(&hdr);
    Some(availability("Spotify", region, blocked))
}

async fn check_prime_video(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, hdr, body) = service_response(tls_cfg, "www.primevideo.com", "/", 65536).await?;
    let lower = body.to_ascii_lowercase();
    let blocked = code == 403
        || code == 451
        || lower.contains("not available in your location")
        || lower.contains("service area restriction");
    let mut region = extract_json_region(&body, "currentTerritory");
    if region.is_empty() {
        region = extract_header_region(&hdr);
    }
    Some(availability("Prime Video", region, blocked))
}

async fn check_gemini(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, hdr, body) = service_response(tls_cfg, "gemini.google.com", "/app", 32768).await?;
    let lower_hdr = hdr.to_ascii_lowercase();
    let lower_body = body.to_ascii_lowercase();
    let blocked = code == 403
        || lower_hdr.contains("not-available")
        || lower_hdr.contains("unavailable")
        || lower_body.contains("isn't currently supported in your country")
        || lower_body.contains("gemini isn’t currently supported");
    Some(availability("Gemini", String::new(), blocked))
}

async fn check_bilibili_hktw(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let uri = "/pgc/player/web/playurl?avid=18281381&cid=29892777&qn=0&type=&otype=json&ep_id=183799&fourk=1&fnver=0&fnval=16&module=bangumi";
    let (_, _, body) = service_response(tls_cfg, "api.bilibili.com", uri, 4096).await?;
    let ok = body.contains("\"code\":0");
    Some(availability("Bilibili 港澳台", if ok { "HKTW".into() } else { String::new() }, !ok))
}

async fn check_bahamut(tls_cfg: &ClientTls) -> Option<UnlockInfo> {
    let (code, _, body) =
        service_response(tls_cfg, "ani.gamer.com.tw", "/ajax/token.php?adID=89422&sn=14667", 4096).await?;
    let ok = code == 200 && body.contains("\"animeSn\"");
    Some(availability("Bahamut", if ok { "TW".into() } else { String::new() }, !ok))
}

scenarios! {
    #[allow(clippy::unwrap_used)]
    @check {
        empty_watch_list_reaches_the_wire_even_if_a_previous_poll_finishes_late {
            let mut survey = Survey { config: Some(NodeConfig::default()), ..Default::default() };
            let old = survey.snapshot.clone();
            let previous = shared(vec![watch_spec("proc:old").unwrap()]);
            old.lock().unwrap().services = previous.clone();
            assert!(prepare_checks(&mut survey.snapshot, survey.config.as_ref().unwrap()).is_empty());
            old.lock().unwrap().services = previous;
            let mut frame = Metrics::default();
            survey.project(&mut frame, &crate::homelab::new_shared_homelab(None));
            let mut encoder = crate::sticky::StickyEncoder::default();
            let mut scratch = Vec::new();
            encoder.encode_report(&frame, &mut scratch, false)?;
            let sent: serde_json::Value = serde_json::from_slice(&scratch)?;
            assert_eq!(sent["params"]["services"], serde_json::json!([]));
        }

        replacing_a_watch_target_waits_for_its_own_sample_and_reprobes_keep_current_data {
            let mut state = Arc::new(Mutex::new(Snapshot::default()));
            let original = shared(vec![watch_spec("proc:old").unwrap()]);
            state.lock().unwrap().services = original.clone();
            let mut cfg = NodeConfig { watch_targets: vec!["proc:old".into()], ..Default::default() };
            prepare_checks(&mut state, &cfg);
            assert_eq!(state.lock().unwrap().services, original);
            cfg.watch_targets = vec!["proc:new".into()];
            let tasks = prepare_checks(&mut state, &cfg);
            assert_eq!(tasks[0].target, "proc:new");
            assert!(state.lock().unwrap().services.is_none());
        }

        route_hop_classifier_distinguishes_premium_and_standard_carrier_tiers {
            for (carrier, path, tier, label) in [
                ("CT", "10.0.0.1 59.43.187.21 113.108.81.189", "CN2 GIA", "59.43.* 全程精品网"),
                ("CT", "202.97.34.1 59.43.130.2", "CN2 GT", "AS4809/AS4134 混合半程"),
                ("CT", "202.97.51.9 113.108.81.189", "163 骨干", "AS4134 202.97.* 普通直连"),
                ("CU", "218.105.2.1 210.21.196.6", "CU 9929", "AS9929 联通精品网"),
                ("CU", "219.158.10.1 210.21.196.6", "CU 4837", "AS4837 联通普通骨干"),
                ("CM", "223.118.10.5 120.196.165.24", "CMIN2", "AS58807 移动精品网"),
                ("CM", "221.183.55.1 120.196.165.24", "CMI", "AS58453 移动国际直连"),
            ] {
                let hops: Vec<IpAddr> = path.split_whitespace().map(|s| s.parse().unwrap()).collect();
                assert_eq!(classify_route_hops(carrier, &hops), (tier, label), "{carrier}: {path}");
            }
        }

        traceroute_parser_extracts_hop_ips_and_last_rtt {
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

        unlock_helpers_extract_region_from_headers_and_json {
            for (location, country) in [
                ("https://www.netflix.com/sg-en/title/1", "SG"),
                ("https://www.disneyplus.com/en-jp", "JP"),
            ] {
                let header = format!("HTTP/1.1 302\r\nLocation: {location}\r\n");
                assert_eq!(extract_header_region(&header), country);
            }
            for (body, key, country) in [
                (r#"{"INNERTUBE_CONTEXT_GL":"US","region":"JP"}"#, "INNERTUBE_CONTEXT_GL", "US"),
                (r#"{"region":"TW"}"#, "region", "TW"),
            ] {
                assert_eq!(extract_json_region(body, key), country);
                assert_eq!(header_or_json("", body, key), country);
            }
        }

        safe_identifier_rejects_leading_dash_flags {
            for (raw, category, name) in [
                (" 443 ", "port", "443"),
                (" nginx ", "proc", "nginx"),
                ("SYSTEMD: unit.service", "systemd", "unit.service"),
                ("other: App", "proc", "App"),
                ("win_SVC: svc", "win_svc", "svc"),
            ] {
                let task = watch_spec(raw).unwrap();
                assert_eq!((task.kind.as_str(), task.name.as_str(), task.target.as_str()), (category, name, raw.trim()));
            }
            assert!(watch_spec(" ").is_none());
            assert!(watch_spec(&"a".repeat(97)).is_none());

            assert!(is_safe_identifier("nginx"));
            assert!(is_safe_identifier("docker-proxy"));
            assert!(!is_safe_identifier(""));
            assert!(!is_safe_identifier("-f"));
            assert!(!is_safe_identifier("--exact"));
        }
    }
}
