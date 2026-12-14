//! Low-overhead `/proc` and `/sys` readers and parsers for Linux hosts.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use super::super::{hw_parsers, is_public, lends_address, pick};
use super::arm_cpus::decode_arm_cpu;
use super::mounts::iter_mount_entries;

pub(super) const READ_BUF_CAP: usize = 8192;
pub(super) const SYS_NET: &str = "/sys/class/net";
pub(super) const SYS_BLOCK: &str = "/sys/class/block";
pub(super) const SYS_BTRFS: &str = "/sys/fs/btrfs";
pub(super) const SYS_THERMAL: &str = "/sys/class/thermal";
pub(super) const SYS_HWMON: &str = "/sys/class/hwmon";

const SKIP_BLOCK_PREFIXES: &[&str] = &["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"];
const TUNNEL_IFACE_TYPES: &[&str] = &["65534", "768", "769", "776", "778", "823"];
const TUNNEL_DEVTYPES: &[&str] = &["DEVTYPE=vxlan", "DEVTYPE=geneve"];
const STACKED_DEVTYPES: &[&str] = &["DEVTYPE=bridge", "DEVTYPE=bond"];
const STACKED_NAME_PREFIXES: &[&str] = &["bond", "br", "vlan", "vmbr", "pppoe-"];

pub(in crate::collect) fn read_into(path: impl AsRef<Path>, out: &mut String) -> bool {
    out.clear();
    let Ok(mut fh) = fs::File::open(path) else {
        return false;
    };
    fh.read_to_string(out).is_ok()
}

pub(in crate::collect) fn read_small_str(path: impl AsRef<Path>, scratch: &mut [u8]) -> Option<&str> {
    let mut fh = fs::File::open(path).ok()?;
    let count = fh.read(scratch).ok()?;
    std::str::from_utf8(&scratch[..count]).ok()
}

pub(in crate::collect) fn read_trim(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|raw| raw.trim().to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CpuCounters {
    pub total: u64,
    pub idle: u64,
    pub iowait: u64,
    pub steal: Option<u64>,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MemSnapshot {
    pub total: u64,
    pub free: u64,
    pub available: Option<u64>,
    pub buffers: u64,
    pub cached: u64,
    pub sreclaimable: u64,
    pub shmem: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

pub(super) fn read_loadavg() -> [f32; 3] {
    let mut scratch = [0u8; 128];
    let Some(content) = read_small_str("/proc/loadavg", &mut scratch) else {
        return [0.0; 3];
    };
    let mut cols = content.split_ascii_whitespace();
    let mut grab = || cols.next().and_then(|tok| tok.parse::<f32>().ok()).unwrap_or(0.0);
    [grab(), grab(), grab()]
}

pub(super) fn read_uptime_secs() -> u64 {
    let mut scratch = [0u8; 64];
    read_small_str("/proc/uptime", &mut scratch)
        .and_then(|raw| raw.split_ascii_whitespace().next()?.parse::<f64>().ok())
        .map(|secs| secs as u64)
        .unwrap_or(0)
}

pub(super) fn parse_meminfo(content: &str) -> MemSnapshot {
    let mut snap = MemSnapshot::default();
    for row in content.lines() {
        let Some((label, tail)) = row.split_once(':') else { continue };
        let Some(bytes) = tail
            .split_ascii_whitespace()
            .next()
            .and_then(|num| num.parse::<u64>().ok())
            .map(|kib| kib.saturating_mul(1024))
        else {
            continue;
        };
        match label {
            "MemTotal" => snap.total = bytes,
            "MemFree" => snap.free = bytes,
            "MemAvailable" => snap.available = Some(bytes),
            "Buffers" => snap.buffers = bytes,
            "Cached" => snap.cached = bytes,
            "SReclaimable" => snap.sreclaimable = bytes,
            "Shmem" => snap.shmem = bytes,
            "SwapTotal" => snap.swap_total = bytes,
            "SwapFree" => snap.swap_free = bytes,
            _ => {}
        }
    }
    snap
}

pub(super) fn parse_zfs_arc_shrinkable(content: &str) -> u64 {
    let (mut cur_size, mut min_floor) = (0u64, 0u64);
    for row in content.lines() {
        let mut cols = row.split_ascii_whitespace();
        let Some(key) = cols.next() else { continue };
        if matches!(key, "size" | "c_min") {
            let _ = cols.next();
            if let Some(val) = cols.next().and_then(|s| s.parse::<u64>().ok()) {
                if key == "size" {
                    cur_size = val;
                } else {
                    min_floor = val;
                }
            }
        }
    }
    cur_size.saturating_sub(min_floor)
}

pub(super) fn compute_mem_stats(snap: &MemSnapshot, zfs_arc: u64) -> (u64, u64, u64) {
    if snap.total == 0 {
        return (0, 0, 0);
    }
    let fallback = snap.free.saturating_add(snap.buffers).saturating_add(snap.cached);
    let raw_avail = snap.available.unwrap_or(fallback);
    let avail = if raw_avail > snap.total { snap.free } else { raw_avail };
    let gross_used = snap.total.saturating_sub(avail);

    let reclaim_pool = snap
        .free
        .saturating_add(snap.buffers)
        .saturating_add(snap.cached)
        .saturating_add(snap.sreclaimable);
    let kernel_arc_credit = if snap.available.is_some() && raw_avail <= snap.total {
        avail.saturating_sub(reclaim_pool)
    } else {
        0
    };
    let used = gross_used.saturating_sub(zfs_arc.saturating_sub(kernel_arc_credit));

    let page_cache = snap
        .buffers
        .saturating_add(snap.cached)
        .saturating_add(snap.sreclaimable)
        .saturating_sub(snap.shmem);
    let cached = page_cache.saturating_add(zfs_arc).min(snap.total.saturating_sub(used));
    (snap.total, used, cached)
}

pub(super) fn compute_swap_stats(snap: &MemSnapshot) -> (u64, u64) {
    (snap.swap_total, snap.swap_total.saturating_sub(snap.swap_free))
}

pub(super) fn locate_cgroup_dir() -> Option<PathBuf> {
    let base = Path::new("/sys/fs/cgroup");
    if base.join("memory.max").exists() || base.join("cpu.max").exists() {
        return Some(base.to_path_buf());
    }
    let mut scratch = [0u8; 256];
    let text = read_small_str("/proc/self/cgroup", &mut scratch)?;
    for row in text.lines() {
        let Some(subpath) = row.strip_prefix("0::/").map(str::trim) else { continue };
        if !subpath.is_empty() && !subpath.ends_with("rustprobe-agent.service") {
            let dir = base.join(subpath);
            if dir.exists() {
                return Some(dir);
            }
        }
    }
    None
}

pub(super) fn apply_cgroup_memory(
    host: (u64, u64, u64),
    max_raw: &str,
    cur_raw: &str,
    stat_raw: &str,
) -> (u64, u64, u64) {
    let (host_tot, host_used, host_cache) = host;
    let Ok(cap) = max_raw.trim().parse::<u64>() else {
        return host;
    };
    if cap == 0 || cap >= host_tot {
        return host;
    }
    let Ok(cur) = cur_raw.trim().parse::<u64>() else {
        let clamped_used = host_used.min(cap);
        return (cap, clamped_used, host_cache.min(cap.saturating_sub(clamped_used)));
    };
    let reclaim = hw_parsers::parse_cgroup_mem_stat(stat_raw);
    let used = cur.saturating_sub(reclaim).min(cap);
    let cached = reclaim.min(cap.saturating_sub(used));
    (cap, used, cached)
}

pub(super) fn parse_cgroup_cpu_quota(raw: &str, host_cores: u32) -> u32 {
    let mut cols = raw.split_ascii_whitespace();
    let Some(first) = cols.next() else { return host_cores };
    if first == "max" {
        return host_cores;
    }
    let Ok(quota) = first.parse::<u64>() else { return host_cores };
    let period = cols.next().and_then(|tok| tok.parse::<u64>().ok()).unwrap_or(100_000);
    if quota == 0 || period == 0 {
        return host_cores;
    }
    let capped = quota.div_ceil(period).clamp(1, u64::from(u32::MAX)) as u32;
    capped.min(host_cores.max(1))
}

pub(super) fn read_cpu_counters() -> Option<CpuCounters> {
    let mut scratch = [0u8; 512];
    parse_cpu_line(read_small_str("/proc/stat", &mut scratch)?)
}

pub(super) fn parse_cpu_line(content: &str) -> Option<CpuCounters> {
    let tail = content.lines().next()?.strip_prefix("cpu ")?;
    let mut slots = [0u64; 8];
    let mut len = 0usize;
    for tok in tail.split_ascii_whitespace().take(8) {
        slots[len] = tok.parse().ok()?;
        len += 1;
    }
    if len < 5 {
        return None;
    }
    let total = slots[..len].iter().copied().sum();
    let iowait = slots[4];
    let idle = slots[3].saturating_add(iowait);
    let steal = (len >= 8).then_some(slots[7]);
    Some(CpuCounters { total, idle, iowait, steal })
}

pub(super) fn compute_cpu_deltas(
    prev: CpuCounters,
    cur: CpuCounters,
) -> (f32, Option<f32>, Option<f32>) {
    if cur.total <= prev.total {
        return (0.0, Some(0.0), cur.steal.map(|_| 0.0));
    }
    let dt = (cur.total - prev.total) as f32;
    let pct = |num: u64| ((num as f32 / dt) * 100.0).clamp(0.0, 100.0);
    let busy = (((dt - cur.idle.saturating_sub(prev.idle) as f32) / dt) * 100.0).clamp(0.0, 100.0);
    let iowait = pct(cur.iowait.saturating_sub(prev.iowait));
    let steal = match (prev.steal, cur.steal) {
        (Some(p), Some(n)) => Some(pct(n.saturating_sub(p))),
        (_, Some(_)) => Some(0.0),
        _ => None,
    };
    (busy, Some(iowait), steal)
}

pub(super) fn collect_host_addresses() -> (String, String) {
    let inet6 = fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
    let transient = parse_transient_v6(&inet6);
    let sys_net = Path::new(SYS_NET);
    let addrs: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|iface| is_reportable_addr(sys_net, &iface.name, iface.ip(), iface.is_oper_up()))
        .map(|iface| iface.ip())
        .collect();
    pick(&addrs, &transient)
}

pub(super) fn is_reportable_addr(sys_net: &Path, iface: &str, addr: IpAddr, is_up: bool) -> bool {
    let is_ll = match addr {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    };
    is_up && !is_ll && lends_address(iface, addr) && !is_virtual_addr_link(sys_net, iface, addr)
}

fn is_virtual_addr_link(sys_net: &Path, iface: &str, addr: IpAddr) -> bool {
    let link_dir = sys_net.join(iface);
    if !link_dir.exists() {
        return false;
    }
    if link_dir.join("tun_flags").exists() {
        return true;
    }
    let brif = link_dir.join("brif");
    if brif.exists() {
        let has_phys_port = fs::read_dir(&brif).is_ok_and(|dir| {
            dir.flatten().any(|entry| sys_net.join(entry.file_name()).join("device").exists())
        });
        if !has_phys_port {
            return true;
        }
    }
    if !link_dir.join("device").exists() {
        let mut scratch = [0u8; 32];
        let kind = read_small_str(link_dir.join("type"), &mut scratch).map_or("", str::trim);
        if kind == "65534" && !(iface.starts_with("wg") && addr.is_ipv6() && is_public(addr)) {
            return true;
        }
    }
    false
}

pub(super) fn parse_transient_v6(table: &str) -> Vec<Ipv6Addr> {
    const TEMP_MASK: u8 = 0x01 | 0x08 | 0x20 | 0x40;
    table
        .lines()
        .filter_map(|row| {
            let mut cols = row.split_ascii_whitespace();
            let raw_ip = u128::from_str_radix(cols.next()?, 16).ok()?;
            let flags = u8::from_str_radix(cols.nth(3)?, 16).ok()?;
            (flags & TEMP_MASK != 0).then(|| Ipv6Addr::from(raw_ip))
        })
        .collect()
}

pub(super) fn iter_net_dev(table: &str) -> impl Iterator<Item = (&str, u64, u64)> {
    table.lines().skip(2).filter_map(|row| {
        let (iface, counters) = row.split_once(':')?;
        let mut cols = counters.split_ascii_whitespace();
        let rx = cols.next()?.parse::<u64>().ok()?;
        let tx = cols.nth(7)?.parse::<u64>().ok()?;
        Some((iface.trim(), rx, tx))
    })
}

pub(super) fn is_stacked_iface(iface: &str) -> bool {
    iface.contains('.') || STACKED_NAME_PREFIXES.iter().any(|pfx| iface.starts_with(pfx))
}

pub(super) fn is_counted_elsewhere_cached(
    sys_net: &Path,
    iface: &str,
    cache: &mut HashMap<String, (u32, bool)>,
) -> bool {
    let mut scratch = [0u8; 32];
    let Some(ifidx) = read_small_str(sys_net.join(iface).join("ifindex"), &mut scratch)
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return is_counted_elsewhere(sys_net, iface);
    };
    if let Some(&(prev_idx, skip)) = cache.get(iface) {
        if prev_idx == ifidx {
            return skip;
        }
    }
    let skip = is_counted_elsewhere(sys_net, iface);
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(iface.to_string(), (ifidx, skip));
    skip
}

pub(super) fn is_counted_elsewhere(sys_net: &Path, iface: &str) -> bool {
    let dev = sys_net.join(iface);
    let uevent = fs::read_to_string(dev.join("uevent")).unwrap_or_default();
    let has_devtype = |targets: &[&str]| uevent.lines().any(|row| targets.contains(&row));
    let has_lower = fs::read_dir(&dev).is_ok_and(|mut dir| {
        dir.any(|entry| entry.is_ok_and(|e| e.file_name().as_encoded_bytes().starts_with(b"lower_")))
    });
    if has_devtype(STACKED_DEVTYPES) || has_lower {
        return true;
    }
    if dev.join("device").exists() {
        return false;
    }
    let kind = fs::read_to_string(dev.join("type")).unwrap_or_default();
    dev.join("brport").exists()
        || TUNNEL_IFACE_TYPES.contains(&kind.trim())
        || has_devtype(TUNNEL_DEVTYPES)
}

pub(super) fn iter_diskstats(content: &str) -> impl Iterator<Item = (&str, u64, u64)> {
    content.lines().filter_map(|row| {
        let mut cols = row.split_ascii_whitespace();
        let name = cols.nth(2)?;
        let rd_sectors = cols.nth(2)?.parse::<u64>().ok()?;
        let wr_sectors = cols.nth(3)?.parse::<u64>().ok()?;
        Some((name, rd_sectors, wr_sectors))
    })
}

pub(super) fn is_physical_disk(
    sys_block: &Path,
    dev_name: &str,
    cache: &mut HashMap<String, bool>,
) -> bool {
    if SKIP_BLOCK_PREFIXES.iter().any(|pfx| dev_name.starts_with(pfx)) {
        return false;
    }
    if let Some(&hit) = cache.get(dev_name) {
        return hit;
    }
    let dir = sys_block.join(dev_name);
    let phys = !dir.join("partition").exists() && dir.join("device").exists();
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(dev_name.to_string(), phys);
    phys
}

pub(super) fn scan_temp_sensors(sys_thermal: &Path, sys_hwmon: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut primary, mut secondary) = (Vec::new(), Vec::new());
    let mut scratch = [0u8; 64];

    if let Ok(zones) = fs::read_dir(sys_thermal) {
        for entry in zones.flatten() {
            if !entry.file_name().as_encoded_bytes().starts_with(b"thermal_zone") {
                continue;
            }
            let dir = entry.path();
            let temp_file = dir.join("temp");
            if !temp_file.exists() {
                continue;
            }
            let Some(raw_kind) = read_small_str(dir.join("type"), &mut scratch) else { continue };
            let kind = raw_kind.trim().to_ascii_lowercase();
            if is_cpu_thermal_zone(&kind) {
                primary.push(temp_file);
            } else if kind == "acpitz" {
                secondary.push(temp_file);
            }
        }
    }

    if let Ok(hwmons) = fs::read_dir(sys_hwmon) {
        for entry in hwmons.flatten() {
            if !entry.file_name().as_encoded_bytes().starts_with(b"hwmon") {
                continue;
            }
            let dir = entry.path();
            let Some(raw_name) = read_small_str(dir.join("name"), &mut scratch) else { continue };
            let driver = raw_name.trim().to_ascii_lowercase();
            let dest = if is_cpu_hwmon(&driver) {
                &mut primary
            } else if driver == "acpitz" {
                &mut secondary
            } else {
                continue;
            };
            if let Ok(files) = fs::read_dir(&dir) {
                for f in files.flatten() {
                    let os_name = f.file_name();
                    let raw = os_name.as_encoded_bytes();
                    if raw.starts_with(b"temp") && raw.ends_with(b"_input") {
                        dest.push(f.path());
                    }
                }
            }
        }
    }
    (primary, secondary)
}

fn is_cpu_thermal_zone(kind: &str) -> bool {
    matches!(
        kind,
        "x86_pkg_temp" | "cpu-thermal" | "cpu_thermal" | "soc_thermal" | "soc-thermal" | "tcpu"
    ) || kind.contains("cpu")
        || kind.contains("pkg")
        || kind.contains("soc")
}

fn is_cpu_hwmon(driver: &str) -> bool {
    matches!(
        driver,
        "coretemp"
            | "k10temp"
            | "zenpower"
            | "zenergy"
            | "cpu_thermal"
            | "cpu-thermal"
            | "soc_thermal"
            | "soc-thermal"
    )
}

pub(super) fn sample_temperature(primary: &[PathBuf], secondary: &[PathBuf]) -> Option<f32> {
    peak_celsius(primary).or_else(|| peak_celsius(secondary))
}

fn peak_celsius(paths: &[PathBuf]) -> Option<f32> {
    let mut peak: Option<f32> = None;
    let mut scratch = [0u8; 32];
    for file in paths {
        let Some(raw) = read_small_str(file, &mut scratch) else { continue };
        let Ok(milli_c) = raw.trim().parse::<i64>() else { continue };
        let deg = milli_c as f32 / 1000.0;
        if (1.0..=150.0).contains(&deg) {
            peak = Some(peak.map_or(deg, |best| best.max(deg)));
        }
    }
    peak
}

pub(super) fn parse_oom_kills(vmstat: &str) -> Option<u64> {
    vmstat.lines().find_map(|row| row.strip_prefix("oom_kill ")?.trim().parse::<u64>().ok())
}

fn sockstat_field(content: &str, proto: &str, field: &str) -> Option<u32> {
    content.lines().find_map(|row| {
        let mut tokens = row.strip_prefix(proto)?.split_ascii_whitespace();
        while let Some(key) = tokens.next() {
            if key == field {
                return tokens.next()?.parse::<u32>().ok();
            }
        }
        None
    })
}

pub(super) fn parse_sockstat(v4: &str, v6: Option<&str>) -> Option<(u32, u32)> {
    let tcp4 = sockstat_field(v4, "TCP:", "inuse")?;
    let udp4 = sockstat_field(v4, "UDP:", "inuse")
        .unwrap_or(0)
        .saturating_add(sockstat_field(v4, "UDPLITE:", "inuse").unwrap_or(0));
    let (tcp6, udp6) = v6.map_or((0, 0), |text| {
        let t6 = sockstat_field(text, "TCP6:", "inuse").unwrap_or(0);
        let u6 = sockstat_field(text, "UDP6:", "inuse")
            .unwrap_or(0)
            .saturating_add(sockstat_field(text, "UDPLITE6:", "inuse").unwrap_or(0));
        (t6, u6)
    });
    Some((tcp4.saturating_add(tcp6), udp4.saturating_add(udp6)))
}

pub(super) fn read_socket_totals() -> (u32, u32) {
    let mut b4 = [0u8; 1024];
    let mut b6 = [0u8; 1024];
    if let Some(v4) = read_small_str("/proc/net/sockstat", &mut b4) {
        let v6 = read_small_str("/proc/net/sockstat6", &mut b6);
        if let Some(counts) = parse_sockstat(v4, v6) {
            return counts;
        }
    }
    let sum_tables = |paths: &[&str], skip_tw: bool| -> u32 {
        paths.iter().fold(0u32, |acc, path| {
            let n = fs::File::open(path)
                .and_then(|fh| count_socket_table(fh, skip_tw))
                .unwrap_or(0);
            acc.saturating_add(n)
        })
    };
    (
        sum_tables(&["/proc/net/tcp", "/proc/net/tcp6"], true),
        sum_tables(&["/proc/net/udp", "/proc/net/udp6", "/proc/net/udplite", "/proc/net/udplite6"], false),
    )
}

pub(super) fn count_socket_table(mut src: impl Read, skip_time_wait: bool) -> std::io::Result<u32> {
    let mut chunk = [0u8; READ_BUF_CAP];
    let mut head = [0u8; 128];
    let mut head_len = 0usize;
    let mut on_header = true;
    let mut total = 0u32;

    let tally = |total: &mut u32, line: &[u8]| {
        let mut cols = line.split(u8::is_ascii_whitespace).filter(|c| !c.is_empty());
        if cols.next().is_some() && (!skip_time_wait || cols.nth(2) != Some(b"06")) {
            *total = total.saturating_add(1);
        }
    };

    loop {
        let n = match src.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        for seg in chunk[..n].split_inclusive(|&b| b == b'\n') {
            if !on_header {
                let take = seg.len().min(head.len() - head_len);
                head[head_len..head_len + take].copy_from_slice(&seg[..take]);
                head_len += take;
            }
            if seg.ends_with(b"\n") {
                if !on_header {
                    tally(&mut total, &head[..head_len]);
                }
                head_len = 0;
                on_header = false;
            }
        }
    }
    if !on_header && head_len > 0 {
        tally(&mut total, &head[..head_len]);
    }
    Ok(total)
}

pub(super) fn count_running_procs() -> u32 {
    use rustix::fs::{openat, Dir, Mode, OFlags, CWD};
    let Ok(fd) = openat(CWD, c"/proc", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
    else {
        return 0;
    };
    let Ok(iter) = Dir::read_from(&fd) else { return 0 };
    let mut count = 0u32;
    for entry in iter.flatten() {
        let name = entry.file_name().to_bytes();
        if !name.is_empty() && name.iter().all(u8::is_ascii_digit) {
            count = count.saturating_add(1);
        }
    }
    count
}

pub(super) fn read_cpu_model_and_cores(buf: &mut String) -> (String, u32) {
    if !read_into("/proc/cpuinfo", buf) {
        return ("unknown".to_string(), 1);
    }
    let model = buf
        .lines()
        .find_map(|row| {
            let (k, v) = row.split_once(':')?;
            matches!(k.trim(), "model name" | "Model" | "cpu model").then(|| v.trim().to_string())
        })
        .or_else(|| decode_arm_cpu(buf))
        .unwrap_or_else(|| "unknown".to_string());
    let cores = buf.lines().filter(|row| row.starts_with("processor")).count().max(1) as u32;
    (model, cores)
}

pub(super) fn read_os_pretty_name() -> String {
    ["/etc/os-release", "/usr/lib/os-release"]
        .into_iter()
        .find_map(|path| fs::read_to_string(path).ok())
        .and_then(|text| {
            text.lines().find_map(|row| {
                Some(row.strip_prefix("PRETTY_NAME=")?.trim_matches(['"', '\'']).to_string())
            })
        })
        .unwrap_or_else(|| "Linux".to_string())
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
    detect_hypervisor().map_or_else(|| "none".to_string(), str::to_string)
}

fn detect_hypervisor() -> Option<&'static str> {
    if Path::new("/proc/xen").exists() || Path::new("/sys/hypervisor/type").exists() {
        return Some("xen");
    }
    arch_hypervisor()
}

#[cfg(target_arch = "x86_64")]
fn arch_hypervisor() -> Option<&'static str> {
    use std::arch::x86_64::__cpuid;
    if (__cpuid(1).ecx >> 31) == 0 {
        return None;
    }
    let leaf = __cpuid(0x4000_0000);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&leaf.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&leaf.ecx.to_le_bytes());
    vendor[8..12].copy_from_slice(&leaf.edx.to_le_bytes());
    Some(match &vendor {
        b"KVMKVMKVM\0\0\0" | b"Linux KVM Hv" => "kvm",
        b"TCGTCGTCGTCG" => "qemu",
        b"Microsoft Hv" => "hyper-v",
        b"VMwareVMware" => "vmware",
        b"VBoxVBoxVBox" => "virtualbox",
        b"XenVMMXenVMM" => "xen",
        b"bhyve bhyve " => "bhyve",
        _ => "vm",
    })
}

#[cfg(not(target_arch = "x86_64"))]
fn arch_hypervisor() -> Option<&'static str> {
    if Path::new("/sys/bus/acpi/devices/QEMU0002:00").exists() {
        return Some("kvm");
    }
    let dmi = ["product_name", "sys_vendor"]
        .map(|file| read_trim(format!("/sys/class/dmi/id/{file}")).unwrap_or_default().to_ascii_lowercase())
        .join(" ");
    [
        ("kvm", "kvm"),
        ("qemu", "kvm"),
        ("amazon ec2", "kvm"),
        ("google", "kvm"),
        ("microsoft", "hyper-v"),
        ("vmware", "vmware"),
    ]
    .into_iter()
    .find_map(|(needle, label)| dmi.contains(needle).then_some(label))
}
