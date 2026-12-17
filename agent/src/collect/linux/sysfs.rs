//! Low-overhead `/proc` and `/sys` readers and parsers for Linux hosts.

use std::{
    collections::HashMap, fs, io::Read,
    net::{IpAddr, Ipv6Addr}, path::{Path, PathBuf},
};

use super::{
    super::{hw_parsers::{self, children}, is_public, lends_address, volumes::iter_mount_entries, Addresses, CpuSample},
    arm_cpus::decode_arm_cpu,
};

pub(super) const READ_BUF_CAP: usize = 8192;
pub(super) const SYS_NET: &str = "/sys/class/net";
pub(super) const SYS_BLOCK: &str = "/sys/class/block";
pub(super) const SYS_BTRFS: &str = "/sys/fs/btrfs";
pub(super) const SYS_THERMAL: &str = "/sys/class/thermal";
pub(super) const SYS_HWMON: &str = "/sys/class/hwmon";

const IGNORED_BLOCK_PREFIXES: &[&str] = &["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"];
const TUNNEL_IFACE_TYPES: &[&str] = &["65534", "768", "769", "776", "778", "823"];
const STACKED_NAME_PREFIXES: &[&str] = &["bond", "br", "vlan", "vmbr", "pppoe-"];

pub(in crate::collect) fn read_into(path: impl AsRef<Path>, out: &mut String) -> Option<&str> {
    out.clear();
    fs::File::open(path).ok()?.read_to_string(out).ok()?;
    Some(out)
}

pub(in crate::collect) fn read_small_str(path: impl AsRef<Path>, scratch: &mut [u8]) -> Option<&str> {
    let mut fh = fs::File::open(path).ok()?;
    let count = fh.read(scratch).ok()?;
    std::str::from_utf8(&scratch[..count]).ok()
}

pub(in crate::collect) use hw_parsers::read_trimmed as read_trim;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MemSnapshot {
    total_bytes: u64,
    available: u64,
    arc_credit: u64,
    page_cache: u64,
    pub(super) swap: (u64, u64),
}

// Small proc files are single reads. Missing or malformed fields default
// individually, so a bad column never shifts the remaining measurements.
fn proc_numbers<T: Default + std::str::FromStr, const N: usize>(path: &str) -> [T; N] {
    let mut scratch = [0; 128];
    let text = read_small_str(path, &mut scratch).unwrap_or_default();
    let mut columns = text.split_ascii_whitespace();
    std::array::from_fn(|_| columns.next().and_then(|value| value.parse().ok()).unwrap_or_default())
}

pub(super) fn read_loadavg() -> [f32; 3] {
    proc_numbers("/proc/loadavg")
}

pub(super) fn read_uptime_secs() -> u64 {
    let [seconds]: [f64; 1] = proc_numbers("/proc/uptime");
    seconds as u64
}

pub(super) fn parse_meminfo(content: &str) -> MemSnapshot {
    let [mut total, mut free, mut buffers, mut cached] = [0u64; 4];
    let [mut slab, mut shared, mut swap, mut swap_free] = [0u64; 4];
    let mut estimate = None;
    for (key, tail) in content.lines().filter_map(|row| row.split_once(':')) {
        // Parse only the counters we publish; keep the last good value.
        let read = || {
            let kib = tail.split_ascii_whitespace().next()?.parse::<u64>().ok()?;
            Some(kib.saturating_mul(1024))
        };
        let update = |slot: &mut u64| *slot = read().unwrap_or(*slot);
        let label = key;
        match label {
            "MemTotal" => update(&mut total),
            "MemFree" => update(&mut free),
            "Buffers" => update(&mut buffers),
            "Cached" => update(&mut cached),
            "SReclaimable" => update(&mut slab),
            "Shmem" => update(&mut shared),
            "SwapTotal" => update(&mut swap),
            "SwapFree" => update(&mut swap_free),
            "MemAvailable" => estimate = read().or(estimate),
            _ => (),
        }
    }
    let file = buffers.saturating_add(cached);
    let fallback = free.saturating_add(file);
    let candidate = estimate.unwrap_or(fallback);
    let available = if candidate > total { free } else { candidate };
    // Fallback and free never exceed this pool. Only a valid kernel estimate
    // can contribute a credit that offsets an already-counted part of ARC.
    MemSnapshot {
        total_bytes: total,
        available,
        arc_credit: available.saturating_sub(fallback.saturating_add(slab)),
        page_cache: file.saturating_add(slab).saturating_sub(shared),
        swap: (swap, swap.saturating_sub(swap_free)),
    }
}

pub(super) fn parse_zfs_arc_shrinkable(content: &str) -> u64 {
    let (mut cur_size, mut min_floor) = (0u64, 0u64);
    for field in hw_parsers::stat_fields::<1>(content) {
        match field {
            ("size", Some(bytes)) => cur_size = bytes,
            ("c_min", Some(bytes)) => min_floor = bytes,
            _ => (),
        }
    }
    cur_size.saturating_sub(min_floor)
}

impl MemSnapshot {
    pub(super) fn usage(&self, arc: u64) -> RamUsage {
        let held = self.total_bytes.saturating_sub(self.available);
        let used = held.saturating_sub(arc.saturating_sub(self.arc_credit));
        let cached = self.page_cache.saturating_add(arc).min(self.total_bytes - used);
        (self.total_bytes, used, cached)
    }
}

pub(super) enum ResourceScope {
    Host,
    Container,
}

impl ResourceScope {
    pub(super) fn cores(&self, physical: u32, buf: &mut String) -> u32 {
        match *self {
            Self::Host => physical,
            Self::Container => locate_cgroup_dir()
                .and_then(|dir| read_into(dir.join("cpu.max"), buf))
                .map_or(physical, |raw| parse_cgroup_cpu_quota(raw, physical)),
        }
    }

    pub(super) fn memory(&self, mem: MemSnapshot, buf: &mut String) -> RamUsage {
        if matches!(self, Self::Host) {
            let arc = read_into("/proc/spl/kstat/zfs/arcstats", buf).map_or(0, parse_zfs_arc_shrinkable);
            return mem.usage(arc);
        }
        // Re-resolve the group on each sample. An unlimited container should
        // pay for neither the usage read nor the larger memory.stat read.
        let host = mem.usage(0);
        let Some(dir) = locate_cgroup_dir() else { return host };
        let mut max = [0; 64];
        let limit = read_small_str(dir.join("memory.max"), &mut max).unwrap_or_default();
        let mut current = [0; 64];
        apply_cgroup_memory(host, limit, || cgroup_sample(&dir, &mut current, buf).unwrap_or_default())
    }
}

// Share v2 reads between the host and container inventory. Only a missing
// "current" permits the inventory reader to fall back to cgroup v1.
pub(in crate::collect) fn cgroup_sample<'a>(
    dir: &Path, scratch: &'a mut [u8], buf: &'a mut String,
) -> Option<(&'a str, &'a str)> {
    let current = read_small_str(dir.join("memory.current"), scratch)?;
    let stat = read_into(dir.join("memory.stat"), buf).unwrap_or_default();
    Some((current, stat))
}

fn locate_cgroup_dir() -> Option<PathBuf> {
    let base = Path::new("/sys/fs/cgroup");
    if base.join("memory.max").exists() || base.join("cpu.max").exists() {
        return Some(base.to_path_buf());
    }
    let mut scratch = [0u8; 256];
    let text = read_small_str("/proc/self/cgroup", &mut scratch)?;
    let rows = text.lines().filter_map(|row| row.strip_prefix("0::/").map(str::trim));
    rows.filter(|p| !p.is_empty() && !p.ends_with("rustprobe-agent.service"))
        .map(|p| base.join(p))
        .find(|dir| dir.exists())
}

type RamUsage = (u64, u64, u64);

pub(super) fn apply_cgroup_memory<'a>(
    host: RamUsage, max_raw: &str, sample: impl FnOnce() -> (&'a str, &'a str),
) -> RamUsage {
    let limit = max_raw.trim().parse::<u64>().ok().filter(|cap| (1..host.0).contains(cap));
    let Some(cap) = limit else { return host };
    let (usage, cache) = hw_parsers::working_set(sample()).unwrap_or((host.1, host.2));
    let used = usage.min(cap);
    (cap, used, cache.min(cap - used))
}

pub(super) fn parse_cgroup_cpu_quota(raw: &str, host_cores: u32) -> u32 {
    let mut cols = raw.split_ascii_whitespace();
    // A missing or malformed period defaults to 100 ms. Explicit zero
    // and non-numeric quotas (including "max") leave the host limit intact.
    let mut number = || cols.next()?.parse::<u64>().ok();
    match (number(), number().unwrap_or(100_000)) {
        (Some(quota @ 1..), period @ 1..) => quota.div_ceil(period).min(u64::from(host_cores.max(1))) as u32,
        _ => host_cores,
    }
}

pub(super) fn read_cpu_counters() -> Option<CpuSample> {
    let mut scratch = [0u8; 512];
    parse_cpu_line(read_small_str("/proc/stat", &mut scratch)?)
}

pub(super) fn parse_cpu_line(content: &str) -> Option<CpuSample> {
    let tail = content.lines().next()?.strip_prefix("cpu ")?;
    // Guest ticks are already included in user and nice. Only the first
    // five fields are required; missing steal must stay distinct from zero.
    let mut fields = tail.split_ascii_whitespace().map(str::parse::<u64>);
    let mut ticks = [0; 5];
    for value in &mut ticks {
        *value = fields.next()?.ok()?;
    }
    let [_, _, _, idle, wait] = ticks;
    let irq = fields.by_ref().take(2).sum::<Result<u64, _>>().ok()?;
    let stolen = fields.next().transpose().ok()?;
    let total = ticks.into_iter().sum::<u64>() + irq + stolen.unwrap_or_default();
    Some(CpuSample { total, idle: idle.saturating_add(wait), wait: Some(wait), stolen })
}

pub(super) fn collect_host_addresses() -> (String, String) {
    let inet6 = fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
    let transient = parse_transient_v6(&inet6);
    Addresses::discover(&transient, |name, ip, _| is_reportable_addr(Path::new(SYS_NET), name, ip)).finish()
}

// The shared discovery pass already discarded down and link-local addresses.
pub(super) fn is_reportable_addr(sys_net: &Path, iface: &str, addr: IpAddr) -> bool {
    let dir = sys_net.join(iface);
    let bridge = dir.join("brif");
    let has_port = || children(&bridge).any(|e| sys_net.join(e.file_name()).join("device").exists());
    let usable = || {
        // An absent sysfs entry has no type information: keep the OS address.
        let mut bytes = [0; 32];
        dir.join("device").exists()
            || (iface.starts_with("wg") && addr.is_ipv6() && is_public(addr))
            || read_small_str(dir.join("type"), &mut bytes).map(str::trim) != Some("65534")
    };
    lends_address(iface, addr) && !dir.join("tun_flags").exists() && (!bridge.exists() || has_port()) && usable()
}

pub(super) fn parse_transient_v6(table: &str) -> Vec<Ipv6Addr> {
    const TEMP_MASK: u8 = 0x01 | 0x08 | 0x20 | 0x40;
    let parse_row = |row: &str| {
        let mut cols = row.split_ascii_whitespace();
        let raw_ip = u128::from_str_radix(cols.next()?, 16).ok()?;
        let flags = u8::from_str_radix(cols.nth(3)?, 16).ok()?;
        (flags & TEMP_MASK != 0).then(|| Ipv6Addr::from(raw_ip))
    };
    table.lines().filter_map(parse_row).collect()
}

// Select the two counters by zero-based column, without allocating or
// treating a missing column as a zero during a partial proc read.
fn counters<'a>(
    iface: &'a str, mut cols: std::str::SplitAsciiWhitespace<'_>, first: usize, second: usize,
) -> Option<(&'a str, u64, u64)> {
    let a = cols.nth(first)?.parse().ok()?;
    let b = cols.nth(second - first - 1)?.parse().ok()?;
    Some((iface, a, b))
}

pub(super) fn iter_net_dev(table: &str) -> impl Iterator<Item = (&str, u64, u64)> {
    table.lines().skip(2).filter_map(|line| {
        let (interface, data) = line.split_once(':')?;
        counters(interface.trim(), data.split_ascii_whitespace(), 0, 8)
    })
}

pub(super) fn is_stacked_iface(iface: &str) -> bool {
    iface.contains('.') || STACKED_NAME_PREFIXES.iter().any(|pfx| iface.starts_with(pfx))
}

// Interface names can be recycled (ifindex changes); block devices keep the
// existing name-based cache. Neither cache grows without bound under churn.
fn classify<K: Copy + Eq>(
    memo: &mut HashMap<String, (K, bool)>,
    name: &str,
    generation: K,
    inspect: impl FnOnce() -> bool,
) -> bool {
    if let Some((_, hit)) = memo.get(name).filter(|(key, _)| *key == generation) {
        return *hit;
    }
    let answer = inspect();
    if memo.len() >= 256 {
        memo.clear();
    }
    memo.insert(name.to_owned(), (generation, answer));
    answer
}

pub(super) fn is_counted_elsewhere_cached(
    sys_net: &Path,
    iface: &str,
    cache: &mut HashMap<String, (u32, bool)>,
) -> bool {
    let mut scratch = [0u8; 32];
    let index = read_small_str(sys_net.join(iface).join("ifindex"), &mut scratch)
        .and_then(|s| s.trim().parse().ok());
    let inspect = || is_counted_elsewhere(sys_net, iface);
    match index {
        Some(id) => classify(cache, iface, id, inspect),
        None => inspect(),
    }
}

pub(super) fn is_counted_elsewhere(sys_net: &Path, iface: &str) -> bool {
    let dev = sys_net.join(iface);
    let uevent = fs::read_to_string(dev.join("uevent")).unwrap_or_default();
    let mut tunnel = false;
    for line in uevent.lines() {
        match line {
            "DEVTYPE=bridge" | "DEVTYPE=bond" => return true,
            "DEVTYPE=vxlan" | "DEVTYPE=geneve" => tunnel = true,
            _ => (),
        }
    }
    children(&dev).any(|e| e.file_name().as_encoded_bytes().starts_with(b"lower_"))
        || (!dev.join("device").exists()
            && (tunnel || dev.join("brport").exists()
                || read_trim(dev.join("type")).is_some_and(|ty| TUNNEL_IFACE_TYPES.contains(&ty.as_str()))))
}

pub(super) fn iter_diskstats(content: &str) -> impl Iterator<Item = (&str, u64, u64)> {
    content.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        counters(fields.nth(2)?, fields, 2, 6)
    })
}

pub(super) fn is_physical_disk(
    sys_block: &Path,
    dev_name: &str,
    cache: &mut HashMap<String, ((), bool)>,
) -> bool {
    !IGNORED_BLOCK_PREFIXES.iter().any(|pfx| dev_name.starts_with(pfx))
        && classify(cache, dev_name, (), || {
            let dir = sys_block.join(dev_name);
            !dir.join("partition").exists() && dir.join("device").exists()
        })
}

pub(super) struct TemperatureSources {
    primary: Vec<PathBuf>,
    fallback: Vec<PathBuf>,
}

impl TemperatureSources {
    pub(super) fn scan(thermal: &Path, hwmon: &Path) -> Self {
        let mut sources = Self { primary: Vec::new(), fallback: Vec::new() };
        for (base, prefix, label) in [(thermal, "thermal_zone", "type"), (hwmon, "hwmon", "name")] {
            let dirs = children(base)
                .filter(|e| e.file_name().as_encoded_bytes().starts_with(prefix.as_bytes()));
            for dir in dirs.map(|e| e.path()) {
                sources.inspect(&dir, label);
            }
        }
        sources
    }

    fn inspect(&mut self, dir: &Path, label: &str) {
        let mut buf = [0u8; 64];
        let Some(value) = read_small_str(dir.join(label), &mut buf) else { return };
        let name = value.trim().to_ascii_lowercase();
        let inputs = match name.as_str() {
            "acpitz" => &mut self.fallback,
            n if label == "type" && ["cpu", "pkg", "soc"].into_iter().any(|tag| n.contains(tag)) => &mut self.primary,
            "coretemp" | "k10temp" | "zenpower" | "zenergy" | "cpu_thermal" | "cpu-thermal"
                | "soc_thermal" | "soc-thermal" if label == "name" => &mut self.primary,
            _ => return,
        };
        match label {
            "type" => inputs.extend(Some(dir.join("temp")).filter(|path| path.exists())),
            _ => inputs.extend(children(dir).filter_map(|entry| {
                let file = entry.file_name();
                let key = file.as_encoded_bytes();
                (key.starts_with(b"temp") && key.ends_with(b"_input")).then(|| entry.path())
            })),
        }
    }

    pub(super) fn peak(&self) -> Option<f32> {
        peak_celsius(&self.primary).or_else(|| peak_celsius(&self.fallback))
    }
}

fn peak_celsius(paths: &[PathBuf]) -> Option<f32> {
    let mut scratch = [0u8; 32];
    let mut best: Option<f32> = None;
    for file in paths {
        let Some(milli) = read_small_str(file, &mut scratch).and_then(|s| s.trim().parse::<i64>().ok()) else {
            continue;
        };
        let reading = milli as f32 / 1000.0;
        if (1.0..=150.0).contains(&reading) {
            best = Some(best.map_or(reading, |prev| prev.max(reading)));
        }
    }
    best
}

pub(super) fn parse_oom_kills(vmstat: &str) -> Option<u64> {
    vmstat.lines().find_map(|row| row.strip_prefix("oom_kill ")?.trim().parse::<u64>().ok())
}

pub(super) fn parse_sockstat(v4: &str, v6: Option<&str>) -> Option<(u32, u32)> {
    // One pass per family. Keep the first valid count for each protocol.
    let read = |input: &str, labels: [&str; 3]| {
        let mut counts = [None; 3];
        for line in input.lines() {
            let Some((key, fields)) = line.split_once(':') else { continue };
            let Some(index) = labels.iter().position(|&label| key == label) else { continue };
            if counts[index].is_none() {
                let mut words = fields.split_ascii_whitespace().skip_while(|&w| w != "inuse");
                counts[index] = words.nth(1).and_then(|n| n.parse::<u32>().ok());
            }
        }
        let [tcp, udp, lite] = counts;
        (tcp, udp.unwrap_or_default().saturating_add(lite.unwrap_or_default()))
    };
    let (tcp, udp) = read(v4, ["TCP", "UDP", "UDPLITE"]);
    let (tcp6, udp6) = read(v6.unwrap_or_default(), ["TCP6", "UDP6", "UDPLITE6"]);
    Some((tcp?.saturating_add(tcp6.unwrap_or_default()), udp.saturating_add(udp6)))
}

pub(super) fn read_socket_totals() -> (u32, u32) {
    let mut b4 = [0; 1024];
    let mut b6 = [0; 1024];
    let summary = read_small_str("/proc/net/sockstat", &mut b4)
        .and_then(|v4| parse_sockstat(v4, read_small_str("/proc/net/sockstat6", &mut b6)));
    if let Some(pair) = summary {
        return pair;
    }
    let sum_tables = |paths: &[&str], skip_tw| {
        let mut total = 0u32;
        for file in paths {
            if let Some(n) = fs::File::open(file).ok().and_then(|fh| count_socket_table(fh, skip_tw).ok()) {
                total = total.saturating_add(n);
            }
        }
        total
    };
    (
        sum_tables(&["/proc/net/tcp", "/proc/net/tcp6"], true),
        sum_tables(&["/proc/net/udp", "/proc/net/udp6", "/proc/net/udplite", "/proc/net/udplite6"], false),
    )
}

pub(super) fn count_socket_table(src: impl Read, skip_time_wait: bool) -> std::io::Result<u32> {
    use std::io::{BufRead, BufReader};
    let mut table = BufReader::with_capacity(READ_BUF_CAP, src);
    table.skip_until(b'\n')?;
    let mut total = 0u32;
    let mut head = Vec::with_capacity(128);
    // Only the first four fields matter. Never buffer a full oversized row.
    'rows: loop {
        head.clear();
        if table.by_ref().take(128).read_until(b'\n', &mut head)? == 0 {
            break 'rows Ok(total);
        }
        if !head.ends_with(b"\n") {
            table.skip_until(b'\n')?;
        }
        let mut fields = head.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty());
        if fields.next().is_some() && (!skip_time_wait || fields.nth(2) != Some(b"06")) {
            total = total.saturating_add(1);
        }
    }
}

pub(super) fn count_running_procs() -> u32 {
    use rustix::fs::{self as procfs, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let entries = procfs::openat(procfs::CWD, c"/proc", flags, procfs::Mode::empty())
        .and_then(|fd| procfs::Dir::read_from(&fd));
    let Ok(dir) = entries else { return 0 };
    let count = dir.filter_map(Result::ok).filter(|item| {
        let name = item.file_name().to_bytes();
        !name.is_empty() && name.iter().all(u8::is_ascii_digit)
    }).count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

pub(super) fn read_cpu_model_and_cores(buf: &mut String) -> (String, u32) {
    let Some(info) = read_into("/proc/cpuinfo", buf) else { return ("unknown".into(), 1) };
    let mut model = None;
    let mut cores = 0u32;
    for row in info.lines() {
        cores += u32::from(row.starts_with("processor"));
        model = model.or_else(|| {
            let (key, value) = row.split_once(':')?;
            matches!(key.trim(), "model name" | "Model" | "cpu model").then(|| value.trim().to_owned())
        });
    }
    let name = model.or_else(|| decode_arm_cpu(info)).unwrap_or_else(|| "unknown".to_owned());
    (name, cores.max(1))
}

pub(super) fn read_os_pretty_name() -> String {
    let contents = fs::read_to_string("/etc/os-release").or_else(|_| fs::read_to_string("/usr/lib/os-release"));
    let label = contents.as_deref().ok()
        .and_then(|raw| raw.lines().find_map(|row| row.strip_prefix("PRETTY_NAME=")));
    label.map_or("Linux", |value| value.trim_matches(['"', '\''])).to_owned()
}

pub(super) fn detect_container(root: &Path, mounts: &str) -> Option<String> {
    let exists = |rel: &str| root.join(rel).exists();
    if exists("proc/vz") && !exists("proc/bc") {
        return Some("openvz".to_string());
    }
    if let Some(kind) = read_trim(root.join("run/systemd/container")).filter(|s| !s.is_empty()) {
        return Some(kind);
    }
    for (marker, label) in [
        (".dockerenv", "docker"),
        ("run/.containerenv", "podman"),
        ("var/run/secrets/kubernetes.io", "container"),
    ] {
        if exists(marker) {
            return Some(label.to_string());
        }
    }
    iter_mount_entries(mounts)
        .any(|(_, mp, fs)| fs == "fuse.lxcfs" && mp.starts_with("/proc/"))
        .then(|| "lxc".to_string())
}

pub(super) fn resolve_virtualization(container: Option<String>, kernel_release: &str) -> String {
    if let Some(kind) = container {
        return kind;
    }
    let lower = kernel_release.to_ascii_lowercase();
    if lower.ends_with("-microsoft") || lower.contains("microsoft-standard") || lower.contains("wsl") {
        return "wsl".to_string();
    }
    let has_xen = Path::new("/proc/xen").exists() || Path::new("/sys/hypervisor/type").exists();
    let guest = has_xen.then_some("xen").or_else(platform_guest);
    guest.unwrap_or("none").to_owned()
}

#[cfg(target_arch = "x86_64")]
use crate::collect::virtualization::cpu_label as platform_guest;

#[cfg(not(target_arch = "x86_64"))]
fn platform_guest() -> Option<&'static str> {
    let qemu_acpi = Path::new("/sys/bus/acpi/devices/QEMU0002:00");
    if qemu_acpi.exists() {
        return Option::Some("kvm");
    }
    let names = ["product_name", "sys_vendor"].map(|field| read_trim(format!("/sys/class/dmi/id/{field}")));
    crate::collect::virtualization::firmware(names)
}
