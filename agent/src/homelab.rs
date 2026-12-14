//! v5.0 Opt-in SSH Brute-Force Audit & Homelab Deep Telemetry (PVE, UPS, ZFS).
//! Evaluated on a low-frequency 60s background loop controlled by `node_config`.

use std::collections::VecDeque;
use std::fs;
#[cfg(unix)]
use std::io::{Read, Seek, SeekFrom};
#[cfg(any(unix, test))]
use std::net::IpAddr;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(any(unix, test))]
use std::path::Path;
#[cfg(unix)]
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::path::PathBuf;
use serde::{Deserialize, Serialize};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::process::Command;

use crate::collect::{PveInfo, UpsInfo, ZfsPool};

const SLOW_TICK: Duration = Duration::from_secs(60);
const NUT_TIMEOUT: Duration = Duration::from_millis(400);
const NUT_ADDR: &str = "127.0.0.1:3493";

#[cfg(unix)]
const ZPOOL_CACHE_TTL: Duration = Duration::from_secs(300);
#[cfg(unix)]
const ZPOOL_CMD_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const SSH_TAIL_BYTES: u64 = 64 * 1024;
#[cfg(unix)]
const MAX_SSH_ALERT_QUEUE: usize = 128;

#[cfg(any(unix, test))]
const BTMP_RECORD_SIZE_64: u64 = 384;

#[cfg(not(windows))]
const APCUPSD_PATHS: &[&str] = &[
    "/var/log/apcupsd.status",
    "/run/apcupsd.status",
    "/var/run/apcupsd.status",
];
#[cfg(windows)]
const APCUPSD_PATHS: &[&str] = &[r"C:\apcupsd\etc\apcupsd\apcupsd.status"];

#[derive(Default)]
pub struct HomelabState {
    ssh_queue_path: Option<PathBuf>,
    pub ssh_status: Option<&'static str>,
    pub pve: Option<PveInfo>,
    pub ssh_failed: Option<u64>,
    ssh_alert_queue: VecDeque<SshEvent>,
    pub ups: Option<UpsInfo>,
    pub zfs: Vec<ZfsPool>,
}

#[derive(Default, Clone, Debug)]
pub struct HomelabReport {
    pub pve: Option<PveInfo>,
    pub ssh_failed: Option<u64>,
    pub ssh_status: Option<&'static str>,
    pub ups: Option<UpsInfo>,
    pub zfs: Vec<ZfsPool>,
}

pub type SharedHomelab = Arc<Mutex<HomelabState>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SshEvent {
    pub id: String,
    pub ip: String,
}

pub fn new_shared_homelab(state_dir: Option<&std::path::Path>) -> SharedHomelab {
    let ssh_queue_path = state_dir.filter(|p| p.is_absolute() && p.is_dir()).map(|p| p.join("ssh-events.json"));
    let ssh_alert_queue = ssh_queue_path.as_ref()
        .and_then(|p| fs::File::open(p).ok())
        .and_then(|file| serde_json::from_reader(file).ok())
        .unwrap_or_default();
    Arc::new(Mutex::new(HomelabState { ssh_queue_path, ssh_alert_queue, ..Default::default() }))
}

pub fn pending_ssh_event(shared: &SharedHomelab) -> Option<SshEvent> {
    shared.lock().ok()?.ssh_alert_queue.front().cloned()
}

pub fn acknowledge_ssh_event(shared: &SharedHomelab, id: &str) {
    if let Ok(mut state) = shared.lock() {
        if state.ssh_alert_queue.front().is_some_and(|event| event.id == id) {
            let mut queue = state.ssh_alert_queue.clone();
            queue.pop_front();
            if persist_ssh_queue(&state, &queue) {
                state.ssh_alert_queue = queue;
            }
        }
    }
}

fn persist_ssh_queue(state: &HomelabState, queue: &VecDeque<SshEvent>) -> bool {
    if let Some(path) = &state.ssh_queue_path {
        if let Err(err) = crate::ops::write_state(path, queue) {
            eprintln!("cannot persist SSH events: {err}");
            return false;
        }
    }
    true
}

/// Reads the cached Homelab and SSH audit telemetry.
pub fn take_snapshot(shared: &SharedHomelab) -> HomelabReport {
    let Ok(g) = shared.lock() else {
        return HomelabReport::default();
    };
    HomelabReport {
        pve: g.pve.clone(),
        ssh_failed: g.ssh_failed,
        ssh_status: g.ssh_status,
        ups: g.ups.clone(),
        zfs: g.zfs.clone(),
    }
}

/// Spawns or replaces the 60s background tasks for `enable_ssh_audit` and `enable_homelab`.
pub fn respawn_homelab(
    handles: &mut Vec<tokio::task::JoinHandle<()>>,
    enable_ssh_audit: bool,
    enable_homelab: bool,
    shared: &SharedHomelab,
) {
    for h in handles.drain(..) {
        h.abort();
    }

    if !enable_ssh_audit {
        if let Ok(mut g) = shared.lock() {
            g.ssh_failed = None;
            g.ssh_status = None;
        }
    }
    if !enable_homelab {
        if let Ok(mut g) = shared.lock() {
            g.pve = None;
            g.ups = None;
            g.zfs.clear();
        }
    }

    #[cfg(unix)]
    if enable_ssh_audit {
        let state = Arc::clone(shared);
        handles.push(tokio::spawn(async move {
            let mut tracker = SshLogTracker::default();
            let mut ticker = tokio::time::interval(SLOW_TICK);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let (failed, alerts, status) = tracker.sample_host().await;
                if let Ok(mut g) = state.lock() {
                    g.ssh_failed = failed;
                    g.ssh_status = Some(status);
                    let mut queue = g.ssh_alert_queue.clone();
                    let before = queue.len();
                    for ip in alerts {
                        if queue.len() >= MAX_SSH_ALERT_QUEUE {
                            eprintln!("SSH audit event queue is full");
                            break;
                        }
                        use ring::rand::{SecureRandom, SystemRandom};
                        use base64::Engine as _;
                        let mut id = [0u8; 16];
                        if SystemRandom::new().fill(&mut id).is_ok() {
                            queue.push_back(SshEvent {
                                id: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id),
                                ip,
                            });
                        }
                    }
                    if queue.len() != before {
                        let _ = persist_ssh_queue(&g, &queue);
                        g.ssh_alert_queue = queue;
                    }
                }
            }
        }));
    }

    #[cfg(not(unix))]
    if enable_ssh_audit {
        if let Ok(mut state) = shared.lock() {
            state.ssh_status = Some("unavailable");
        }
    }

    if enable_homelab {
        let state = Arc::clone(shared);
        handles.push(tokio::spawn(async move {
            let mut sampler = HomelabSampler::default();
            let mut ticker = tokio::time::interval(SLOW_TICK);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let (pve, ups, zfs) = sampler.sample().await;
                if let Ok(mut g) = state.lock() {
                    g.pve = pve;
                    g.ups = ups;
                    g.zfs = zfs;
                }
            }
        }));
    }
}

#[derive(Default)]
struct HomelabSampler {
    ticks: u64,
    #[cfg(unix)]
    last_zpool_at: Option<tokio::time::Instant>,
    #[cfg(unix)]
    cached_zpool: Vec<ZfsPool>,
}

impl HomelabSampler {
    async fn sample(&mut self) -> (Option<PveInfo>, Option<UpsInfo>, Vec<ZfsPool>) {
        self.ticks = self.ticks.wrapping_add(1);
        #[cfg(target_os = "linux")]
        let pve = collect_pve_host();
        #[cfg(not(target_os = "linux"))]
        let pve = None;

        let ups = collect_ups().await;

        #[cfg(unix)]
        let zfs = self.collect_zfs().await;
        #[cfg(not(unix))]
        let zfs = Vec::new();

        (pve, ups, zfs)
    }

    #[cfg(unix)]
    async fn collect_zfs(&mut self) -> Vec<ZfsPool> {
        let kstat_dir = Path::new("/proc/spl/kstat/zfs");
        let dev_zfs_exists = Path::new("/dev/zfs").exists();
        let kstat_exists = kstat_dir.is_dir();
        if !dev_zfs_exists && !kstat_exists {
            return Vec::new();
        }

        if dev_zfs_exists {
            let expired = self
                .last_zpool_at
                .is_none_or(|t| t.elapsed() >= ZPOOL_CACHE_TTL);
            if expired {
                if let Some(pools) = query_zpool_list().await {
                    self.cached_zpool = pools;
                    self.last_zpool_at = Some(tokio::time::Instant::now());
                }
            }
        }

        if !self.cached_zpool.is_empty() {
            let mut out = self.cached_zpool.clone();
            if kstat_exists {
                for pool in &mut out {
                    if let Ok(st) = fs::read_to_string(kstat_dir.join(&pool.name).join("state")) {
                        let trimmed = st.trim();
                        if !trimmed.is_empty() {
                            pool.health = trimmed.to_owned();
                        }
                    }
                }
            }
            return out;
        }

        if kstat_exists {
            let caps = read_mounted_zfs_pool_caps();
            return parse_kstat_zfs_pools(kstat_dir, &caps);
        }

        Vec::new()
    }
}

// ---- 1. SSH Brute-Force Counter & Root Login Alert (`#[cfg(unix)]`) ----

/// Converts `/var/log/btmp` byte length into failed login record count on 64-bit Unix (`384` B/utmp).
#[cfg(any(unix, test))]
pub fn btmp_failed_count(byte_len: u64) -> u64 {
    if byte_len >= BTMP_RECORD_SIZE_64 {
        byte_len / BTMP_RECORD_SIZE_64
    } else {
        0
    }
}

/// Counts failed SSH login lines in a tail slice of `/var/log/auth.log` or `/var/log/secure`.
#[cfg(any(unix, test))]
pub fn count_ssh_failed_lines(text: &str) -> u64 {
    let mut count = 0u64;
    for line in text.lines() {
        if !line.contains("sshd") {
            continue;
        }
        if line.contains("Failed password")
            || line.contains("Invalid user")
            || line.contains("Failed keyboard-interactive")
        {
            count = count.saturating_add(1);
        }
    }
    count
}

/// Extracts non-loopback source IP from `sshd[...]: Accepted (password|publickey|...) for root from <IP>`.
#[cfg(any(unix, test))]
pub fn extract_accepted_root_ssh_ip(line: &str) -> Option<String> {
    if !line.contains("sshd") {
        return None;
    }
    let idx = line.find("Accepted ")?;
    let after = &line[idx + "Accepted ".len()..];
    let mut toks = after.split_ascii_whitespace();
    let method = toks.next()?;
    if !matches!(method, "password" | "publickey" | "keyboard-interactive")
        && !method.starts_with("keyboard-interactive/")
    {
        return None;
    }
    if toks.next()? != "for" || toks.next()? != "root" || toks.next()? != "from" {
        return None;
    }
    let ip_raw = toks.next()?;
    let ip: IpAddr = ip_raw.parse().ok()?;
    (!ip.is_loopback()).then(|| ip.to_string())
}

#[cfg(any(unix, test))]
#[derive(Default)]
pub struct SshLogTracker {
    primed: bool,
    last_path: String,
    last_id: u64,
    last_len: u64,
    #[cfg(any(target_os = "linux", test))]
    journal_since: Option<u64>,
    #[cfg(any(target_os = "linux", test))]
    journal_cursor: Option<String>,
}

#[cfg(any(unix, test))]
impl SshLogTracker {
    /// Pure stateful transition for SSH audit ticks:
    /// - First call primes file baseline and suppresses historical `Accepted ... for root` alerts.
    /// - Subsequent calls emit `ssh_failed` (`Some(n)` only when `n > 0`) and newly appended root login IPs.
    pub fn process_log_state(
        &mut self,
        path_key: &str,
        file_id: u64,
        file_len: u64,
        tail_text: &str,
        delta_text: Option<&str>,
        btmp_bytes: Option<u64>,
    ) -> (Option<u64>, Vec<String>) {
        let btmp_n = btmp_bytes.map_or(0, btmp_failed_count);
        let log_n = count_ssh_failed_lines(tail_text);
        let total = btmp_n.max(log_n);
        let ssh_failed = (total > 0).then_some(total);

        let was_primed = self.primed;
        self.primed = true;
        self.last_path.clear();
        self.last_path.push_str(path_key);
        self.last_id = file_id;
        self.last_len = file_len;

        if !was_primed {
            return (ssh_failed, Vec::new());
        }

        let mut alerts = Vec::new();
        if let Some(delta) = delta_text {
            for line in delta.lines() {
                if let Some(ip) = extract_accepted_root_ssh_ip(line) {
                    if !alerts.contains(&ip) {
                        alerts.push(ip);
                    }
                }
            }
        }
        (ssh_failed, alerts)
    }

    #[cfg(unix)]
    async fn sample_host(&mut self) -> (Option<u64>, Vec<String>, &'static str) {
        let btmp_bytes = fs::metadata("/var/log/btmp").ok().map(|m| m.len());

        for candidate in ["/var/log/auth.log", "/var/log/secure"] {
            let Ok(meta) = fs::metadata(candidate) else { continue };
            let len = meta.len();
            let ino = meta.ino();
            let tail_start = len.saturating_sub(SSH_TAIL_BYTES);
            let Some(tail_text) = read_file_range(candidate, tail_start, SSH_TAIL_BYTES, tail_start > 0)
            else {
                continue;
            };

            let delta_text = if !self.primed {
                None
            } else if self.last_path == candidate && self.last_id == ino {
                if len > self.last_len {
                    let from = self.last_len.max(len.saturating_sub(SSH_TAIL_BYTES));
                    let skip_partial = from > self.last_len;
                    read_file_range(candidate, from, len - from, skip_partial)
                } else if len < self.last_len {
                    read_file_range(candidate, 0, len.min(SSH_TAIL_BYTES), false)
                } else {
                    None
                }
            } else {
                read_file_range(candidate, 0, len.min(SSH_TAIL_BYTES), false)
            };

            let (failed, alerts) = self.process_log_state(
                candidate,
                ino,
                len,
                &tail_text,
                delta_text.as_deref(),
                btmp_bytes,
            );
            return (failed, alerts, "file");
        }

        #[cfg(target_os = "linux")]
        if let Some((failed, alerts)) = self.sample_journal().await {
            return (Some(failed), alerts, "journal");
        }
        let (failed, _) = self.process_log_state("", 0, 0, "", None, btmp_bytes);
        (failed, Vec::new(), "unavailable")
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn process_journal_output(&mut self, text: &str, now: u64) -> (u64, Vec<String>) {
        if let Some(cursor) = text.lines().last().and_then(|line| line.strip_prefix("-- cursor: ")) {
            self.journal_cursor = Some(cursor.to_owned());
        }
        let mut alerts = Vec::new();
        if self.journal_since.is_some() {
            for line in text.lines() {
                if let Some(ip) = extract_accepted_root_ssh_ip(line) {
                    if !alerts.contains(&ip) {
                        alerts.push(ip);
                    }
                }
            }
        }
        self.journal_since.get_or_insert(now);
        (count_ssh_failed_lines(text), alerts)
    }

    #[cfg(target_os = "linux")]
    async fn sample_journal(&mut self) -> Option<(u64, Vec<String>)> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        let previous = self.journal_since.unwrap_or(now).min(now);
        let mut cmd = Command::new("journalctl");
        cmd.args(["--no-pager", "--show-cursor", "-o", "short", "-n", "2000", "-t", "sshd", "-t", "sshd-session"]);
        if let Some(cursor) = &self.journal_cursor {
            cmd.arg(format!("--after-cursor={cursor}"));
        } else {
            cmd.arg(format!("--since=@{previous}"));
        }
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await.ok()?.ok()?;
        if !out.status.success() || String::from_utf8_lossy(&out.stderr).contains("not seeing messages") {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Some(self.process_journal_output(&text, now))
    }
}

#[cfg(unix)]
fn read_file_range(path: &str, offset: u64, max_bytes: u64, skip_first_partial_line: bool) -> Option<String> {
    if max_bytes == 0 {
        return Some(String::new());
    }
    let mut file = fs::File::open(path).ok()?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).ok()?;
    }
    let cap = usize::try_from(max_bytes.min(65_536)).unwrap_or(65_536);
    let mut buf = Vec::with_capacity(cap.min(8192));
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    let slice = if skip_first_partial_line {
        match buf.iter().position(|&b| b == b'\n') {
            Some(nl) => &buf[nl + 1..],
            None => &[][..],
        }
    } else {
        &buf[..]
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

// ---- 2. Proxmox VE (`PveInfo`) ----

#[cfg(target_os = "linux")]
fn collect_pve_host() -> Option<PveInfo> {
    let root = Path::new("/");
    let vmlist_path = root.join("etc/pve/.vmlist");
    let text = fs::read_to_string(vmlist_path).ok()?;
    let short_host = fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .and_then(|h| h.trim().split('.').next().map(str::to_owned));
    parse_pve_vmlist_in(root, &text, short_host.as_deref())
}

/// Parses Proxmox `/etc/pve/.vmlist` JSON and counts total vs running LXC & QEMU guests
/// under `fs_root` without spawning subprocesses.
#[cfg(any(target_os = "linux", test))]
pub fn parse_pve_vmlist_in(
    fs_root: &Path,
    vmlist_json: &str,
    local_node: Option<&str>,
) -> Option<PveInfo> {
    let root_val: serde_json::Value = serde_json::from_str(vmlist_json).ok()?;
    let ids = root_val.get("ids")?.as_object()?;

    let filter_node = local_node.filter(|ln| {
        !ln.is_empty()
            && (fs_root.join("etc/pve/nodes").join(ln).is_dir()
                || ids.values().any(|v| {
                    v.get("node")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(ln))
                }))
    });

    let mut lxc_total = 0u32;
    let mut lxc_running = 0u32;
    let mut qemu_total = 0u32;
    let mut qemu_running = 0u32;

    for (vmid, entry) in ids {
        if vmid.is_empty() || !vmid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some(ln) = filter_node {
            if let Some(entry_node) = entry.get("node").and_then(serde_json::Value::as_str) {
                if !entry_node.is_empty() && !entry_node.eq_ignore_ascii_case(ln) {
                    continue;
                }
            }
        }
        let Some(kind) = entry.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        match kind {
            "qemu" => {
                qemu_total = qemu_total.saturating_add(1);
                if is_pve_qemu_running(fs_root, vmid) {
                    qemu_running = qemu_running.saturating_add(1);
                }
            }
            "lxc" | "openvz" => {
                lxc_total = lxc_total.saturating_add(1);
                if is_pve_lxc_running(fs_root, vmid) {
                    lxc_running = lxc_running.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    Some(PveInfo { lxc_running, lxc_total, qemu_running, qemu_total })
}

#[cfg(any(target_os = "linux", test))]
fn is_pve_qemu_running(fs_root: &Path, vmid: &str) -> bool {
    let pid_rel_paths = [
        format!("run/qemu-server/{vmid}.pid"),
        format!("var/run/qemu-server/{vmid}.pid"),
    ];
    let proc_dir = fs_root.join("proc");
    let has_proc = proc_dir.is_dir();

    for rel in pid_rel_paths {
        let p = fs_root.join(rel);
        if !p.exists() {
            continue;
        }
        if !has_proc {
            return true;
        }
        match fs::read_to_string(&p) {
            Ok(txt) => {
                let pid = txt.trim();
                if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) {
                    if proc_dir.join(pid).exists() {
                        return true;
                    }
                } else {
                    return true;
                }
            }
            // Unprivileged agent user may be able to `stat` `/run/qemu-server/<id>.pid` without read permission.
            Err(_) => return true,
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn is_pve_lxc_running(fs_root: &Path, vmid: &str) -> bool {
    let cg_candidates = [
        fs_root.join("sys/fs/cgroup/lxc").join(vmid),
        fs_root.join("sys/fs/cgroup").join(format!("lxc.payload.{vmid}")),
        fs_root.join("sys/fs/cgroup/memory/lxc").join(vmid),
    ];
    for dir in cg_candidates {
        if !dir.is_dir() {
            continue;
        }
        let procs = dir.join("cgroup.procs");
        if procs.exists() {
            match fs::read_to_string(&procs) {
                Ok(txt) if !txt.trim().is_empty() => return true,
                Ok(_) => continue,
                Err(_) => return true,
            }
        }
        return true;
    }

    if let Ok(veinfo) = fs::read_to_string(fs_root.join("proc/vz/veinfo")) {
        if veinfo.lines().any(|l| l.split_ascii_whitespace().next() == Some(vmid)) {
            return true;
        }
    }
    false
}

// ---- 3. UPS Telemetry: NUT (`127.0.0.1:3493`) & `apcupsd.status` ----

async fn collect_ups() -> Option<UpsInfo> {
    if let Some(nut) = query_nut_ups(NUT_ADDR).await {
        return Some(nut);
    }
    for path in APCUPSD_PATHS {
        if let Ok(text) = fs::read_to_string(path) {
            if let Some(info) = parse_apcupsd_status(&text) {
                return Some(info);
            }
        }
    }
    None
}

async fn query_nut_ups(addr: &str) -> Option<UpsInfo> {
    let fut = async {
        let mut stream = TcpStream::connect(addr).await.ok()?;
        stream.write_all(b"LIST UPS\n").await.ok()?;
        stream.flush().await.ok()?;

        let list_resp = read_nut_block(&mut stream, "END LIST UPS", 8192).await?;
        let ups_name = parse_nut_ups_list(&list_resp)?;

        let cmd = format!("LIST VAR {ups_name}\nLOGOUT\n");
        stream.write_all(cmd.as_bytes()).await.ok()?;
        stream.flush().await.ok()?;

        let var_resp = read_nut_block(&mut stream, "END LIST VAR", 16384).await?;
        parse_nut_vars(&var_resp)
    };
    tokio::time::timeout(NUT_TIMEOUT, fut).await.ok().flatten()
}

async fn read_nut_block(stream: &mut TcpStream, end_marker: &str, cap: usize) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while buf.len() < cap {
        let Ok(n) = stream.read(&mut chunk).await else { break };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Ok(s) = std::str::from_utf8(&buf) {
            if s.lines().any(|l| l.starts_with(end_marker) || l.starts_with("ERR ")) {
                break;
            }
        }
    }
    (!buf.is_empty()).then(|| String::from_utf8_lossy(&buf).into_owned())
}

/// Extracts the first valid UPS identifier from NUT `LIST UPS` output.
pub fn parse_nut_ups_list(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("UPS ") else { continue };
        let Some(name) = rest.split_ascii_whitespace().next() else { continue };
        if !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Some(name.to_owned());
        }
    }
    None
}

/// Parses NUT `LIST VAR <ups>` lines into [`UpsInfo`].
pub fn parse_nut_vars(text: &str) -> Option<UpsInfo> {
    let mut status: Option<String> = None;
    let mut charge_pct: Option<u8> = None;
    let mut load_pct: Option<u8> = None;
    let mut load_f64: Option<f64> = None;
    let mut runtime_secs: Option<u64> = None;
    let mut direct_power_w: Option<u32> = None;
    let mut nom_realpower_w: Option<f64> = None;

    for line in text.lines() {
        let Some(rest) = line.strip_prefix("VAR ") else { continue };
        let rest = rest.trim_start();
        let Some(sp1) = rest.find(char::is_whitespace) else { continue };
        let after_ups = rest[sp1..].trim_start();
        let Some(sp2) = after_ups.find(char::is_whitespace) else { continue };
        let var_name = &after_ups[..sp2];
        let val = after_ups[sp2..].trim().trim_matches('"').trim();
        if val.is_empty() {
            continue;
        }

        match var_name {
            "ups.status" => status = Some(val.to_owned()),
            "battery.charge" => {
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() && v >= 0.0 {
                        charge_pct = Some(v.clamp(0.0, 100.0).round() as u8);
                    }
                }
            }
            "ups.load" => {
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() && v >= 0.0 {
                        let clamped = v.clamp(0.0, 100.0);
                        load_f64 = Some(clamped);
                        load_pct = Some(clamped.round() as u8);
                    }
                }
            }
            "battery.runtime" => {
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() && v >= 0.0 {
                        runtime_secs = Some(v.round() as u64);
                    }
                }
            }
            "ups.realpower" | "ups.power" => {
                if direct_power_w.is_none() || var_name == "ups.realpower" {
                    if let Ok(v) = val.parse::<f64>() {
                        if v.is_finite() && v >= 0.0 {
                            direct_power_w = Some(v.round().min(f64::from(u32::MAX)) as u32);
                        }
                    }
                }
            }
            "ups.realpower.nominal" => {
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() && v > 0.0 {
                        nom_realpower_w = Some(v);
                    }
                }
            }
            _ => {}
        }
    }

    let status = status?;
    let power_w = direct_power_w.or_else(|| match (nom_realpower_w, load_f64) {
        (Some(nom), Some(ld)) => Some(((nom * ld) / 100.0).round().min(f64::from(u32::MAX)) as u32),
        _ => None,
    });

    Some(UpsInfo {
        charge_pct,
        load_pct,
        power_w,
        runtime_secs,
        status,
    })
}

/// Parses `apcupsd.status` (`STATUS`, `BCHARGE`, `TIMELEFT`, `LOADPCT`, `NOMPOWER`).
pub fn parse_apcupsd_status(text: &str) -> Option<UpsInfo> {
    let mut status: Option<String> = None;
    let mut charge_pct: Option<u8> = None;
    let mut load_pct: Option<u8> = None;
    let mut load_f64: Option<f64> = None;
    let mut runtime_secs: Option<u64> = None;
    let mut direct_power_w: Option<u32> = None;
    let mut nom_power_w: Option<f64> = None;

    for line in text.lines() {
        let Some((raw_k, raw_v)) = line.split_once(':') else { continue };
        let key = raw_k.trim();
        let val = raw_v.trim();
        if val.is_empty() {
            continue;
        }
        let mut toks = val.split_ascii_whitespace();
        let first_num = || toks.clone().next().and_then(|s| s.parse::<f64>().ok()).filter(|v| v.is_finite());

        match key {
            "STATUS" => status = Some(val.to_owned()),
            "BCHARGE" => {
                if let Some(v) = first_num().filter(|&v| v >= 0.0) {
                    charge_pct = Some(v.clamp(0.0, 100.0).round() as u8);
                }
            }
            "LOADPCT" => {
                if let Some(v) = first_num().filter(|&v| v >= 0.0) {
                    let clamped = v.clamp(0.0, 100.0);
                    load_f64 = Some(clamped);
                    load_pct = Some(clamped.round() as u8);
                }
            }
            "TIMELEFT" => {
                if let Some(v) = first_num().filter(|&v| v >= 0.0) {
                    let _ = toks.next();
                    let unit = toks.next().unwrap_or("Minutes");
                    let secs = if unit.starts_with(['s', 'S']) { v } else { v * 60.0 };
                    runtime_secs = Some(secs.round() as u64);
                }
            }
            "OUTPUTPOWER" | "REALPOWER" | "LOADW" => {
                if let Some(v) = first_num().filter(|&v| v >= 0.0) {
                    direct_power_w = Some(v.round().min(f64::from(u32::MAX)) as u32);
                }
            }
            "NOMPOWER" => {
                if let Some(v) = first_num().filter(|&v| v > 0.0) {
                    nom_power_w = Some(v);
                }
            }
            _ => {}
        }
    }

    let status = status?;
    let power_w = direct_power_w.or_else(|| match (nom_power_w, load_f64) {
        (Some(nom), Some(ld)) => Some(((nom * ld) / 100.0).round().min(f64::from(u32::MAX)) as u32),
        _ => None,
    });

    Some(UpsInfo {
        charge_pct,
        load_pct,
        power_w,
        runtime_secs,
        status,
    })
}

// ---- 4. ZFS Pool Health & Capacity (`Vec<ZfsPool>`) ----

/// Parses `zpool list -Hp -o name,size,alloc,health` output into sorted [`ZfsPool`] entries.
#[cfg(any(unix, test))]
pub fn parse_zpool_list(stdout: &str) -> Vec<ZfsPool> {
    let mut pools = Vec::new();
    for line in stdout.lines() {
        let mut cols = line.split_ascii_whitespace();
        let Some(name) = cols.next().filter(|s| !s.is_empty()) else { continue };
        let Some(size) = cols.next().and_then(|s| s.parse::<u64>().ok()) else { continue };
        let Some(alloc) = cols.next().and_then(|s| s.parse::<u64>().ok()) else { continue };
        let Some(health) = cols.next().filter(|s| !s.is_empty()) else { continue };
        if size == 0 {
            continue;
        }
        pools.push(ZfsPool {
            alloc,
            health: health.to_owned(),
            name: name.to_owned(),
            size,
        });
    }
    pools.sort_by(|a, b| a.name.cmp(&b.name));
    pools
}

/// Scans `/proc/spl/kstat/zfs/<pool>/state` directories and pairs them with `(pool, size, alloc)` capacities.
#[cfg(any(unix, test))]
pub fn parse_kstat_zfs_pools(
    kstat_zfs_dir: &Path,
    mount_caps: &[(String, u64, u64)],
) -> Vec<ZfsPool> {
    let Ok(entries) = fs::read_dir(kstat_zfs_dir) else {
        return Vec::new();
    };
    let mut pools = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if name.is_empty() {
            continue;
        }
        let Ok(raw_state) = fs::read_to_string(path.join("state")) else { continue };
        let health = raw_state.trim();
        if health.is_empty() {
            continue;
        }
        let (size, alloc) = mount_caps
            .iter()
            .find(|(p, _, _)| p == &name)
            .map_or((0, 0), |(_, sz, al)| (*sz, *al));
        pools.push(ZfsPool {
            alloc,
            health: health.to_owned(),
            name,
            size,
        });
    }
    pools.sort_by(|a, b| a.name.cmp(&b.name));
    pools
}

#[cfg(unix)]
async fn query_zpool_list() -> Option<Vec<ZfsPool>> {
    let mut cmd = Command::new("zpool");
    cmd.args(["list", "-Hp", "-o", "name,size,alloc,health"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(ZPOOL_CMD_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let pools = parse_zpool_list(&text);
    (!pools.is_empty()).then_some(pools)
}

#[cfg(unix)]
fn read_mounted_zfs_pool_caps() -> Vec<(String, u64, u64)> {
    let Ok(mounts) = fs::read_to_string("/proc/self/mounts") else {
        return Vec::new();
    };
    let mut seen_datasets: Vec<&str> = Vec::new();
    let mut pools: Vec<(String, u64, u64)> = Vec::new();

    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let (Some(dev), Some(raw_mount), Some(fstype)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if fstype != "zfs" || dev.contains('@') || seen_datasets.contains(&dev) {
            continue;
        }
        seen_datasets.push(dev);
        let mount = if raw_mount.contains("\\040") {
            raw_mount.replace("\\040", " ")
        } else {
            raw_mount.to_owned()
        };
        let Some((used, avail)) = unix_statvfs_used_avail(&mount) else { continue };
        let pool = dev.split('/').next().unwrap_or(dev);
        if let Some(entry) = pools.iter_mut().find(|(p, _, _)| p == pool) {
            entry.1 = entry.1.saturating_add(used);
            entry.2 = entry.2.max(avail);
        } else {
            pools.push((pool.to_owned(), used, avail));
        }
    }

    pools
        .into_iter()
        .map(|(pool, used, avail)| (pool, used.saturating_add(avail), used))
        .collect()
}

#[cfg(unix)]
fn unix_statvfs_used_avail(mount: &str) -> Option<(u64, u64)> {
    let c_mount = std::ffi::CString::new(mount).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_mount.as_ptr(), &raw mut st) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let bs = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    #[allow(clippy::unnecessary_cast)]
    let blocks = st.f_blocks as u64;
    #[allow(clippy::unnecessary_cast)]
    let bfree = st.f_bfree as u64;
    #[allow(clippy::unnecessary_cast)]
    let bavail = st.f_bavail as u64;
    let used = blocks.saturating_sub(bfree).saturating_mul(bs);
    let avail = bavail.saturating_mul(bs);
    Some((used, avail))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tokio::net::TcpListener;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rustprobe-homelab-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ssh_audit_counts_btmp_and_auth_log_while_ignoring_startup_historical_root_logins() {
        assert_eq!(btmp_failed_count(0), 0);
        assert_eq!(btmp_failed_count(383), 0);
        assert_eq!(btmp_failed_count(384 * 12), 12);

        let initial_log = "\
Dec  2 01:00:01 host sshd[101]: Failed password for invalid user admin from 203.0.113.5 port 51200 ssh2\n\
Dec  2 01:00:02 host sshd[102]: Invalid user ubnt from 203.0.113.9 port 51201\n\
Dec  2 01:00:05 host sshd[103]: Accepted publickey for root from 198.51.100.10 port 44112 ssh2: ED25519 SHA256:abc\n\
Dec  2 01:00:06 host sudo: pam_unix(sudo:auth): authentication failure; Failed password\n";

        let mut tracker = SshLogTracker::default();
        // Tick 1 (startup): counts failures (`max(btmp=5, log=2) == 5`), suppresses historical root login!
        let (failed1, alerts1) = tracker.process_log_state(
            "/var/log/auth.log",
            99,
            initial_log.len() as u64,
            initial_log,
            Some(initial_log),
            Some(384 * 5),
        );
        assert_eq!(failed1, Some(5));
        assert!(alerts1.is_empty(), "startup tick must not false-alert on historical root logins");

        // Tick 2: newly appended lines include loopback root (ignored), non-root user (ignored), and external root (alerted!).
        let delta = "\
Dec  2 01:01:00 host sshd[201]: Accepted publickey for root from 127.0.0.1 port 33221 ssh2\n\
Dec  2 01:01:01 host sshd[202]: Accepted password for deploy from 198.51.100.77 port 33222 ssh2\n\
Dec  2 01:01:02 host sshd[203]: Accepted password for root from 198.51.100.77 port 33223 ssh2\n\
Dec  2 01:01:03 host sshd[204]: Accepted publickey for root from 2001:db8::99 port 33224 ssh2\n";
        let combined = format!("{initial_log}{delta}");
        let (failed2, alerts2) = tracker.process_log_state(
            "/var/log/auth.log",
            99,
            combined.len() as u64,
            &combined,
            Some(delta),
            None,
        );
        assert_eq!(failed2, Some(2));
        assert_eq!(alerts2, vec!["198.51.100.77".to_owned(), "2001:db8::99".to_owned()]);

        // Zero failures emit `None` rather than `Some(0)`.
        let mut clean_tracker = SshLogTracker::default();
        assert_eq!(clean_tracker.process_log_state("", 0, 0, "", None, Some(0)).0, None);
    }

    #[test]
    fn ssh_journal_short_output_parses_failures_cursor_and_deduplicates_root_alerts() {
        let mut tracker = SshLogTracker::default();
        let first_tick = "\
Dec 02 01:00:01 host sshd[101]: Failed password for invalid user admin from 203.0.113.5 port 51200 ssh2\n\
Dec 02 01:00:02 host sshd-session[102]: Invalid user ubnt from 203.0.113.9 port 51201\n\
Dec 02 01:00:05 host sshd-session[103]: Accepted publickey for root from 198.51.100.10 port 44112 ssh2\n\
-- cursor: s=first;i=1;b=boot1\n";
        let (failed1, alerts1) = tracker.process_journal_output(first_tick, 1_764_637_205);
        assert_eq!(failed1, 2);
        assert!(alerts1.is_empty(), "initial journal tick primes baseline without alerting");
        assert_eq!(tracker.journal_cursor.as_deref(), Some("s=first;i=1;b=boot1"));

        let second_tick = "\
Dec 02 01:01:00 host sshd-session[201]: Failed keyboard-interactive/pam for root from 203.0.113.11 port 51210 ssh2\n\
Dec 02 01:01:01 host sshd[202]: Accepted password for root from 198.51.100.77 port 33223 ssh2\n\
Dec 02 01:01:02 host sshd-session[203]: Accepted publickey for root from 198.51.100.77 port 33224 ssh2\n\
Dec 02 01:01:03 host sshd-session[204]: Accepted publickey for root from 127.0.0.1 port 33225 ssh2\n\
Dec 02 01:01:04 host sshd-session[205]: Accepted publickey for root from 2001:db8::99 port 33226 ssh2\n\
-- cursor: s=second;i=2;b=boot1\n";
        let (failed2, alerts2) = tracker.process_journal_output(second_tick, 1_764_637_265);
        assert_eq!(failed2, 1);
        assert_eq!(alerts2, vec!["198.51.100.77".to_owned(), "2001:db8::99".to_owned()]);
        assert_eq!(tracker.journal_cursor.as_deref(), Some("s=second;i=2;b=boot1"));
    }

    #[test]
    fn pve_vmlist_parser_counts_running_and_stopped_lxc_and_qemu_guests() {
        let tmp = TempDir::new("pve");
        let root = &tmp.0;
        fs::create_dir_all(root.join("run/qemu-server")).unwrap();
        fs::write(root.join("run/qemu-server/100.pid"), "4321\n").unwrap();

        fs::create_dir_all(root.join("sys/fs/cgroup/lxc/200")).unwrap();
        fs::write(root.join("sys/fs/cgroup/lxc/200/cgroup.procs"), "8765\n").unwrap();
        // LXC 201 has empty `cgroup.procs` -> stopped.
        fs::create_dir_all(root.join("sys/fs/cgroup/lxc/201")).unwrap();
        fs::write(root.join("sys/fs/cgroup/lxc/201/cgroup.procs"), "\n").unwrap();

        let vmlist = r#"{
            "version": 1,
            "ids": {
                "100": { "node": "pve1", "type": "qemu", "version": 4 },
                "101": { "node": "pve1", "type": "qemu", "version": 2 },
                "200": { "node": "pve1", "type": "lxc", "version": 1 },
                "201": { "node": "pve1", "type": "lxc", "version": 1 },
                "300": { "node": "pve2", "type": "qemu", "version": 1 }
            }
        }"#;

        let info = parse_pve_vmlist_in(root, vmlist, Some("pve1")).unwrap();
        assert_eq!(
            info,
            PveInfo {
                lxc_running: 1,
                lxc_total: 2,
                qemu_running: 1,
                qemu_total: 2,
            }
        );

        let serialized = serde_json::to_string(&info).unwrap();
        assert_eq!(
            serialized,
            r#"{"lxc_running":1,"lxc_total":2,"qemu_running":1,"qemu_total":2}"#,
            "PveInfo keys must serialize in strict ASCII alphabetical order"
        );
    }

    #[tokio::test]
    async fn nut_tcp_protocol_and_apcupsd_parsers_extract_ups_telemetry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 256];
                let _ = sock.read(&mut req).await;
                let _ = sock
                    .write_all(b"BEGIN LIST UPS\nUPS rack_ups \"APC Smart-UPS\"\nEND LIST UPS\n")
                    .await;
                let _ = sock.read(&mut req).await;
                let vars = "\
BEGIN LIST VAR rack_ups\n\
VAR rack_ups battery.charge \"100\"\n\
VAR rack_ups battery.runtime \"2400\"\n\
VAR rack_ups ups.load \"18\"\n\
VAR rack_ups ups.realpower.nominal \"500\"\n\
VAR rack_ups ups.status \"OL\"\n\
END LIST VAR rack_ups\n";
                let _ = sock.write_all(vars.as_bytes()).await;
            }
        });

        let nut_info = query_nut_ups(&addr).await.unwrap();
        assert_eq!(
            nut_info,
            UpsInfo {
                charge_pct: Some(100),
                load_pct: Some(18),
                power_w: Some(90),
                runtime_secs: Some(2400),
                status: "OL".into(),
            }
        );
        let nut_json = serde_json::to_string(&nut_info).unwrap();
        assert_eq!(
            nut_json,
            r#"{"charge_pct":100,"load_pct":18,"power_w":90,"runtime_secs":2400,"status":"OL"}"#
        );

        let apc_sample = "\
APC      : 001,036,0888
STATUS   : ONLINE
LOADPCT  : 20.0 Percent
BCHARGE  : 98.6 Percent
TIMELEFT : 35.5 Minutes
NOMPOWER : 600 Watts
END APC  : 2026-12-02 02:00:00 +0000
";
        let apc_info = parse_apcupsd_status(apc_sample).unwrap();
        assert_eq!(
            apc_info,
            UpsInfo {
                charge_pct: Some(99),
                load_pct: Some(20),
                power_w: Some(120),
                runtime_secs: Some(2130),
                status: "ONLINE".into(),
            }
        );
    }

    #[test]
    fn zfs_zpool_list_and_kstat_directory_parsers_sort_and_format_alphabetically() {
        let zpool_out = "\
tank\t4398046511104\t1099511627776\tONLINE\n\
backup\t2199023255552\t549755813888\tDEGRADED\n";
        let pools = parse_zpool_list(zpool_out);
        assert_eq!(pools.len(), 2);
        assert_eq!(pools[0].name, "backup");
        assert_eq!(pools[0].health, "DEGRADED");
        assert_eq!(pools[1].name, "tank");
        assert_eq!(pools[1].size, 4_398_046_511_104);
        assert_eq!(pools[1].alloc, 1_099_511_627_776);

        let tank_json = serde_json::to_string(&pools[1]).unwrap();
        assert_eq!(
            tank_json,
            r#"{"alloc":1099511627776,"health":"ONLINE","name":"tank","size":4398046511104}"#
        );

        let tmp = TempDir::new("zfs-kstat");
        let kstat = &tmp.0;
        fs::write(kstat.join("arcstats"), "header\n").unwrap();
        fs::create_dir_all(kstat.join("rpool")).unwrap();
        fs::write(kstat.join("rpool/state"), "ONLINE\n").unwrap();
        let kstat_pools = parse_kstat_zfs_pools(kstat, &[("rpool".into(), 1000, 250)]);
        assert_eq!(
            kstat_pools,
            vec![ZfsPool {
                alloc: 250,
                health: "ONLINE".into(),
                name: "rpool".into(),
                size: 1000,
            }]
        );
    }

    #[test]
    fn ssh_event_remains_durable_until_matching_acknowledgment() {
        let dir = TempDir::new("ssh-events");
        let shared = new_shared_homelab(Some(&dir.0));
        {
            let mut g = shared.lock().unwrap();
            g.ssh_failed = Some(14);
            g.ssh_alert_queue.push_back(SshEvent { id: "fixture".into(), ip: "203.0.113.44".into() });
            assert!(persist_ssh_queue(&g, &g.ssh_alert_queue));
        }
        assert_eq!(take_snapshot(&shared).ssh_failed, Some(14));
        assert_eq!(pending_ssh_event(&shared).unwrap().ip, "203.0.113.44");
        acknowledge_ssh_event(&shared, "wrong-id");
        let restarted = new_shared_homelab(Some(&dir.0));
        assert_eq!(pending_ssh_event(&restarted).unwrap().id, "fixture");
        acknowledge_ssh_event(&restarted, "fixture");
        assert!(pending_ssh_event(&new_shared_homelab(Some(&dir.0))).is_none());
    }
}
