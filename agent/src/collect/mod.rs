//! Cross-platform host telemetry collection facade for Linux, Windows, macOS,
//! and FreeBSD.

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
mod refresh;
#[cfg(any(unix, test))]
pub(crate) mod volumes;
mod network;
mod schema;
#[cfg(any(target_os = "linux", windows))]
mod virtualization;

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(super) mod hw_parsers;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_ext;
#[cfg(any(target_os = "linux", windows))]
mod native_gpu;
#[cfg(target_os = "linux")]
pub use linux::{hidden_mounts, shadowed_mounts, unreadable_mounts};
#[cfg(target_os = "linux")]
use linux::Driver;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_ext;
#[cfg(windows)]
use windows::Driver;

#[cfg(target_os = "macos")]
mod macos_ext;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod unix;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
use unix::Driver;

pub use network::{is_public, Ifaces};
pub use crate::sticky::Metrics;

// An absent device list allocates nothing; published samples are immutable.
pub(crate) type Samples<T> = Option<Arc<[T]>>;

pub(crate) fn shared<T>(items: Vec<T>) -> Samples<T> {
    (!items.is_empty()).then(|| items.into())
}

pub use schema::{
    round2, round2_f64, ContainerInfo, DiskMount, Facts, GpuInfo, PveInfo, RouteInfo,
    ServiceStatus, SmartInfo, UnlockInfo, UpsInfo, ZfsPool,
};

use network::{lends_address, Addresses, NetRateTracker};
use std::{collections::HashMap, sync::Arc, time::Instant};
#[cfg(target_os = "linux")]
use network::skip_iface;

pub use schema::{Capacities, PingResult};

// Reserve a place in a bounded, stable sorted prefix. An equal key goes
// after its peers, as it would in a stable sort followed by truncation.
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
fn prefix_slot<T>(rows: &mut Vec<T>, limit: usize, precedes: impl Fn(&T) -> bool) -> Option<usize> {
    let rank = rows.partition_point(precedes);
    (rank < limit).then(|| {
        rows.truncate(limit - 1);
        rank
    })
}

// Every eligible mount contributes to the totals. Reserve the last visible
// slot for the fullest mount outside the stable lexical prefix.
#[derive(Debug, Clone, Default)]
struct DiskInventory {
    totals_only: bool,
    eligible: u32,
    bytes: (u64, u64), // total and used, including mounts outside the visible prefix
    visible: Vec<DiskMount>,
}

impl DiskInventory {
    // Small filesystems are included only in the totals.
    const MIN_MOUNT_BYTES: u64 = 64 << 20;
    const MAX_DISK_MOUNTS: usize = wire_codec::telemetry::MAX_DISKS;

    fn record(
        &mut self,
        mount: impl AsRef<str> + Into<String>,
        (total, used): (u64, u64),
        filesystem: impl FnOnce() -> String,
    ) {
        let (capacity, occupied) = &mut self.bytes;
        *capacity = capacity.saturating_add(total);
        *occupied = occupied.saturating_add(used);
        if self.totals_only || total <= Self::MIN_MOUNT_BYTES { return; }
        self.eligible = self.eligible.saturating_add(1);
        let rows = &mut self.visible;
        let rank = rows.partition_point(|disk| disk.mount.as_str() <= mount.as_ref());
        let last = Self::MAX_DISK_MOUNTS - 1;
        if rows.len() == Self::MAX_DISK_MOUNTS {
            let current = &rows[last];
            // An insertion in the prefix moves its previous tail into
            // contention. Compare fractions exactly, breaking ties by name.
            let (name, capacity, occupied) = if rank < last {
                let tail = &rows[last - 1];
                (tail.mount.as_str(), tail.total, tail.used)
            } else {
                (mount.as_ref(), total, used)
            };
            let candidate = u128::from(occupied) * u128::from(current.total);
            let incumbent = u128::from(current.used) * u128::from(capacity);
            if candidate > incumbent || (candidate == incumbent && name < current.mount.as_str()) {
                rows.pop();
            } else if rank < last {
                rows.remove(last - 1);
            } else {
                return;
            }
        }
        rows.insert(rank.min(last), DiskMount { mount: mount.into(), fs: filesystem(), total, used });
    }
}

// Shared by interface byte counters and Linux disk sectors. A failed read
// skips the entire window; a successful empty read clears its history.
#[derive(Debug, Default)]
struct CounterWindow {
    devices: HashMap<String, (u64, [u64; 2])>,
    last: Option<Instant>,
    generation: u64,
    seen: usize,
}

impl CounterWindow {
    fn record(&mut self, name: &str, pair: [u64; 2]) -> Option<[u64; 2]> {
        let entry = (self.generation, pair);
        if let Some(slot) = self.devices.get_mut(name) {
            let (stamp, previous) = std::mem::replace(slot, entry);
            self.seen += usize::from(stamp != self.generation);
            return Some(previous);
        }
        self.devices.insert(name.to_owned(), entry);
        self.seen += 1;
        None
    }

    fn rates(&mut self, now: Instant, delta: [u64; 2], unit: u64) -> [u64; 2] {
        if self.seen != self.devices.len() {
            self.devices.retain(|_, (stamp, _)| *stamp == self.generation);
        }
        self.seen = 0;
        self.generation = self.generation.wrapping_add(1);
        let elapsed = self.last.replace(now)
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
        match elapsed {
            t if t > 0.0 => delta.map(|n| (n.saturating_mul(unit) as f64 / t) as u64),
            _ => [0, 0],
        }
    }
}

// Until saturation, the low word of the extended count is the previous reading.
#[cfg(any(target_os = "macos", test))]
fn extend_byte_count(previous: u64, current: u64) -> u64 {
    previous.saturating_add(u64::from((current as u32).wrapping_sub(previous as u32)))
}

fn accumulate(sum: &mut [u64; 2], next: [u64; 2], before: [u64; 2]) {
    for i in 0..2 {
        sum[i] = sum[i].saturating_add(next[i].saturating_sub(before[i]));
    }
}

#[derive(Debug, Default)]
struct Storage {
    memory: (u64, u64, Option<u64>),
    swap: (u64, u64),
    disks: DiskInventory,
}

// The OS driver owns native resources. A sample failure must never
// replace either the network baseline or the most recent good CPU read.
pub(crate) struct Collector {
    host: Host,
    driver: Driver,
}

struct Host {
    iface_filter: Ifaces,
    identity: Arc<Facts>,
    boot: String,
    network: NetRateTracker,
    cpu: Option<CpuSample>,
}

impl Host {
    fn new(iface_filter: Ifaces, boot: String, identity: Facts) -> Self {
        Self { iface_filter, identity: Arc::new(identity), boot, network: NetRateTracker::default(), cpu: None }
    }

    // A session can retain its last hello while the collector refreshes.
    // Most polls return that same snapshot, without copying the OS/CPU strings.
    fn facts(&mut self, (ipv4, ipv6): (String, String), hostname: String) -> Arc<Facts> {
        let last = &self.identity;
        if last.hostname != hostname || last.ipv4 != ipv4 || last.ipv6 != ipv6 {
            let next = Arc::make_mut(&mut self.identity);
            (next.hostname, next.ipv4, next.ipv6) = (hostname, ipv4, ipv6);
        }
        Arc::clone(&self.identity)
    }

    fn project<N: AsRef<str>>(&mut self, frame: &mut Metrics, at: Instant, sample: Readings<N>) {
        (frame.cpu, frame.cpu_iowait, frame.cpu_steal) = CpuSample::advance(&mut self.cpu, sample.cpu);
        (frame.boot_id, frame.net_rx_total, frame.net_tx_total, frame.net_rx, frame.net_tx) =
            self.network.report(&self.boot, sample.links.as_deref(), at);
        (frame.tcp, frame.udp) = sample.sockets;
        frame.set_storage(sample.storage);
    }
}

impl Metrics {
    #[cfg(test)]
    pub(crate) fn sample_frame(cpu: CpuLoad, load: [f32; 3], memory: (u64, u64, Option<u64>)) -> Self {
        let mut frame = Self { load, ..Self::default() };
        (frame.cpu, frame.cpu_iowait, frame.cpu_steal) = cpu;
        frame.set_storage(Storage { memory, ..Storage::default() });
        frame
    }

    fn set_storage(&mut self, Storage { memory, swap, disks }: Storage) {
        (self.mem_total, self.mem_used, self.mem_cached) = memory;
        (self.swap_total, self.swap_used) = swap;
        (self.disk_total, self.disk_used) = disks.bytes;
        // Only capped inventories need a coverage hint. Older receivers
        // ignore the extra text key in both JSON and CBOR.
        self.disk_mount_count = (disks.visible.len() == DiskInventory::MAX_DISK_MOUNTS)
            .then_some(disks.eligible);
        self.disks = disks.visible;
    }
}

// Native readers have no access to previous baselines. Even a partial
// poll advances each successful counter exactly once, on the same clock.
struct Readings<N> {
    cpu: Option<CpuSample>,
    links: Option<Vec<(N, u64, u64)>>,
    sockets: (u32, u32),
    storage: Storage,
}

impl Collector {
    pub(crate) fn new(ifaces: Ifaces) -> Self {
        let (driver, boot, identity) = Driver::init();
        Self { driver, host: Host::new(ifaces, boot, identity) }
    }

    pub(crate) fn facts(&mut self) -> Arc<Facts> {
        let (addresses, hostname) = Driver::local_identity();
        self.host.facts(addresses, hostname)
    }

    pub(crate) fn counted_ifaces(&self) -> Vec<String> {
        Driver::interface_names(&self.host.iface_filter)
    }

    #[cfg(windows)]
    pub(crate) fn disk_metrics_ready(&self) -> bool {
        self.driver.disk_metrics_ready()
    }

    pub(crate) fn capacities(&mut self) -> Capacities {
        let sample = self.driver.capacity_sample(DiskInventory { totals_only: true, ..DiskInventory::default() });
        Capacities {
            mem_total: sample.memory.0,
            swap_total: sample.swap.0,
            disk_total: sample.disks.bytes.0,
        }
    }

    /// Take the clock and interface snapshot once before calling a native
    /// driver. All rates in a frame use that same monotonic timestamp.
    pub(crate) fn collect(&mut self) -> Metrics {
        let at = Instant::now();
        let mut frame = Metrics { iface: self.host.iface_filter.spec.clone(), ..Metrics::default() };
        let sample = self.driver.sample(&self.host.iface_filter, at, &mut frame);
        self.host.project(&mut frame, at, sample);
        frame
    }
}

#[cfg(not(target_os = "linux"))]
fn link_names(rows: Vec<(String, u64, u64)>) -> Vec<String> {
    rows.into_iter().map(|row| row.0).collect()
}

#[derive(Clone, Copy, Default)]
struct CpuSample {
    total: u64,
    idle: u64,
    wait: Option<u64>,
    stolen: Option<u64>,
}

type CpuLoad = (f32, Option<f32>, Option<f32>);

impl CpuSample {
    #[cfg(any(target_os = "macos", target_os = "freebsd", test))]
    fn states<const N: usize>(cores: impl IntoIterator<Item = [u64; N]>, idle: usize) -> Self {
        let mut sample = Self::default();
        for ticks in cores {
            sample.idle = sample.idle.saturating_add(ticks[idle]);
            sample.total = ticks.into_iter().fold(sample.total, u64::saturating_add);
        }
        sample
    }

    fn delta(self, before: Self) -> CpuLoad {
        let ticks = self.total.saturating_sub(before.total) as f32;
        let percent = |amount: f32| match ticks {
            0.0 => 0.0,
            _ => (amount / ticks * 100.0).clamp(0.0, 100.0),
        };
        let extra = |current: Option<u64>, old: Option<u64>| {
            current.map(|n| percent(n.saturating_sub(old.unwrap_or(n)) as f32))
        };
        let idle = self.idle.saturating_sub(before.idle) as f32;
        (percent(ticks - idle), extra(self.wait, before.wait), extra(self.stolen, before.stolen))
    }

    fn advance(baseline: &mut Option<Self>, reading: Option<Self>) -> CpuLoad {
        reading.map_or((0.0, None, None), |now| {
            now.delta(baseline.replace(now).unwrap_or(now))
        })
    }
}

scenarios! {
    shared {
        use anyhow::Context as _;
        use std::{net::{IpAddr, Ipv4Addr, Ipv6Addr}, time::{Duration, Instant}};

        use super::network::{epoch, valid_iface_name};
    }

    @check {
        hello_reuses_unchanged_facts_and_preserves_the_previous_snapshot {
            let mut host = Host::new(Ifaces::default(), String::new(), Facts::default());
            let first = host.facts(("192.0.2.1".into(), String::new()), "edge".into());
            let same = host.facts(("192.0.2.1".into(), String::new()), "edge".into());
            assert!(Arc::ptr_eq(&first, &same));
            let renamed = host.facts(("192.0.2.1".into(), String::new()), "new".into());
            let moved = host.facts(("192.0.2.2".into(), "::1".into()), "new".into());
            assert_eq!(first.hostname, "edge");
            assert_eq!(renamed.hostname, "new");
            assert_eq!(renamed.ipv4, first.ipv4);
            assert_eq!(moved.ipv4, "192.0.2.2");
            assert_eq!(moved.ipv6, "::1");
        }

        cpu_deltas_survive_failed_reads_and_reset_on_counter_regressions {
            let cores = CpuSample::states([[1, 2, 30, 4], [10, 20, 3, 40]], 2);
            assert_eq!((cores.total, cores.idle), (110, 33));
            let mut previous = None;
            let sample = |total, idle| Some(CpuSample { total, idle, ..CpuSample::default() });
            for (reading, busy) in [
                (sample(100, 25), 0.0),
                (None, 0.0),
                (sample(200, 50), 75.0),
                (sample(10, 5), 0.0),
                (sample(110, 55), 50.0),
                (sample(210, 205), 0.0),
            ] {
                assert_eq!(CpuSample::advance(&mut previous, reading), (busy, None, None));
            }
        }

        metrics_json_rounds_floats_and_skips_absent_keys {
            let mut base = Metrics::sample_frame(
                (1.995, Some(2.104), Some(0.456)), [0.15, 0.12, 7.0], (1024, 512, Some(256)),
            );

            let serialized = serde_json::to_value(&base)?.to_string();
            for expected in [r#""cpu":2.0,"#, r#""cpu_steal":0.46,"#, r#""cpu_iowait":2.1,"#, r#""load":[0.15,0.12,7.0]"#, r#""mem_cached":256"#] {
                assert!(serialized.contains(expected), "missing {expected} in {serialized}");
            }
            let omitted = |json: &str, keys: &[&str]| {
                for &key in keys {
                    assert!(!json.contains(key), "unexpected {key} in {json}");
                }
                assert!(!json.contains("null"), "{json}");
            };
            omitted(&serialized, &["temp", "disk_read", "disks", "containers", "gpus", "smart", "pve", "ssh_failed", "ssh_alert_ip", "ups", "zfs"]);

            base.containers_running = Some(1);
            base.containers_total = Some(2);
            base.containers = super::shared(vec![ContainerInfo {
                name: "nginx".into(),
                image: "nginx:alpine".into(),
                state: "running".into(),
                status: "Up 2 hours".into(),
                cpu: 1.256,
                mem: 1_048_576,
            }]);
            base.gpus = super::shared(vec![GpuInfo {
                name: "AMD Instinct".into(),
                util: 78.544,
                mem_used: 1024,
                mem_total: 4096,
                temp: Some(64.129),
                power_w: None,
            }]);
            base.smart = super::shared(vec![SmartInfo {
                device: "nvme0n1".into(),
                model: "Samsung 990 PRO".into(),
                health: "ok".into(),
                temp: Some(41.0),
                wear_pct: Some(3),
                power_hours: None,
            }]);
            let copy = base.clone();
            assert!(Arc::ptr_eq(
                copy.gpus.as_ref().context("copy lost GPU samples")?,
                base.gpus.as_ref().context("missing source GPUs")?,
            ));
            let rich = serde_json::to_value(&base)?.to_string();
            for expected in [r#""containers_running":1"#, r#""cpu":1.26"#, r#""util":78.54"#, r#""temp":64.13"#] {
                assert!(rich.contains(expected), "{rich}");
            }
            omitted(&rich, &["power_w", "power_hours"]);
        }

        iface_spec_parsing_and_validation {
            let parsed = Ifaces::parse(" wan , -eth0 , lan ,").map_err(anyhow::Error::msg)?;
            assert_eq!(Collector::new(parsed).collect().iface.as_ref(), "wan,-eth0,lan");
            let mixed = Ifaces::parse("网卡,wan,-网卡,-lo").map_err(anyhow::Error::msg)?;
            assert_eq!(mixed.matches_explicit("网卡"), Some(false));
            assert_eq!(mixed.matches_explicit("wan"), Some(true));
            assert_eq!(mixed.matches_explicit("eth0"), Some(false));

            #[cfg(not(windows))]
            for invalid in ["eth0 eth1", "eth0\t1", "-", "eth0,-", "--eth0"] {
                assert!(Ifaces::parse(invalid).is_err(), "{invalid:?} should fail");
            }
            #[cfg(windows)]
            {
                let win = Ifaces::parse(" Ethernet 2 , -Wi-Fi 2 , Local Area Connection ").map_err(anyhow::Error::msg)?;
                assert_eq!(win.spec.as_ref(), "Ethernet 2,-Wi-Fi 2,Local Area Connection");
                assert_eq!(win.names(false).collect::<Vec<_>>(), vec!["Ethernet 2", "Local Area Connection"]);
                assert_eq!(win.names(true).collect::<Vec<_>>(), vec!["Wi-Fi 2"]);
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

        epoch_tracks_sorted_interface_membership {
            let tag = |set: &[&str]| epoch("boot", set.iter().copied());
            assert!(tag(&["eth0"]).starts_with("boot/"));
            assert_eq!(tag(&["eth1", "eth0"]), tag(&["eth0", "eth1"]));
            assert_ne!(tag(&["eth0"]), tag(&["eth0", "lxdbr0"]));
            assert_ne!(tag(&["eth0"]), tag(&["eth1"]));
            assert_ne!(tag(&["eth0"]), tag(&[]));
        }

        wireguard_and_warp_address_policy {
            for (iface, raw, accepted) in [
                ("wg0", "2401:b60:1c::5", true),
                ("wg0", "203.0.113.9", false),
                ("wg0", "10.0.0.2", false),
                ("wg0", "fd00::2", false),
                ("docker0", "2001:db8::1", false),
                ("tailscale0", "2401:b60:1c::5", false),
                ("warp", "2401:b60:1c::6", true),
            ] {
                assert_eq!(lends_address(iface, raw.parse()?), accepted, "{iface}: {raw}");
            }
            for iface in ["wgcf", "warp", "CloudflareWARP"] {
                assert!(!lends_address(iface, "2606:4700:110:8a36::1".parse()?));
            }

            let mut pool = Addresses::default();
            for (iface, raw) in [("eth0", "10.0.0.2"), ("wg0", "10.9.0.2"), ("wg0", "2401:b60:1c::5")] {
                let ip = raw.parse()?;
                if lends_address(iface, ip) {
                    pool.consider(ip, &[]);
                }
            }
            assert_eq!(pool.finish(), ("10.0.0.2".to_string(), "2401:b60:1c::5".to_string()));
        }

        public_ip_classification_boundaries {
            for (raw, expected) in [
                ("10.0.0.1", false),
                ("172.16.0.1", false),
                ("192.168.1.1", false),
                ("100.64.0.1", false),
                ("100.127.255.1", false),
                ("127.0.0.1", false),
                ("169.254.1.1", false),
                ("0.0.0.1", false),
                ("192.0.0.4", false),
                ("192.0.2.1", false),
                ("192.88.99.1", false),
                ("198.18.0.1", false),
                ("198.19.255.1", false),
                ("198.51.100.1", false),
                ("203.0.113.1", false),
                ("224.0.0.1", false),
                ("fd42::1", false),
                ("fc00::1", false),
                ("fe80::1", false),
                ("::1", false),
                ("2001:0::1", false),
                ("2001:2::1", false),
                ("2001:10::1", false),
                ("2001:20::1", false),
                ("2001:30::1", false),
                ("2001:db8::1", false),
                ("2002::1", false),
                ("2d00::1", false),
                ("3000::1", false),
                ("3fff::1", false),
                ("3fff:1000::1", false),
                ("::ffff:127.0.0.1", false),
                ("1.1.1.1", true),
                ("100.128.0.1", true),
                ("198.20.0.1", true),
                ("192.0.1.1", true),
                ("192.0.192.1", true),
                ("223.5.5.5", true),
                ("192.0.0.9", true),
                ("192.0.0.10", true),
                ("192.175.48.1", true),
                ("2401:b60:1c::5", true),
                ("2001:1::1", true),
                ("2001:3::1", true),
            ] {
                let addr = raw.parse::<IpAddr>()?;
                assert_eq!(is_public(addr), expected, "{addr}");
                if let IpAddr::V4(v4) = addr {
                    let mapped = IpAddr::V6(v4.to_ipv6_mapped());
                    assert_eq!(is_public(mapped), expected, "{mapped}");
                }
            }
        }

        a_gap_holds_network_counters_but_an_empty_set_starts_a_new_epoch {
            let mut tracker = NetRateTracker::default();
            let at = Instant::now();
            let missing = tracker.report::<&str>("boot", None, at);
            let first = tracker.report("boot", Some(&[("eth0", 1000, 200)]), at);
            assert_eq!(tracker.report::<&str>("boot", None, at + Duration::from_secs(1)), first);
            let next = tracker.report("boot", Some(&[("eth0", 3000, 600)]), at + Duration::from_secs(2));
            assert!(Arc::ptr_eq(&first.0, &next.0));
            assert_eq!(next, (first.0.clone(), 3000, 600, 1000, 200));
            let removed = tracker.report::<&str>("boot", Some(&[]), at + Duration::from_secs(3));
            assert_ne!(removed.0, first.0);
            assert_eq!(removed, missing);
            assert_eq!(tracker.tracked_len(), 0);
        }

        owned_and_borrowed_interface_reports_match_through_churn {
            let wrapped = extend_byte_count(u64::from(u32::MAX) - 1, 3);
            assert_eq!(extend_byte_count(wrapped, 7), (1 << 32) + 7);
            assert_eq!(extend_byte_count(u64::MAX, 4), u64::MAX);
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
                    assert_eq!((report.3, report.4), (8, 14));
                    assert_eq!(owned.tracked_len(), 1);
                    let held = owned.report::<String>(boot, None, now);
                    assert_eq!(held, (epoch(boot, ["c"].into_iter()), 7, 11, 0, 0));
                }
                if i == 5 {
                    assert_eq!((report.1, report.2), (u64::MAX, u64::MAX));
                }
            }
        }

        net_rate_tracker_computes_per_iface_deltas_and_prunes_removed {
            let mut tracker = NetRateTracker::default();
            let origin = Instant::now();
            let mut rates = |sec, rows: &[(&str, u64, u64)]| {
                let at = origin + Duration::from_secs(sec);
                let (_, _, _, rx_bps, tx_bps) = tracker.report("boot", Some(rows), at);
                (rx_bps, tx_bps)
            };

            assert_eq!(rates(0, &[("eth0", 1000, 2000)]), (0, 0));
            assert_eq!(rates(2, &[("eth0", 1200, 2400)]), (100, 200));
            assert_eq!(rates(4, &[("eth0", 50, 60)]), (0, 0));
            let s6 = rates(6, &[("eth0", 250, 460), ("eth1", 9_000_000, 9_000_000)]);
            assert_eq!(s6, (100, 200));
            let s8 = rates(8, &[("eth0", 450, 860), ("eth1", 9_000_200, 9_000_400)]);
            assert_eq!(s8, (200, 400));
            assert_eq!(rates(10, &[("eth0", 650, 1260)]), (100, 200));
            assert_eq!(tracker.tracked_len(), 1);
        }

        sector_rates_saturate_before_division_and_prune_idle_devices {
            let mut disks = CounterWindow::default();
            let start = Instant::now();
            assert_eq!(disks.record("sda", [7, 13]), None);
            assert_eq!(disks.rates(start, [0, 0], 512), [0, 0]);
            assert_eq!(disks.record("sda", [9, u64::MAX]), Some([7, 13]));
            let bytes = disks.rates(start + Duration::from_secs(2), [2, u64::MAX - 13], 512);
            assert_eq!(bytes, [512, 1 << 63]);
            disks.rates(start + Duration::from_secs(4), [0, 0], 512);
            assert!(disks.devices.is_empty());
        }

        mount_limit_reports_the_eligible_count_on_full_json_and_cbor_lists {
            use crate::{sticky::StickyEncoder, transport::Message};
            let mut sample = Metrics::default();
            for count in [500, 16, 4, 0] {
                let mut disks = DiskInventory::default();
                disks.record("/tiny", (1, 0), || unreachable!());
                for idx in 0..count {
                    disks.record(format!("/{idx}"), (1 << 30, 7), || "test".into());
                }
                sample.set_storage(Storage { disks, ..Storage::default() });
                let expected = (count >= 16).then_some(count as u64);
                let full = serde_json::to_value(&sample)?;
                assert_eq!(full["disk_mount_count"].as_u64(), expected);
                let mut encoder = StickyEncoder::default();
                for binary in [false, true] {
                    let frame = encoder.encode_report(&sample, &mut Vec::new(), binary)?;
                    let value: serde_json::Value = match frame {
                        Message::Text(t) if !binary => serde_json::from_str(&t)?,
                        Message::Binary(b) if binary => crate::cbor_wire::decode(&b)?,
                        _ => panic!("wrong encoding"),
                    };
                    assert_eq!(value["params"]["disk_mount_count"].as_u64(), expected);
                    assert_eq!(value["params"]["disks"], full["disks"]);
                }
            }
        }

        mount_limit_preserves_sorted_prefix_and_counts_hidden_bytes {
            let mut inventory = DiskInventory::default();
            let size = DiskInventory::MIN_MOUNT_BYTES + 1;
            for id in (0..32).rev() {
                inventory.record(format!("/{id:02}"), (size, 3), || "test".into());
                assert!(inventory.visible.len() <= DiskInventory::MAX_DISK_MOUNTS);
            }
            inventory.record("/", (size - 1, 1), || unreachable!());
            let DiskInventory { bytes, visible: volumes, .. } = inventory;
            let mut brief = DiskInventory { totals_only: true, ..DiskInventory::default() };
            brief.record("/home", (size, 2), || unreachable!());
            assert!(brief.visible.is_empty() && brief.bytes == (size, 2));
            assert_eq!(bytes, (33 * size - 1, 97));
            let paths: Vec<_> = volumes.into_iter().map(|disk| disk.mount).collect();
            assert_eq!(paths, (0..16).map(|id| format!("/{id:02}")).collect::<Vec<_>>());
        }

        mount_limit_keeps_the_fullest_volume_visible_in_both_scan_orders {
            let size = 1_u64 << 30;
            for reverse in [false, true] {
                let mut inventory = DiskInventory::default();
                for index in 0..500 {
                    let id = if reverse { 499 - index } else { index };
                    let bytes = match id {
                        399 | 499 => (size, size - 1),
                        200 => (size * 100, size * 20),
                        _ => (size, size / 10),
                    };
                    inventory.record(format!("/{id:03}"), bytes, || "test".into());
                    assert!(inventory.visible.len() <= DiskInventory::MAX_DISK_MOUNTS);
                }
                assert_eq!(inventory.visible.last().unwrap().mount, "/399");
                assert_eq!(inventory.visible.len(), DiskInventory::MAX_DISK_MOUNTS);
                for (idx, mount) in inventory.visible[..15].iter().enumerate() {
                    assert_eq!(mount.mount, format!("/{idx:03}"));
                }
                assert_eq!(inventory.bytes.0, 599 * size);
            }
        }

        mount_limit_matches_full_scan_with_displacement_and_saturated_totals {
            let limit = DiskInventory::MAX_DISK_MOUNTS;
            for step in 1..97 {
                let mut inventory = DiskInventory::default();
                for index in 0..97 {
                    let id = (index * step) % 97;
                    let used = u64::MAX - if id == 79 { 1 } else { 2 };
                    inventory.record(format!("/{id:02}"), (u64::MAX, used), || "test".into());
                }
                let expected = (0..limit - 1).chain([79]).map(|i| format!("/{i:02}")).collect::<Vec<_>>();
                let paths: Vec<_> = inventory.visible.iter().map(|m| m.mount.as_str()).collect();
                assert_eq!(paths, expected, "step {step}");
                assert_eq!(inventory.bytes, (u64::MAX, u64::MAX));
            }
        }

        host_collector_smoke_check {
            let mut collector = Collector::new(Ifaces::default());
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
                            let _ = std::hint::black_box(1u64);
                        }
                    });
                }
            });
            assert!(collector.collect().cpu > 50.0);
        }
    }
}
