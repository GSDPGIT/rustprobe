//! Cross-platform host telemetry collection facade for Linux, Windows, macOS,
//! and FreeBSD.

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
mod refresh;
mod network;
mod schema;

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(super) mod hw_parsers;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_ext;
#[cfg(target_os = "linux")]
pub use linux::{hidden_mounts, shadowed_mounts, unreadable_mounts, Collector};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_ext;
#[cfg(windows)]
pub use windows::Collector;

#[cfg(target_os = "macos")]
mod macos_ext;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod unix;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub use unix::Collector;

pub use network::{is_public, Ifaces};
pub use crate::sticky::Metrics;
pub use schema::{
    round2, round2_f64, ContainerInfo, DiskMount, Facts, GpuInfo, PveInfo, RouteInfo,
    ServiceStatus, SmartInfo, UnlockInfo, UpsInfo, ZfsPool,
};

use network::{lends_address, link_local, Addresses, NetRateTracker};
#[cfg(test)]
use network::epoch;
#[cfg(target_os = "linux")]
use network::skip_iface;

/// Disk mount size threshold for inclusion in per-mount `disks` payloads (64 MiB).
const MIN_DISK_MOUNT_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum per-mount rows included in a single telemetry snapshot.
const MAX_DISK_MOUNTS: usize = 16;

impl Default for Collector {
    fn default() -> Self {
        Self::new(Ifaces::default())
    }
}

#[derive(serde::Serialize)]
pub struct Capacities {
    pub mem_total: u64,
    pub swap_total: u64,
    pub disk_total: u64,
}

// Every eligible mount contributes to the totals. Keep the same stable
// lexical prefix as sort + truncate, without retaining the entire table.
#[derive(Default)]
struct DiskInventory {
    total: u64,
    used: u64,
    visible: Vec<DiskMount>,
}

impl DiskInventory {
    fn record(&mut self, mount: String, total: u64, used: u64, filesystem: impl FnOnce() -> String) {
        self.total = self.total.saturating_add(total);
        self.used = self.used.saturating_add(used);
        if total <= MIN_DISK_MOUNT_BYTES {
            return;
        }
        let index = self.visible.partition_point(|disk| disk.mount <= mount);
        if index < MAX_DISK_MOUNTS {
            if self.visible.len() == MAX_DISK_MOUNTS {
                self.visible.pop();
            }
            let disk = DiskMount { mount, fs: filesystem(), total, used };
            self.visible.insert(index, disk);
        }
    }

    fn finish(self) -> (u64, u64, Vec<DiskMount>) {
        (self.total, self.used, self.visible)
    }
}

struct Storage {
    memory: (u64, u64, Option<u64>),
    swap: (u64, u64),
    disks: (u64, u64, Vec<DiskMount>),
}

#[cfg(not(windows))]
impl Storage {
    fn capacities(&self) -> Capacities {
        Capacities { mem_total: self.memory.0, swap_total: self.swap.0, disk_total: self.disks.0 }
    }
}

// Keep the CPU baseline, network epoch and immutable host identity together.
// Linux and the other drivers differ only in the native CPU counter type.
struct Host<C> {
    ifaces: Ifaces,
    identity: Facts,
    boot: String,
    network: NetRateTracker,
    cpu: Option<C>,
}

impl<C> Host<C> {
    fn new(ifaces: Ifaces, boot: String, identity: Facts) -> Self {
        Self { ifaces, identity, boot, network: NetRateTracker::default(), cpu: None }
    }

    fn links<N: AsRef<str>>(
        &mut self,
        rows: Option<&[(N, u64, u64)]>,
        at: std::time::Instant,
    ) -> (String, u64, u64, u64, u64) {
        self.network.report(&self.boot, rows, at)
    }

    fn frame(
        &self,
        storage: Storage,
        (boot_id, net_rx_total, net_tx_total, net_rx, net_tx): (String, u64, u64, u64, u64),
        (tcp, udp): (u32, u32),
    ) -> Metrics {
        let (mem_total, mem_used, mem_cached) = storage.memory;
        let (swap_total, swap_used) = storage.swap;
        let (disk_total, disk_used, disks) = storage.disks;
        Metrics {
            boot_id,
            iface: self.ifaces.spec.clone(),
            mem_total,
            mem_used,
            mem_cached,
            swap_total,
            swap_used,
            disk_total,
            disk_used,
            disks,
            net_rx_total,
            net_tx_total,
            net_rx,
            net_tx,
            tcp,
            udp,
            ..Metrics::default()
        }
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "freebsd", test))]
struct CpuSample {
    total: u64,
    idle: u64,
}

#[cfg(any(windows, target_os = "macos", target_os = "freebsd", test))]
fn cpu_percent(previous: &mut Option<CpuSample>, sample: Option<CpuSample>) -> f32 {
    let Some(now) = sample else {
        return 0.0;
    };
    let percent = match previous.as_ref() {
        Some(prev) if now.total > prev.total => {
            let dt = (now.total - prev.total) as f32;
            let di = now.idle.saturating_sub(prev.idle) as f32;
            ((dt - di) / dt * 100.0).clamp(0.0, 100.0)
        }
        _ => 0.0,
    };
    *previous = Some(now);
    percent
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::time::{Duration, Instant};

    use super::network::valid_iface_name;
    use super::*;

    #[test]
    fn cpu_deltas_survive_failed_reads_and_reset_on_counter_regressions() {
        let mut previous = None;
        let sample = |total, idle| Some(CpuSample { total, idle });
        assert_eq!(cpu_percent(&mut previous, sample(100, 25)), 0.0);
        assert_eq!(cpu_percent(&mut previous, None), 0.0);
        assert_eq!(cpu_percent(&mut previous, sample(200, 50)), 75.0);
        assert_eq!(cpu_percent(&mut previous, sample(10, 5)), 0.0);
        assert_eq!(cpu_percent(&mut previous, sample(110, 55)), 50.0);
        assert_eq!(cpu_percent(&mut previous, sample(210, 205)), 0.0);
    }

    #[test]
    fn metrics_json_rounds_floats_and_skips_absent_keys() {
        let mut base = Metrics {
            cpu: 1.995,
            cpu_steal: Some(0.456),
            cpu_iowait: Some(2.104),
            load: [0.15, 0.12, 7.0],
            mem_total: 1024,
            mem_used: 512,
            mem_cached: Some(256),
            ..Metrics::default()
        };

        let serialized = serde_json::to_value(&base).unwrap().to_string();
        for expected in [r#""cpu":2.0,"#, r#""cpu_steal":0.46,"#, r#""cpu_iowait":2.1,"#, r#""load":[0.15,0.12,7.0]"#, r#""mem_cached":256"#] {
            assert!(serialized.contains(expected), "missing {expected} in {serialized}");
        }
        for absent in ["temp", "disk_read", "disks", "containers", "gpus", "smart", "pve", "ssh_failed", "ssh_alert_ip", "ups", "zfs", "null"] {
            assert!(!serialized.contains(absent), "unexpected {absent} in {serialized}");
        }

        base.containers_running = Some(1);
        base.containers_total = Some(2);
        base.containers.push(ContainerInfo {
            name: "nginx".into(),
            image: "nginx:alpine".into(),
            state: "running".into(),
            status: "Up 2 hours".into(),
            cpu: 1.256,
            mem: 1_048_576,
        });
        base.gpus.push(GpuInfo {
            name: "AMD Instinct".into(),
            util: 78.544,
            mem_used: 1024,
            mem_total: 4096,
            temp: Some(64.129),
            power_w: None,
        });
        base.smart.push(SmartInfo {
            device: "nvme0n1".into(),
            model: "Samsung 990 PRO".into(),
            health: "ok".into(),
            temp: Some(41.0),
            wear_pct: Some(3),
            power_hours: None,
        });
        let rich = serde_json::to_value(&base).unwrap().to_string();
        for expected in [r#""containers_running":1"#, r#""cpu":1.26"#, r#""util":78.54"#, r#""temp":64.13"#] {
            assert!(rich.contains(expected), "{rich}");
        }
        for absent in ["power_w", "power_hours", "null"] {
            assert!(!rich.contains(absent), "{rich}");
        }
    }

    #[test]
    fn iface_spec_parsing_and_validation() {
        let parsed = Ifaces::parse(" wan , -eth0 , lan ,").unwrap();
        assert_eq!(Collector::new(parsed).collect().iface, "wan,-eth0,lan");

        #[cfg(not(windows))]
        for invalid in ["eth0 eth1", "eth0\t1", "-", "eth0,-", "--eth0"] {
            assert!(Ifaces::parse(invalid).is_err(), "{invalid:?} should fail");
        }
        #[cfg(windows)]
        {
            let win = Ifaces::parse(" Ethernet 2 , -Wi-Fi 2 , Local Area Connection ").unwrap();
            assert_eq!(win.spec, "Ethernet 2,-Wi-Fi 2,Local Area Connection");
            assert_eq!(win.only, vec!["Ethernet 2", "Local Area Connection"]);
            assert_eq!(win.skip, vec!["Wi-Fi 2"]);
            for invalid in ["Ethernet\t2", "Wi-Fi\n2", "-", "Ethernet 2,-", "--Ethernet 2"] {
                assert!(Ifaces::parse(invalid).is_err(), "{invalid:?} should fail");
            }
        }
        assert!(valid_iface_name("Ethernet 2", true));
        assert!(valid_iface_name("Local Area Connection", true));
        assert!(!valid_iface_name("Ethernet\t2", true));
        assert!(!valid_iface_name("Ethernet\n2", true));
        assert!(!valid_iface_name("-eth0", true));
        assert!(!valid_iface_name("eth0 eth1", false));
    }

    #[test]
    fn epoch_tracks_sorted_interface_membership() {
        let tag = |set: &[&str]| epoch("boot", set.iter().copied());
        assert!(tag(&["eth0"]).starts_with("boot/"));
        assert_eq!(tag(&["eth1", "eth0"]), tag(&["eth0", "eth1"]));
        assert_ne!(tag(&["eth0"]), tag(&["eth0", "lxdbr0"]));
        assert_ne!(tag(&["eth0"]), tag(&["eth1"]));
        assert_ne!(tag(&["eth0"]), tag(&[]));
    }

    #[test]
    fn wireguard_and_warp_address_policy() {
        let parse = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(lends_address("wg0", parse("2401:b60:1c::5")));
        assert!(!lends_address("wg0", parse("203.0.113.9")));
        assert!(!lends_address("wg0", parse("10.0.0.2")));
        assert!(!lends_address("wg0", parse("fd00::2")));
        assert!(!lends_address("docker0", parse("2001:db8::1")));
        assert!(!lends_address("tailscale0", parse("2401:b60:1c::5")));
        for iface in ["wgcf", "warp", "CloudflareWARP"] {
            assert!(!lends_address(iface, parse("2606:4700:110:8a36::1")));
        }
        assert!(lends_address("warp", parse("2401:b60:1c::6")));

        let mut pool = Addresses::default();
        for (iface, raw) in [("eth0", "10.0.0.2"), ("wg0", "10.9.0.2"), ("wg0", "2401:b60:1c::5")] {
            let ip = parse(raw);
            if lends_address(iface, ip) {
                pool.consider(ip, &[]);
            }
        }
        assert_eq!(pool.finish(), ("10.0.0.2".to_string(), "2401:b60:1c::5".to_string()));
    }

    #[test]
    fn public_ip_classification_boundaries() {
        let parse = |s: &str| s.parse::<IpAddr>().unwrap();
        let non_public = [
            "10.0.0.1", "172.16.0.1", "192.168.1.1", "100.64.0.1", "100.127.255.1",
            "127.0.0.1", "169.254.1.1", "0.0.0.1", "192.0.0.4", "192.0.2.1",
            "192.88.99.1", "198.18.0.1", "198.19.255.1", "198.51.100.1", "203.0.113.1",
            "224.0.0.1", "fd42::1", "fc00::1", "fe80::1", "::1", "2001:0::1",
            "2001:2::1", "2001:10::1", "2001:20::1", "2001:30::1", "2001:db8::1",
            "2002::1", "2d00::1", "3000::1", "3fff::1", "3fff:1000::1", "::ffff:127.0.0.1",
        ];
        for addr in non_public {
            assert!(!is_public(parse(addr)), "expected private/special: {addr}");
        }
        let global = [
            "1.1.1.1", "100.128.0.1", "198.20.0.1", "192.0.1.1", "192.0.192.1",
            "223.5.5.5", "192.0.0.9", "192.0.0.10", "192.175.48.1",
            "2401:b60:1c::5", "2001:1::1", "2001:3::1",
        ];
        for addr in global {
            assert!(is_public(parse(addr)), "expected public: {addr}");
        }
    }

    #[test]
    fn a_gap_holds_network_counters_but_an_empty_set_starts_a_new_epoch() {
        let mut tracker = NetRateTracker::default();
        let at = Instant::now();
        let missing = tracker.report::<&str>("boot", None, at);
        let first = tracker.report("boot", Some(&[("eth0", 1000, 200)]), at);
        assert_eq!(tracker.report::<&str>("boot", None, at + Duration::from_secs(1)), first);
        let next = tracker.report("boot", Some(&[("eth0", 3000, 600)]), at + Duration::from_secs(2));
        assert_eq!(next, (first.0.clone(), 3000, 600, 1000, 200));
        let removed = tracker.report::<&str>("boot", Some(&[]), at + Duration::from_secs(3));
        assert_ne!(removed.0, first.0);
        assert_eq!(removed, missing);
        assert_eq!(tracker.tracked_len(), 0);
    }

    #[test]
    fn owned_and_borrowed_interface_reports_match_through_churn() {
        let mut owned = NetRateTracker::default();
        let mut borrowed = NetRateTracker::default();
        let origin = Instant::now();
        let rows = [
            [("a", 2, 4), ("b", 1, 3)],
            [("b", 5, 6), ("a", 7, 8)],
            [("b", 10, 11), ("a", 13, 17)],
            [("b", 12, 14), ("c", 1, 1)],
            [("c", 3, 5), ("c", 7, 11)],
            [("d", u64::MAX, 8), ("e", 13, u64::MAX)],
        ];
        for (i, batch) in rows.iter().enumerate() {
            let boot = if i < 2 { "initial" } else { "restart" };
            let now = origin + Duration::from_secs(i as u64);
            let strings = batch.map(|(name, rx, tx)| (String::from(name), rx, tx));
            let report = owned.report(boot, Some(&strings), now);
            assert_eq!(report, borrowed.report(boot, Some(batch), now));
            assert_eq!(report.0, epoch(boot, batch.iter().map(|row| row.0)));
            if i == 4 {
                assert_eq!(owned.tracked_len(), 1);
                let held = owned.report::<String>(boot, None, now);
                assert_eq!(held, (epoch(boot, ["c"].into_iter()), 7, 11, 0, 0));
            }
            if i == 5 {
                assert_eq!((report.1, report.2), (u64::MAX, u64::MAX));
            }
        }
    }

    #[test]
    fn net_rate_tracker_computes_per_iface_deltas_and_prunes_removed() {
        let mut tracker = NetRateTracker::default();
        let origin = Instant::now();
        let step = |s| origin + Duration::from_secs(s);

        assert_eq!(tracker.update(&[("eth0", 1000, 2000)], origin), (0, 0));
        assert_eq!(tracker.update(&[("eth0", 1200, 2400)], step(2)), (100, 200));
        assert_eq!(tracker.update(&[("eth0", 50, 60)], step(4)), (0, 0));
        assert_eq!(
            tracker.update(&[("eth0", 250, 460), ("eth1", 9_000_000, 9_000_000)], step(6)),
            (100, 200)
        );
        assert_eq!(
            tracker.update(&[("eth0", 450, 860), ("eth1", 9_000_200, 9_000_400)], step(8)),
            (200, 400)
        );
        assert_eq!(tracker.update(&[("eth0", 650, 1260)], step(10)), (100, 200));
        assert_eq!(tracker.tracked_len(), 1);
    }

    #[test]
    fn mount_limit_preserves_sorted_prefix_and_counts_hidden_bytes() {
        let mut inventory = DiskInventory::default();
        let size = MIN_DISK_MOUNT_BYTES + 1;
        for id in (0..32).rev() {
            inventory.record(format!("/{id:02}"), size, 3, || "test".into());
            assert!(inventory.visible.len() <= MAX_DISK_MOUNTS);
        }
        inventory.record("/".into(), size - 1, 1, || unreachable!());
        let (total, used, volumes) = inventory.finish();
        assert_eq!((total, used), (33 * size - 1, 97));
        let paths: Vec<_> = volumes.into_iter().map(|disk| disk.mount).collect();
        assert_eq!(paths, (0..16).map(|id| format!("/{id:02}")).collect::<Vec<_>>());
    }

    #[test]
    fn host_collector_smoke_check() {
        let mut collector = Collector::default();
        #[cfg(windows)]
        {
            let limit = Instant::now() + Duration::from_secs(5);
            while !collector.disk_metrics_ready() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(collector.disk_metrics_ready());
        }
        let info = collector.facts();
        assert!(!info.hostname.is_empty() && info.cpu_cores >= 1 && collector.capacities().mem_total > 0);
        assert_eq!(collector.facts(), info);
        assert!(info.ipv4.is_empty() || info.ipv4.parse::<Ipv4Addr>().is_ok());
        assert!(info.ipv6.is_empty() || info.ipv6.parse::<Ipv6Addr>().is_ok());
        assert!(!info.ipv4.is_empty() || !info.ipv6.is_empty());
        assert!(!info.ipv4.starts_with("172.17."));

        let sample = collector.collect();
        assert!(!sample.boot_id.is_empty());
        assert!(!collector.counted_ifaces().is_empty());
        assert!(sample.mem_used > 0 && sample.mem_used < sample.mem_total);
        assert!(sample.disk_used <= sample.disk_total && sample.disk_total > 0);
        assert!((0.0..=100.0).contains(&sample.cpu));
        assert!(sample.uptime > 0 && sample.procs > 1);

        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_millis(350) {
                        std::hint::black_box(0u64);
                    }
                });
            }
        });
        assert!(collector.collect().cpu > 50.0);
    }
}
