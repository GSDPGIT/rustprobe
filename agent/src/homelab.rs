//! v5.0 Opt-in SSH Brute-Force Audit & Homelab Deep Telemetry (PVE, UPS, ZFS).
//! Evaluated on a low-frequency 60s background loop controlled by `node_config`.

use crate::{session::periodic, transport::*};
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
#[cfg(any(unix, test))]
use crate::collect::volumes::ZfsUsage;
use crate::collect::{PveInfo, UpsInfo, ZfsPool};

const SLOW_TICK: Duration = Duration::from_secs(60);
const NUT_TIMEOUT: Duration = Duration::from_millis(400);
const NUT_ADDR: &str = "127.0.0.1:3493";

#[cfg(any(unix, test))]
const BTMP_RECORD_SIZE_64: u64 = 384;

#[cfg(not(windows))]
const APCUPSD_PATHS: &[&str] = &["/var/log/apcupsd.status", "/run/apcupsd.status", "/var/run/apcupsd.status"];
#[cfg(windows)]
const APCUPSD_PATHS: &[&str] = &[r"C:\apcupsd\etc\apcupsd\apcupsd.status"];

#[derive(Debug, Default)]
pub struct HomelabState {
    ssh_queue_path: Option<PathBuf>,
    ssh_alert_queue: VecDeque<SshEvent>,
    report: HomelabReport,
}

#[derive(Default, Clone, Debug)]
pub struct HomelabReport {
    pub pve: Option<PveInfo>,
    pub ssh_failed: Option<u64>,
    pub ssh_status: Option<&'static str>,
    pub ups: Option<UpsInfo>,
    pub zfs: crate::collect::Samples<ZfsPool>,
}

pub type SharedHomelab = Arc<Mutex<HomelabState>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SshEvent {
    pub id: String,
    pub(crate) ip: String,
}

pub fn new_shared_homelab(state_dir: Option<&Path>) -> SharedHomelab {
    let ssh_queue_path =
        state_dir.filter(|p| p.is_absolute() && p.is_dir()).map(|p| p.join("ssh-events.json"));
    let ssh_alert_queue = ssh_queue_path.as_deref().and_then(|p| crate::ops::read_state(p).ok()).unwrap_or_default();
    Arc::new(Mutex::new(HomelabState { ssh_queue_path, ssh_alert_queue, ..Default::default() }))
}

pub fn pending_ssh_event(shared: &SharedHomelab) -> Option<SshEvent> {
    shared.lock().ok()?.ssh_alert_queue.front().cloned()
}

pub fn acknowledge_ssh_event(shared: &SharedHomelab, id: &str) {
    let Ok(mut state) = shared.lock() else { return };
    if state.ssh_alert_queue.front().is_some_and(|event| event.id == id) {
        // Apply and undo under one lock instead of copying the entire queue.
        if let Some(event) = state.ssh_alert_queue.pop_front() {
            if !state.persist() {
                state.ssh_alert_queue.push_front(event);
            }
        }
    }
}

impl HomelabState {
    fn persist(&self) -> bool {
        self.ssh_queue_path.as_ref().is_none_or(|path| {
            let written = crate::ops::write_state(path, &self.ssh_alert_queue);
            written.inspect_err(|err| eprintln!("cannot persist SSH events: {err}")).is_ok()
        })
    }
}

/// Reads the cached Homelab and SSH audit telemetry.
pub fn take_snapshot(shared: &SharedHomelab) -> HomelabReport {
    shared.lock().map(|state| state.report.clone()).unwrap_or_default()
}

fn prepare_report(shared: &SharedHomelab, enable_ssh_audit: bool, enable_homelab: bool, new_session: bool) {
    if let Ok(mut state) = shared.lock() {
        let report = &mut state.report;
        // The queue survives a reconnect. Unstamped sensor readings from
        // the previous session must wait for a new sample.
        if new_session {
            *report = HomelabReport::default();
        }
        if !enable_ssh_audit {
            report.ssh_failed = None;
            report.ssh_status = None;
        } else if !cfg!(unix) {
            report.ssh_status = Some("unavailable");
        }
        if !enable_homelab {
            report.pve = None;
            report.ups = None;
            report.zfs = None;
        }
    }
}

/// Spawns or replaces the 60s background tasks for `enable_ssh_audit` and `enable_homelab`.
pub fn respawn_homelab(
    handles: &mut tokio::task::JoinSet<()>,
    enable_ssh_audit: bool,
    enable_homelab: bool,
    shared: &SharedHomelab,
    new_session: bool,
) {
    *handles = tokio::task::JoinSet::new();
    prepare_report(shared, enable_ssh_audit, enable_homelab, new_session);

    #[cfg(target_family = "unix")]
    if enable_ssh_audit {
        let state = Arc::clone(shared);
        let mut tracker = SshLogTracker::default();
        handles.spawn(periodic(Duration::ZERO, SLOW_TICK, async move || {
            let (failed, alerts, status) = tracker.sample_host().await;
            if let Ok(mut g) = state.lock() {
                g.report.ssh_failed = failed;
                g.report.ssh_status = Some(status);
                g.enqueue(alerts);
            }
        }));
    }

    if enable_homelab {
        let state = Arc::clone(shared);
        let mut sampler = host::Devices::new();
        handles.spawn(periodic(Duration::ZERO, SLOW_TICK, async move || {
            let (pve, ups, pools) = sampler.sample().await;
            let devices = (pve, ups, crate::collect::shared(pools));
            if let Ok(mut g) = state.lock() {
                let report = &mut g.report;
                (report.pve, report.ups, report.zfs) = devices;
            }
        }));
    }
}

// Unix sampling retains the pool cache between cycles. The Windows
// worker needs no cache, subprocess or ZFS capability.
#[cfg(not(target_family = "unix"))]
mod host {
    pub(super) struct Devices;

    impl Devices {
        pub(super) fn new() -> Self { Self }

        pub(super) async fn sample(&mut self) -> super::DeviceSample {
            (None, super::collect_ups().await, Vec::new())
        }
    }
}

type DeviceSample = (Option<PveInfo>, Option<UpsInfo>, Vec<ZfsPool>);

// ---- 1. SSH Brute-Force Counter & Root Login Alert (`#[cfg(unix)]`) ----

/// Converts `/var/log/btmp` byte length into failed login record count on 64-bit Unix (`384` B/utmp).
#[cfg(any(unix, test))]
pub fn btmp_failed_count(byte_len: u64) -> u64 {
    byte_len / BTMP_RECORD_SIZE_64
}

/// Counts failed SSH login lines in a tail slice of `/var/log/auth.log` or `/var/log/secure`.
#[cfg(any(unix, test))]
pub fn count_ssh_failed_lines(text: &str) -> u64 {
    const EVENTS: [&str; 3] = ["Failed password", "Invalid user", "Failed keyboard-interactive"];
    let matched = |line: &&str| line.contains("sshd") && EVENTS.iter().any(|&event| line.contains(event));
    text.lines().filter(matched).count() as u64
}

/// Extracts non-loopback source IP from `sshd[...]: Accepted (password|publickey|...) for root from <IP>`.
#[cfg(any(unix, test))]
pub fn extract_accepted_root_ssh_ip(line: &str) -> Option<String> {
    line.contains("sshd").then_some(())?;
    let (_, detail) = line.split_once("Accepted ")?;
    let mut parts = detail.split_ascii_whitespace();
    let method = parts.next()?;
    let supported = matches!(method, "password" | "publickey" | "keyboard-interactive")
        || method.starts_with("keyboard-interactive/");
    (supported && parts.by_ref().take(3).eq(["for", "root", "from"])).then_some(())?;
    let ip = parts.next()?.parse::<IpAddr>().ok()?;
    (!ip.is_loopback()).then(|| ip.to_string())
}

#[cfg(any(unix, test))]
fn alerts_from(delta: Option<&str>) -> Vec<String> {
    let mut ips = Vec::new();
    for ip in delta.unwrap_or_default().lines().filter_map(extract_accepted_root_ssh_ip) {
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}

#[cfg(any(unix, test))]
#[derive(Debug, Default)]
pub struct SshLogTracker {
    // Absent until the baseline has been sampled, even for an empty file.
    file: Option<(String, u64, u64)>,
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

        let previous = self.file.replace((path_key.to_owned(), file_id, file_len));
        (ssh_failed, alerts_from(previous.and(delta_text)))
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn process_journal_output(&mut self, text: &str, now: u64) -> (u64, Vec<String>) {
        if let Some(cursor) = text.lines().last().and_then(|line| line.strip_prefix("-- cursor: ")) {
            self.journal_cursor = Some(cursor.to_owned());
        }
        let alerts = alerts_from(self.journal_since.map(|_| text));
        self.journal_since.get_or_insert(now);
        (count_ssh_failed_lines(text), alerts)
    }

    #[cfg(target_os = "linux")]
    async fn sample_journal(&mut self) -> Option<(u64, Vec<String>)> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        let previous = self.journal_since.unwrap_or(now).min(now);
        let mut cmd = tokio::process::Command::new("journalctl");
        cmd.args([
            "--no-pager",
            "--show-cursor",
            "-o",
            "short",
            "-n",
            "2000",
            "-t",
            "sshd",
            "-t",
            "sshd-session",
        ]);
        cmd.arg(match &self.journal_cursor {
            Some(cursor) => format!("--after-cursor={cursor}"),
            None => format!("--since=@{previous}"),
        });
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await.ok()?.ok()?;
        let readable = out.status.success()
            && !String::from_utf8_lossy(&out.stderr).contains("not seeing messages");
        readable.then_some(())?;
        let text = String::from_utf8_lossy(&out.stdout);
        Some(self.process_journal_output(&text, now))
    }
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
pub fn parse_pve_vmlist_in(fs_root: &Path, vmlist_json: &str, local_node: Option<&str>) -> Option<PveInfo> {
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

    let mut counts = PveInfo { lxc_running: 0, lxc_total: 0, qemu_running: 0, qemu_total: 0 };
    let guests = GuestActivity::at(fs_root);
    let local = ids.iter().filter(|(id, guest)| {
        let host = guest.get("node").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty());
        numeric_id(id) && filter_node.zip(host).is_none_or(|(node, owner)| owner.eq_ignore_ascii_case(node))
    });
    for (id, guest) in local {
        let (total, running, active) = match guest.get("type").and_then(serde_json::Value::as_str) {
            Some("qemu") => (&mut counts.qemu_total, &mut counts.qemu_running, guests.qemu(id)),
            Some("lxc" | "openvz") => (&mut counts.lxc_total, &mut counts.lxc_running, guests.lxc(id)),
            _ => continue,
        };
        *total = total.saturating_add(1);
        *running = running.saturating_add(u32::from(active));
    }
    Some(counts)
}

#[cfg(any(target_os = "linux", test))]
fn numeric_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

// A PVE snapshot shares the same proc and cgroup roots across all guests.
// A present but unreadable marker remains positive evidence for unprivileged agents.
#[cfg(any(target_os = "linux", test))]
struct GuestActivity {
    pid_dirs: [PathBuf; 2],
    proc: Option<PathBuf>,
    cgroups: PathBuf,
    veinfo: PathBuf,
    openvz: std::cell::OnceCell<String>,
}

#[cfg(any(target_os = "linux", test))]
impl GuestActivity {
    fn at(root: &Path) -> Self {
        let proc = root.join("proc");
        GuestActivity {
            pid_dirs: ["run/qemu-server", "var/run/qemu-server"].map(|dir| root.join(dir)),
            veinfo: proc.join("vz/veinfo"),
            openvz: std::cell::OnceCell::new(),
            proc: proc.is_dir().then_some(proc),
            cgroups: root.join("sys/fs/cgroup"),
        }
    }

    fn qemu(&self, id: &str) -> bool {
        let filename = format!("{id}.pid");
        self.pid_dirs.iter().any(|dir| {
            let marker = dir.join(&filename);
            marker.exists()
                && self.proc.as_ref().is_none_or(|proc| {
                    fs::read_to_string(marker).map_or(true, |text| {
                        let pid = text.trim();
                        !numeric_id(pid) || proc.join(pid).exists()
                    })
                })
        })
    }

    fn lxc(&self, id: &str) -> bool {
        let populated = ["lxc/", "lxc.payload.", "memory/lxc/"].into_iter().any(|prefix| {
            let dir = self.cgroups.join(format!("{prefix}{id}"));
            let list = dir.join("cgroup.procs");
            dir.is_dir() && (!list.exists() || fs::read_to_string(list).map_or(true, |t| !t.trim().is_empty()))
        });
        let veinfo = self.openvz.get_or_init(|| fs::read_to_string(&self.veinfo).unwrap_or_default());
        populated || veinfo.lines().any(|line| line.split_ascii_whitespace().next() == Some(id))
    }
}

// ---- 3. UPS Telemetry: NUT (`127.0.0.1:3493`) & `apcupsd.status` ----

async fn collect_ups() -> Option<UpsInfo> {
    query_nut_ups(NUT_ADDR).await.or_else(|| {
        APCUPSD_PATHS.iter().find_map(|path| parse_apcupsd_status(&fs::read_to_string(path).ok()?))
    })
}

async fn query_nut_ups(addr: &str) -> Option<UpsInfo> {
    let fut = async {
        let mut stream = TcpStream::connect(addr).await.ok()?;
        let list = nut_command(&mut stream, "LIST UPS\n", "END LIST UPS", 8192).await?;
        let name = parse_nut_ups_list(&list)?;
        let request = format!("LIST VAR {name}\nLOGOUT\n");
        let variables = nut_command(&mut stream, &request, "END LIST VAR", 16384).await?;
        parse_nut_vars(&variables)
    };
    tokio::time::timeout(NUT_TIMEOUT, fut).await.ok().flatten()
}

async fn nut_command(stream: &mut TcpStream, command: &str, end: &str, cap: usize) -> Option<String> {
    stream.write_all(command.as_bytes()).await.ok()?;
    stream.flush().await.ok()?;
    let mut reply = Vec::with_capacity(1024);
    let mut block = [0; 1024];
    let mut input = stream.take(cap as u64);
    'read: while let Ok(size @ 1..) = input.read(&mut block).await {
        reply.extend_from_slice(&block[..size]);
        let complete = std::str::from_utf8(&reply)
            .is_ok_and(|text| text.lines().any(|line| line.starts_with(end) || line.starts_with("ERR ")));
        if complete {
            break 'read;
        }
    }
    (!reply.is_empty()).then(|| String::from_utf8_lossy(&reply).into_owned())
}

/// Extracts the first valid UPS identifier from NUT `LIST UPS` output.
pub fn parse_nut_ups_list(text: &str) -> Option<String> {
    text.lines().find_map(|row| {
        let id = row.strip_prefix("UPS ")?.split_ascii_whitespace().next()?;
        let safe = id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
        safe.then(|| id.to_owned())
    })
}

#[derive(Debug, Default)]
struct UpsSample<'a> {
    status: Option<&'a str>,
    charge: Option<f64>,
    load: Option<f64>,
    seconds: Option<f64>,
    watts: Option<f64>,
    nominal: Option<f64>,
}

#[derive(Clone, Copy)]
enum UpsSource {
    Nut,
    Apc,
}

impl UpsSource {
    fn reading(self, key: &str, text: &str) -> Option<f64> {
        let mut words = text.split_ascii_whitespace();
        let raw = match self {
            Self::Nut => text,
            Self::Apc => words.next()?,
        };
        let value = raw.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)?;
        let minutes = matches!(self, Self::Apc)
            && key == "TIMELEFT"
            && !words.next().is_some_and(|unit| unit.starts_with(['s', 'S']));
        Some(if minutes { value * 60.0 } else { value })
    }
}

impl UpsSample<'_> {
    fn parse<'a>(rows: impl Iterator<Item = (&'a str, &'a str)>, source: UpsSource) -> Option<UpsInfo> {
        use UpsSource::{Apc, Nut};
        let mut sample = UpsSample::default();
        for (key, text) in rows {
            let field = (source, key);
            if matches!(field, (Nut, "ups.status") | (Apc, "STATUS")) {
                sample.status = (!text.is_empty()).then_some(text).or(sample.status);
            } else if let Some(v) = source.reading(key, text) {
                match field {
                    (Nut, "battery.charge") | (Apc, "BCHARGE") => sample.charge = Some(v),
                    (Nut, "ups.load") | (Apc, "LOADPCT") => sample.load = Some(v),
                    (Nut, "battery.runtime") | (Apc, "TIMELEFT") => sample.seconds = Some(v),
                    (Nut, "ups.realpower") | (Apc, "OUTPUTPOWER" | "REALPOWER" | "LOADW") => {
                        sample.watts = Some(v)
                    }
                    (Nut, "ups.power") if sample.watts.is_none() => sample.watts = Some(v),
                    (Nut, "ups.realpower.nominal") | (Apc, "NOMPOWER") if v > 0.0 => sample.nominal = Some(v),
                    _ => (),
                }
            }
        }
        sample.finish()
    }

    fn finish(self) -> Option<UpsInfo> {
        let percent = |v: f64| v.min(100.0).round() as u8;
        // Calculate power before rounding the displayed load percentage.
        let watts = self.watts.or_else(|| Some(self.nominal? * self.load?.min(100.0) / 100.0));
        Some(UpsInfo {
            status: self.status?.to_owned(),
            charge_pct: self.charge.map(percent),
            load_pct: self.load.map(percent),
            runtime_secs: self.seconds.map(|s| s.round() as u64),
            power_w: watts.map(|w| w.round() as u32),
        })
    }
}

/// Parses NUT `LIST VAR <ups>` lines into [`UpsInfo`].
pub fn parse_nut_vars(text: &str) -> Option<UpsInfo> {
    let vars = text.lines().filter_map(|line| {
        let row = line.strip_prefix("VAR ")?.trim_start();
        let (_, fields) = row.split_once(char::is_whitespace)?;
        let (key, raw) = fields.trim_start().split_once(char::is_whitespace)?;
        Some((key, raw.trim().trim_matches('"').trim()))
    });
    UpsSample::parse(vars, UpsSource::Nut)
}

/// apcupsd reports minutes by default, unlike NUT's seconds.
pub fn parse_apcupsd_status(text: &str) -> Option<UpsInfo> {
    let vars = text.lines().filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        Some((key.trim(), value.trim()))
    });
    UpsSample::parse(vars, UpsSource::Apc)
}

// ---- 4. ZFS Pool Health & Capacity (`Vec<ZfsPool>`) ----

/// Parses `zpool list -Hp -o name,size,alloc,health` output into sorted [`ZfsPool`] entries.
#[cfg(any(unix, test))]
pub fn parse_zpool_list(stdout: &str) -> Vec<ZfsPool> {
    sorted_pools(stdout.lines().filter_map(|line| {
        let mut cols = line.split_ascii_whitespace();
        let name = cols.next()?;
        let size = cols.next()?.parse::<u64>().ok().filter(|&n| n > 0)?;
        let alloc = cols.next()?.parse().ok()?;
        let health = cols.next()?;
        Some(ZfsPool { name: name.to_owned(), size, alloc, health: health.to_owned() })
    }))
}

#[cfg(any(unix, test))]
fn sorted_pools(rows: impl Iterator<Item = ZfsPool>) -> Vec<ZfsPool> {
    let mut pools: Vec<_> = rows.collect();
    pools.sort_by(|a, b| a.name.cmp(&b.name));
    pools
}

#[cfg(any(unix, test))]
fn pool_state(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join("state")).ok()?;
    let state = text.trim();
    (!state.is_empty()).then(|| state.to_owned())
}

/// Scans `/proc/spl/kstat/zfs/<pool>/state` directories and pairs them with `(pool, size, alloc)` capacities.
#[cfg(any(unix, test))]
pub fn parse_kstat_zfs_pools(kstat_zfs_dir: &Path, mount_caps: &ZfsUsage<'_>) -> Vec<ZfsPool> {
    let dirs = fs::read_dir(kstat_zfs_dir).into_iter().flatten().flatten();
    sorted_pools(dirs.filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let health = pool_state(&entry.path())?;
        let (size, alloc) = mount_caps.capacity(&name);
        Some(ZfsPool { name, size, alloc, health })
    }))
}

#[cfg(target_family = "unix")]
mod host {
    #[cfg(target_os = "linux")]
    use super::collect_pve_host;
    use super::{
        collect_ups, fs, parse_kstat_zfs_pools, parse_zpool_list, pool_state, DeviceSample, Duration,
        HomelabState, Path, SshEvent, SshLogTracker, ZfsPool, ZfsUsage,
    };
    use std::{
        io::{Read, Seek, SeekFrom},
        os::unix::fs::MetadataExt,
    };

    const SSH_TAIL_BYTES: u64 = 64 * 1024;
    const MAX_SSH_ALERT_QUEUE: usize = 128;

    impl HomelabState {
        pub(super) fn enqueue(&mut self, alerts: Vec<String>) {
            use base64::Engine as _;
            use ring::rand::{SecureRandom, SystemRandom};
            let before = self.ssh_alert_queue.len();
            'alerts: for ip in alerts {
                if self.ssh_alert_queue.len() >= MAX_SSH_ALERT_QUEUE {
                    eprintln!("SSH audit event queue is full");
                    break 'alerts;
                }
                let mut bytes = [0; 16];
                if SystemRandom::new().fill(&mut bytes).is_ok() {
                    let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
                    self.ssh_alert_queue.push_back(SshEvent { id, ip });
                }
            }
            if self.ssh_alert_queue.len() != before {
                self.persist();
            }
        }
    }

    // Keep the timestamp paired with the last nonempty command result. Live
    // health overlays are written to the outgoing copy, never to the cache.
    pub(super) struct Devices {
        snapshot: Option<(tokio::time::Instant, Vec<ZfsPool>)>,
    }

    impl Devices {
        pub(super) fn new() -> Self {
            Self { snapshot: None }
        }

        pub(super) async fn sample(&mut self) -> DeviceSample {
            #[cfg(target_os = "linux")]
            let pve = collect_pve_host();
            #[cfg(not(target_os = "linux"))]
            let pve = None;
            (pve, collect_ups().await, self.collect_zfs().await)
        }

        async fn collect_zfs(&mut self) -> Vec<ZfsPool> {
            const CACHE_TTL: Duration = Duration::from_secs(300);
            let kstat = Path::new("/proc/spl/kstat/zfs");
            let device = Path::new("/dev/zfs").exists();
            let live = kstat.is_dir();
            if !device && !live {
                return Vec::new();
            }
            if device && self.snapshot.as_ref().is_none_or(|(at, _)| at.elapsed() >= CACHE_TTL) {
                if let Some(pools) = query_zpool_list().await {
                    self.snapshot = Some((tokio::time::Instant::now(), pools));
                }
            }
            match &self.snapshot {
                Some((_, cached)) => {
                    let refresh = |pool: &ZfsPool| {
                        let health = live.then(|| pool_state(&kstat.join(&pool.name))).flatten();
                        ZfsPool {
                            health: health.unwrap_or_else(|| pool.health.clone()),
                            name: pool.name.clone(),
                            ..*pool
                        }
                    };
                    cached.iter().map(refresh).collect()
                }
                None if live => {
                    let table = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
                    parse_kstat_zfs_pools(kstat, &ZfsUsage::from_mounts(&table))
                }
                None => Vec::new(),
            }
        }
    }

    impl SshLogTracker {
        pub(super) async fn sample_host(&mut self) -> (Option<u64>, Vec<String>, &'static str) {
            let btmp_bytes = fs::metadata("/var/log/btmp").ok().map(|m| m.len());

            for candidate in ["/var/log/auth.log", "/var/log/secure"] {
                let Some((ino, len, tail_start, tail_text)) = tail(candidate) else { continue };

                let delta_text = self.file.as_ref().and_then(|(path, id, size)| {
                    if path != candidate || *id != ino || len < *size {
                        return read_file_range(candidate, 0..len.min(SSH_TAIL_BYTES), false);
                    }
                    let from = (*size).max(tail_start);
                    (len > *size).then_some(())?;
                    read_file_range(candidate, from..len, from > *size)
                });

                let (failed, alerts) =
                    self.process_log_state(candidate, ino, len, &tail_text, delta_text.as_deref(), btmp_bytes);
                return (failed, alerts, "file");
            }

            #[cfg(target_os = "linux")]
            if let Some((failed, alerts)) = self.sample_journal().await {
                return (Some(failed), alerts, "journal");
            }
            let (failed, _) = self.process_log_state("", 0, 0, "", None, btmp_bytes);
            (failed, Vec::new(), "unavailable")
        }

    }

    fn tail(candidate: &str) -> Option<(u64, u64, u64, String)> {
        let meta = fs::metadata(candidate).ok()?;
        let size = meta.len();
        let start = size.saturating_sub(SSH_TAIL_BYTES);
        let text = read_file_range(candidate, start..start.saturating_add(SSH_TAIL_BYTES), start != 0)?;
        Some((meta.ino(), size, start, text))
    }

    fn read_file_range(source: &str, range: std::ops::Range<u64>, skip_first_partial_line: bool) -> Option<String> {
        let offset = range.start;
        let max_bytes = range.end.saturating_sub(offset);
        if max_bytes == 0 {
            return Some(String::new());
        }
        let mut file = fs::File::open(source).ok()?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset)).ok()?;
        }
        let cap = usize::try_from(max_bytes.min(65_536)).unwrap_or(65_536);
        let mut buf = Vec::with_capacity(cap.min(8192));
        file.take(max_bytes).read_to_end(&mut buf).ok()?;
        let slice = match skip_first_partial_line {
            true => buf.splitn(2, |&c| c == b'\n').nth(1).unwrap_or_default(),
            false => &buf[..],
        };
        Some(String::from_utf8_lossy(slice).into_owned())
    }

    async fn query_zpool_list() -> Option<Vec<ZfsPool>> {
        const ZPOOL_CMD_TIMEOUT: Duration = Duration::from_secs(2);
        let args = ["list", "-Hp", "-o", "name,size,alloc,health"];
        let out = crate::inspect::output("zpool", &args, ZPOOL_CMD_TIMEOUT).await?;
        out.status.success().then_some(())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let pools = parse_zpool_list(&text);
        (!pools.is_empty()).then_some(pools)
    }
}

scenarios! {
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    shared {
        fn wire(value: &impl Serialize, expected: &str) {
            assert_eq!(serde_json::to_string(value).unwrap(), expected, "wire keys must stay in strict ASCII order");
        }
    }

    @check {
        reconnect_does_not_republish_device_readings_from_the_previous_session {
            let shared = new_shared_homelab(None);
            {
                let mut state = shared.lock().unwrap();
                state.report.ups = Some(UpsInfo {
                    status: "OB".into(), charge_pct: Some(9), load_pct: None, power_w: None, runtime_secs: None,
                });
                state.report.zfs = crate::collect::shared(vec![ZfsPool {
                    alloc: 1, size: 2, name: "tank".into(), health: "FAULTED".into(),
                }]);
                state.ssh_alert_queue.push_back(SshEvent { id: "pending".into(), ip: "192.0.2.5".into() });
            }
            prepare_report(&shared, false, true, false);
            assert_eq!(take_snapshot(&shared).ups.unwrap().status, "OB");
            prepare_report(&shared, false, true, true);
            let waiting = take_snapshot(&shared);
            assert!(waiting.ups.is_none() && waiting.zfs.is_none());
            assert_eq!(pending_ssh_event(&shared).unwrap().id, "pending");
        }

        ssh_audit_counts_btmp_and_auth_log_while_ignoring_startup_historical_root_logins {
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

        ssh_journal_short_output_parses_failures_cursor_and_deduplicates_root_alerts {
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

        ups_readings_prefer_valid_direct_power_and_preserve_fractional_load {
            let nut = parse_nut_vars(
                "VAR a ups.status OL\nVAR a ups.power 99\nVAR a ups.realpower 42.6\n\
             VAR a ups.realpower NaN\nVAR a ups.power 16",
            )
            .ok_or_else(|| anyhow::anyhow!("NUT fixture yielded no UPS readings"))?;
            assert_eq!(nut.power_w, Some(43));
            let apc = parse_apcupsd_status(
                "STATUS: ON BATT\nTIMELEFT: 23 Sec\nLOADPCT: 12.45 %\nNOMPOWER: 1000 W\nLOADW: -1",
            )
            .ok_or_else(|| anyhow::anyhow!("APC fixture yielded no UPS readings"))?;
            assert_eq!((apc.runtime_secs, apc.load_pct, apc.power_w), (Some(23), Some(12), Some(125)));
        }
    }

    @task {
        nut_tcp_protocol_and_apcupsd_parsers_extract_ups_telemetry {
            let (listener, endpoint) = crate::spec_tests::loopback().await;
            let addr = endpoint.to_string();
            let server = async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut req = [0u8; 256];
                    let _ = sock.read(&mut req).await;
                    let _ =
                        sock.write_all(b"BEGIN LIST UPS\nUPS rack_ups \"APC Smart-UPS\"\nEND LIST UPS\n").await;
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
            };
            tokio::spawn(server);

            let nut_info = query_nut_ups(&addr).await.unwrap();
            let verify = |info: &UpsInfo, charge, load, power, runtime, status: &str| {
                let expected = UpsInfo {
                    charge_pct: Some(charge),
                    load_pct: Some(load),
                    power_w: Some(power),
                    runtime_secs: Some(runtime),
                    status: status.into(),
                };
                assert_eq!(*info, expected);
            };
            verify(&nut_info, 100, 18, 90, 2400, "OL");
            wire(&nut_info, r#"{"charge_pct":100,"load_pct":18,"power_w":90,"runtime_secs":2400,"status":"OL"}"#);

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
            verify(&apc_info, 99, 20, 120, 2130, "ONLINE");
        }
    }

    @check(tmp = crate::scratch::TempDir::new("pve")) {
        pve_vmlist_parser_counts_running_and_stopped_lxc_and_qemu_guests {
            let root = &tmp.0;
            tmp.write("run/qemu-server/100.pid", "4321\n");

            tmp.write("sys/fs/cgroup/lxc/200/cgroup.procs", "8765\n");
            // LXC 201 has empty `cgroup.procs` -> stopped.
            tmp.write("sys/fs/cgroup/lxc/201/cgroup.procs", "\n");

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
            assert_eq!(info, PveInfo { lxc_running: 1, lxc_total: 2, qemu_running: 1, qemu_total: 2 });

            fs::create_dir_all(root.join("proc")).unwrap();
            let guests = GuestActivity::at(root);
            assert!(!guests.qemu("100"), "stale PID file");
            tmp.write("var/run/qemu-server/100.pid", "222");
            fs::create_dir_all(root.join("proc/222")).unwrap();
            assert!(guests.qemu("100"), "live secondary PID file");
            tmp.write("proc/vz/veinfo", " 201 7 0");
            assert!(guests.lxc("201"), "empty cgroup with active OpenVZ fallback");

            wire(&info, r#"{"lxc_running":1,"lxc_total":2,"qemu_running":1,"qemu_total":2}"#);
        }
    }

    @check(tmp = crate::scratch::TempDir::new("zfs-kstat")) {
        zfs_zpool_list_and_kstat_directory_parsers_sort_and_format_alphabetically {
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

            wire(&pools[1], r#"{"alloc":1099511627776,"health":"ONLINE","name":"tank","size":4398046511104}"#);

            let kstat = &tmp.0;
            tmp.write("arcstats", "header\n");
            tmp.write("rpool/state", "ONLINE\n");
            let mut usage = ZfsUsage::default();
            usage.record("rpool/data", "/data", |_| Some((250, 750)));
            assert_eq!(usage.capacity("absent"), (0, 0));
            let kstat_pools = parse_kstat_zfs_pools(kstat, &usage);
            let expected = vec![ZfsPool { alloc: 250, health: "ONLINE".into(), name: "rpool".into(), size: 1000 }];
            assert_eq!(kstat_pools, expected);
        }
    }

    @check(dir = crate::scratch::TempDir::new("ssh-events")) {
        ssh_event_remains_durable_until_matching_acknowledgment {
            let shared = new_shared_homelab(Some(&dir.0));
            {
                let mut g = shared.lock().unwrap();
                g.report.ssh_failed = Some(14);
                g.ssh_alert_queue.push_back(SshEvent { id: "fixture".into(), ip: "203.0.113.44".into() });
                assert!(g.persist());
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
}
