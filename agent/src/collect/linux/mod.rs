//! Linux host telemetry collector combining `/proc`, `/sys`, `statvfs`, and
//! cached container/GPU/S.M.A.R.T. probes (`linux_ext`).

mod arm_cpus;
mod mounts;
mod sysfs;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::linux_ext::ExtCollector;
use super::{skip_iface, Facts, HostInfo, Ifaces, Metrics, NetRateTracker};

pub use mounts::{hidden_mounts, shadowed_mounts, unreadable_mounts};
pub(super) use sysfs::{read_into, read_small_str, read_trim};

use mounts::scan_disks;
use sysfs::{
    apply_cgroup_memory, collect_host_addresses, compute_cpu_deltas, compute_mem_stats,
    compute_swap_stats, count_running_procs, detect_container, is_counted_elsewhere,
    is_counted_elsewhere_cached, is_physical_disk, is_stacked_iface, iter_diskstats, iter_net_dev,
    locate_cgroup_dir, parse_cgroup_cpu_quota, parse_meminfo, parse_oom_kills,
    parse_zfs_arc_shrinkable, read_cpu_counters, read_cpu_model_and_cores, read_loadavg,
    read_os_pretty_name, read_socket_totals, read_uptime_secs, resolve_virtualization,
    sample_temperature, scan_temp_sensors, CpuCounters, MemSnapshot, READ_BUF_CAP, SYS_BLOCK,
    SYS_BTRFS, SYS_HWMON, SYS_NET, SYS_THERMAL,
};

impl Ifaces {
    fn includes_linux(&self, sys_net: &Path, iface: &str) -> bool {
        if let Some(explicit) = self.matches_explicit(iface) {
            return explicit;
        }
        !skip_iface(iface) && !is_stacked_iface(iface) && !is_counted_elsewhere(sys_net, iface)
    }

    fn includes_linux_cached(
        &self,
        sys_net: &Path,
        iface: &str,
        cache: &mut HashMap<String, (u32, bool)>,
    ) -> bool {
        if let Some(explicit) = self.matches_explicit(iface) {
            return explicit;
        }
        if skip_iface(iface) || is_stacked_iface(iface) {
            return false;
        }
        !is_counted_elsewhere_cached(sys_net, iface, cache)
    }
}

struct DiskIoState {
    read_sectors: u64,
    write_sectors: u64,
    stamp: u64,
}

pub struct Collector {
    ifaces: Ifaces,
    boot_uuid: String,
    host: HostInfo,
    in_container: bool,
    temp_primary: Vec<PathBuf>,
    temp_secondary: Vec<PathBuf>,
    scratch: String,
    prev_cpu: Option<CpuCounters>,
    net_rates: NetRateTracker,
    iface_skip_cache: HashMap<String, (u32, bool)>,
    prev_disk_at: Option<Instant>,
    disk_stamp: u64,
    disk_history: HashMap<String, DiskIoState>,
    phys_disk_cache: HashMap<String, bool>,
    ext: ExtCollector,
}

impl Collector {
    pub fn new(ifaces: Ifaces) -> Self {
        let mut scratch = String::with_capacity(READ_BUF_CAP);
        let boot_uuid = read_trim("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let os_label = read_os_pretty_name();
        let kernel_release =
            read_trim("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".to_string());
        let mounts_slice = if read_into("/proc/self/mounts", &mut scratch) {
            scratch.as_str()
        } else {
            ""
        };
        let container_kind = detect_container(Path::new("/"), mounts_slice);
        let in_container = container_kind.is_some();
        let virt_label = resolve_virtualization(container_kind, &kernel_release);

        let (cpu_model, raw_cores) = read_cpu_model_and_cores(&mut scratch);
        let mut cpu_cores = raw_cores;
        if let Some(cg_dir) = in_container.then(locate_cgroup_dir).flatten() {
            if read_into(cg_dir.join("cpu.max"), &mut scratch) {
                cpu_cores = parse_cgroup_cpu_quota(&scratch, cpu_cores);
            }
        }
        let (temp_primary, temp_secondary) =
            scan_temp_sensors(Path::new(SYS_THERMAL), Path::new(SYS_HWMON));
        scratch.clear();

        Self {
            ifaces,
            boot_uuid,
            host: HostInfo {
                os: os_label,
                kernel: kernel_release,
                virt: virt_label,
                cpu_name: cpu_model,
                cpu_cores,
            },
            in_container,
            temp_primary,
            temp_secondary,
            scratch,
            prev_cpu: None,
            net_rates: NetRateTracker::default(),
            iface_skip_cache: HashMap::new(),
            prev_disk_at: None,
            disk_stamp: 0,
            disk_history: HashMap::new(),
            phys_disk_cache: HashMap::new(),
            ext: ExtCollector::new(raw_cores),
        }
    }

    pub fn counted_ifaces(&self) -> Vec<String> {
        let content = fs::read_to_string("/proc/net/dev").unwrap_or_default();
        let sys_net = Path::new(SYS_NET);
        iter_net_dev(&content)
            .filter(|(iface, ..)| self.ifaces.includes_linux(sys_net, iface))
            .map(|(iface, ..)| iface.to_string())
            .collect()
    }

    pub fn capacities(&self) -> [(&'static str, u64); 3] {
        let mem_raw = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let mem = parse_meminfo(&mem_raw);
        let zfs_arc = if self.in_container {
            0
        } else {
            fs::read_to_string("/proc/spl/kstat/zfs/arcstats")
                .map_or(0, |raw| parse_zfs_arc_shrinkable(&raw))
        };
        let (mut mem_total, _, _) = compute_mem_stats(&mem, zfs_arc);
        if let Some(cg_dir) = self.in_container.then(locate_cgroup_dir).flatten() {
            let max_raw = fs::read_to_string(cg_dir.join("memory.max")).unwrap_or_default();
            let cur_raw = fs::read_to_string(cg_dir.join("memory.current")).unwrap_or_default();
            let stat_raw = fs::read_to_string(cg_dir.join("memory.stat")).unwrap_or_default();
            mem_total = apply_cgroup_memory((mem_total, 0, 0), &max_raw, &cur_raw, &stat_raw).0;
        }
        let swap_total = compute_swap_stats(&mem).0;
        let mounts_raw = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let (disk_total, _, _) = scan_disks(&mounts_raw, Path::new(SYS_BTRFS));
        [("mem_total", mem_total), ("swap_total", swap_total), ("disk_total", disk_total)]
    }

    pub fn facts(&self) -> Facts {
        self.host.facts(
            collect_host_addresses(),
            read_trim("/proc/sys/kernel/hostname").unwrap_or_else(|| "unknown".to_string()),
        )
    }

    pub fn collect(&mut self) -> Metrics {
        let now = Instant::now();

        let mem = if read_into("/proc/meminfo", &mut self.scratch) {
            parse_meminfo(&self.scratch)
        } else {
            MemSnapshot::default()
        };
        let zfs_arc =
            if !self.in_container && read_into("/proc/spl/kstat/zfs/arcstats", &mut self.scratch) {
                parse_zfs_arc_shrinkable(&self.scratch)
            } else {
                0
            };
        let (mut mem_total, mut mem_used, mut cached_bytes) = compute_mem_stats(&mem, zfs_arc);
        if let Some(cg_dir) = self.in_container.then(locate_cgroup_dir).flatten() {
            let mut max_buf = [0u8; 64];
            let mut cur_buf = [0u8; 64];
            let max_raw = read_small_str(cg_dir.join("memory.max"), &mut max_buf).unwrap_or("");
            let cur_raw = read_small_str(cg_dir.join("memory.current"), &mut cur_buf).unwrap_or("");
            let stat_raw = if read_into(cg_dir.join("memory.stat"), &mut self.scratch) {
                self.scratch.as_str()
            } else {
                ""
            };
            (mem_total, mem_used, cached_bytes) =
                apply_cgroup_memory((mem_total, mem_used, cached_bytes), max_raw, cur_raw, stat_raw);
        }
        let memory = (mem_total, mem_used, (mem_total > 0).then_some(cached_bytes));
        let swap = compute_swap_stats(&mem);

        let disks = if read_into("/proc/self/mounts", &mut self.scratch) {
            scan_disks(&self.scratch, Path::new(SYS_BTRFS))
        } else {
            (0, 0, Vec::new())
        };
        let (disk_read, disk_write) = self.sample_disk_io(now);
        let network = self.sample_network(now);
        let sockets = read_socket_totals();
        let (cpu, cpu_iowait, cpu_steal) = self.sample_cpu();
        let (containers_running, containers_total, containers, gpus, smart) = self.ext.sample(now);
        let oom_kills = if read_into("/proc/vmstat", &mut self.scratch) {
            parse_oom_kills(&self.scratch)
        } else {
            None
        };

        Metrics {
            uptime: read_uptime_secs(),
            cpu,
            cpu_steal,
            cpu_iowait,
            load: read_loadavg(),
            disk_read,
            disk_write,
            procs: count_running_procs(),
            temp: sample_temperature(&self.temp_primary, &self.temp_secondary),
            containers_running,
            containers_total,
            containers,
            gpus,
            smart,
            oom_kills,
            ..Metrics::from_host(&self.ifaces, memory, swap, disks, network, sockets)
        }
    }

    fn sample_network(&mut self, now: Instant) -> (String, u64, u64, u64, u64) {
        if !read_into("/proc/net/dev", &mut self.scratch) {
            return self.net_rates.report(&self.boot_uuid, None, now);
        }
        let dev_text = std::mem::take(&mut self.scratch);
        let sys_net = Path::new(SYS_NET);
        let active: Vec<(&str, u64, u64)> = iter_net_dev(&dev_text)
            .filter(|(iface, ..)| {
                self.ifaces.includes_linux_cached(sys_net, iface, &mut self.iface_skip_cache)
            })
            .collect();
        let report = self.net_rates.report(&self.boot_uuid, Some(&active), now);
        self.scratch = dev_text;
        report
    }

    fn sample_cpu(&mut self) -> (f32, Option<f32>, Option<f32>) {
        let Some(cur) = read_cpu_counters() else {
            return (0.0, None, None);
        };
        let metrics = match self.prev_cpu {
            Some(prev) => compute_cpu_deltas(prev, cur),
            None => (0.0, Some(0.0), cur.steal.map(|_| 0.0)),
        };
        self.prev_cpu = Some(cur);
        metrics
    }

    fn sample_disk_io(&mut self, now: Instant) -> (Option<u64>, Option<u64>) {
        if !read_into("/proc/diskstats", &mut self.scratch) {
            return (None, None);
        }
        let raw_stats = std::mem::take(&mut self.scratch);
        let sys_block = Path::new(SYS_BLOCK);
        self.disk_stamp = self.disk_stamp.wrapping_add(1);
        let stamp = self.disk_stamp;
        let (mut seen, mut rd_delta, mut wr_delta) = (0usize, 0u64, 0u64);

        for (dev, rd, wr) in iter_diskstats(&raw_stats) {
            if !is_physical_disk(sys_block, dev, &mut self.phys_disk_cache) {
                continue;
            }
            seen += 1;
            if let Some(prev) = self.disk_history.get_mut(dev) {
                rd_delta = rd_delta.saturating_add(rd.saturating_sub(prev.read_sectors));
                wr_delta = wr_delta.saturating_add(wr.saturating_sub(prev.write_sectors));
                prev.read_sectors = rd;
                prev.write_sectors = wr;
                prev.stamp = stamp;
            } else {
                self.disk_history.insert(
                    dev.to_string(),
                    DiskIoState { read_sectors: rd, write_sectors: wr, stamp },
                );
            }
        }
        if self.disk_history.len() > seen {
            self.disk_history.retain(|_, st| st.stamp == stamp);
        }
        self.scratch = raw_stats;

        if seen == 0 {
            self.prev_disk_at = None;
            return (None, None);
        }
        let result = match self.prev_disk_at {
            Some(prev_t) => {
                let secs = now.saturating_duration_since(prev_t).as_secs_f64();
                if secs <= 0.0 {
                    (Some(0), Some(0))
                } else {
                    (
                        Some((rd_delta.saturating_mul(512) as f64 / secs) as u64),
                        Some((wr_delta.saturating_mul(512) as f64 / secs) as u64),
                    )
                }
            }
            None => (Some(0), Some(0)),
        };
        self.prev_disk_at = Some(now);
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::io::Read;
    use std::net::{IpAddr, Ipv6Addr};

    use super::super::{pick, round2, DiskMount};
    use super::arm_cpus::decode_arm_cpu;
    use super::mounts::{list_real_mountpoints, scan_disks_with, sum_mount_usage, VolumeStat};
    use super::sysfs::{
        count_socket_table, is_reportable_addr, parse_cpu_line, parse_sockstat, parse_transient_v6,
    };
    use super::*;

    struct ScopedDir(PathBuf);

    impl ScopedDir {
        fn create(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!("rp-agent-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for ScopedDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mem_pair(snap: &MemSnapshot) -> (u64, u64) {
        let (tot, used, _) = compute_mem_stats(snap, 0);
        (tot, used)
    }

    #[test]
    fn meminfo_and_swap_match_free_semantics() {
        let snap = parse_meminfo(
            "MemTotal: 4008884 kB\nMemFree: 602756 kB\nMemAvailable: 2947484 kB\n\
             Buffers: 129100 kB\nCached: 2351560 kB\nSReclaimable: 154008 kB\n\
             Shmem: 2176 kB\nSwapTotal: 1048572 kB\nSwapFree: 987264 kB\n",
        );
        let (tot, used, cached) = compute_mem_stats(&snap, 0);
        assert_eq!(tot, 4_008_884 * 1024);
        assert_eq!(used, (4_008_884 - 2_947_484) * 1024);
        assert_eq!(cached, (129_100 + 2_351_560 + 154_008 - 2_176) * 1024);
        assert!(used + cached <= tot);
        assert_eq!(compute_swap_stats(&snap), (1_048_572 * 1024, (1_048_572 - 987_264) * 1024));

        let no_avail = parse_meminfo("MemTotal: 1000 kB\nMemFree: 200 kB\nBuffers: 100 kB\nCached: 300 kB\n");
        assert_eq!(mem_pair(&no_avail), (1000 * 1024, 400 * 1024));
        assert_eq!(mem_pair(&MemSnapshot::default()), (0, 0));

        let zero_avail = parse_meminfo("MemTotal: 1000 kB\nMemFree: 10 kB\nMemAvailable: 0 kB\nCached: 200 kB\n");
        assert_eq!(mem_pair(&zero_avail), (1000 * 1024, 1000 * 1024));

        let bogus_avail = parse_meminfo("MemTotal: 1000000 kB\nMemFree: 300000 kB\nMemAvailable: 1200000 kB\n");
        assert_eq!(mem_pair(&bogus_avail), (1_000_000 * 1024, 700_000 * 1024));
    }

    #[test]
    fn zfs_arc_and_cgroup_v2_adjust_memory_and_cpu() {
        let arc_raw = "header\nname type data\nc_min 4 1073741824\nsize 4 17179869184\n";
        let arc = parse_zfs_arc_shrinkable(arc_raw);
        assert_eq!(arc, 15 * 1024 * 1024 * 1024);

        let gib_kib = 1024 * 1024u64;
        let snap = parse_meminfo(&format!(
            "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\nBuffers: 0 kB\nCached: {} kB\nSReclaimable: 0 kB\nShmem: 0 kB\n",
            32 * gib_kib,
            8 * gib_kib,
            9 * gib_kib + 512 * 1024,
            2 * gib_kib
        ));
        let (tot, used, cached) = compute_mem_stats(&snap, arc);
        assert_eq!(tot, 32 * 1024 * 1024 * 1024);
        assert_eq!(used, (7 * 1024 + 512) * 1024 * 1024);
        assert_eq!(cached, 17 * 1024 * 1024 * 1024);

        let host = (64u64 << 30, 16u64 << 30, 8u64 << 30);
        assert_eq!(apply_cgroup_memory(host, "max\n", "1048576\n", ""), host);
        assert_eq!(apply_cgroup_memory(host, "9223372036854771712\n", "1048576\n", ""), host);
        let mib = 1u64 << 20;
        let stat = format!("anon {}\nfile {}\nslab_reclaimable {}\nshmem {}\n", 460 * mib, 200 * mib, 50 * mib, 10 * mib);
        assert_eq!(
            apply_cgroup_memory(host, &format!("{}\n", 2048 * mib), &format!("{}\n", 700 * mib), &stat),
            (2048 * mib, 460 * mib, 240 * mib)
        );
        assert_eq!(parse_cgroup_cpu_quota("max 100000\n", 16), 16);
        assert_eq!(parse_cgroup_cpu_quota("200000 100000\n", 16), 2);
        assert_eq!(parse_cgroup_cpu_quota("50000 100000\n", 16), 1);
        assert_eq!(parse_cgroup_cpu_quota("250000 100000\n", 16), 3);
        assert_eq!(parse_cgroup_cpu_quota("6400000 100000\n", 8), 8);
    }

    #[test]
    fn cpu_deltas_and_initial_sample_work() {
        let a = parse_cpu_line("cpu  100 0 50 800 30 0 0 20 0 0\n").unwrap();
        let b = parse_cpu_line("cpu  160 0 60 890 50 0 0 40 0 0\n").unwrap();
        assert!(parse_cpu_line("bad").is_none());
        let (busy, iow, stl) = compute_cpu_deltas(a, b);
        assert_eq!((round2(busy), iow.map(round2), stl.map(round2)), (45.0, Some(10.0), Some(10.0)));
        assert_eq!(compute_cpu_deltas(b, a).0, 0.0);
        assert_eq!(Collector::default().sample_cpu().0, 0.0);
    }

    #[test]
    fn physical_disks_and_temp_sensors_filter_correctly() {
        let dir = ScopedDir::create("blk-temp");
        let blk = dir.0.join("block");
        for whole in ["sda", "nvme0n1"] {
            fs::create_dir_all(blk.join(whole).join("device")).unwrap();
        }
        for part in ["sda1", "nvme0n1p1"] {
            fs::create_dir_all(blk.join(part).join("device")).unwrap();
            fs::write(blk.join(part).join("partition"), "1\n").unwrap();
        }
        let sample = "\
   7 0 loop0 10 0 8000 1 0 0 0 0 0 0 0\n\
 253 0 dm-0 10 0 8000 1 10 0 8000 1 0 0 0\n\
   8 0 sda 100 0 200 10 50 0 400 20 0 0 0\n\
   8 1 sda1 100 0 200 10 50 0 400 20 0 0 0\n\
 259 0 nvme0n1 100 0 300 10 50 0 600 20 0 0 0\n";
        let mut cache = HashMap::new();
        let got: Vec<_> = iter_diskstats(sample)
            .filter(|(n, ..)| is_physical_disk(&blk, n, &mut cache))
            .collect();
        assert_eq!(got, vec![("sda", 200, 400), ("nvme0n1", 300, 600)]);

        let thermal = dir.0.join("thermal");
        let hwmon = dir.0.join("hwmon");
        fs::create_dir_all(thermal.join("thermal_zone0")).unwrap();
        fs::write(thermal.join("thermal_zone0/type"), "acpitz\n").unwrap();
        fs::write(thermal.join("thermal_zone0/temp"), "35000\n").unwrap();
        fs::create_dir_all(thermal.join("thermal_zone1")).unwrap();
        fs::write(thermal.join("thermal_zone1/type"), "x86_pkg_temp\n").unwrap();
        fs::write(thermal.join("thermal_zone1/temp"), "250000\n").unwrap();
        let (p1, p2) = scan_temp_sensors(&thermal, &hwmon);
        assert_eq!(sample_temperature(&p1, &p2).map(round2), Some(35.0));

        fs::create_dir_all(hwmon.join("hwmon0")).unwrap();
        fs::write(hwmon.join("hwmon0/name"), "k10temp\n").unwrap();
        fs::write(hwmon.join("hwmon0/temp1_input"), "58250\n").unwrap();
        fs::write(hwmon.join("hwmon0/temp2_input"), "64750\n").unwrap();
        fs::write(hwmon.join("hwmon0/temp3_input"), "-50000\n").unwrap();
        let (p1, p2) = scan_temp_sensors(&thermal, &hwmon);
        assert_eq!(sample_temperature(&p1, &p2).map(round2), Some(64.75));
    }

    #[test]
    fn mounts_dedup_btrfs_zfs_shadowed_and_overlay() {
        let dir = ScopedDir::create("btrfs");
        let devs = dir.0.join("1111-2222/devices");
        fs::create_dir_all(&devs).unwrap();
        fs::write(devs.join("sdb1"), "").unwrap();
        fs::write(devs.join("sdc1"), "").unwrap();

        let table = "\
/dev/sda1 /boot/efi vfat rw 0 0\n\
/dev/sda2 / ext4 rw 0 0\n\
/dev/sdb1 /data btrfs rw,subvol=/@data 0 0\n\
/dev/sdc1 /backup btrfs rw,subvol=/@backup 0 0\n\
tank/root /tank zfs rw 0 0\n\
tank/vms /tank/vms zfs rw 0 0\n\
tank@snap /tank/.zfs/snapshot/snap zfs ro 0 0\n";
        let (gib, mib) = (1u64 << 30, 1u64 << 20);
        let (tot, used, list) = scan_disks_with(table, &dir.0, |mp| match mp {
            "/boot/efi" => Some(VolumeStat { total: 32 * mib, used: 8 * mib, avail: 24 * mib, fsid: 1 }),
            "/" => Some(VolumeStat { total: 40 * gib, used: 10 * gib, avail: 28 * gib, fsid: 2 }),
            "/data" | "/backup" => Some(VolumeStat { total: 500 * gib, used: 200 * gib, avail: 300 * gib, fsid: 99 }),
            "/tank" => Some(VolumeStat { total: 850 * gib, used: 50 * gib, avail: 800 * gib, fsid: 10 }),
            "/tank/vms" => Some(VolumeStat { total: 950 * gib, used: 150 * gib, avail: 800 * gib, fsid: 11 }),
            _ => None,
        });
        assert_eq!(tot, 32 * mib + 1540 * gib);
        assert_eq!(used, 8 * mib + 410 * gib);
        assert_eq!(
            list,
            vec![
                DiskMount { mount: "/".into(), fs: "ext4".into(), total: 40 * gib, used: 10 * gib },
                DiskMount { mount: "/data".into(), fs: "btrfs".into(), total: 500 * gib, used: 200 * gib },
                DiskMount { mount: "/tank".into(), fs: "zfs".into(), total: 1000 * gib, used: 200 * gib },
            ]
        );

        let shadowed = "/dev/vda1 / ext4 rw 0 0\n/dev/vdb1 /home ext4 rw 0 0\ntmpfs /home tmpfs ro 0 0\n";
        assert_eq!(list_real_mountpoints(shadowed), vec!["/"]);
        assert_eq!(shadowed_mounts(shadowed), vec!["/home"]);

        let host = "/dev/vda1 / ext4 rw 0 0\n/dev/vdb1 /home ext4 rw 0 0\n/dev/vdc1 /home/data ext4 rw 0 0\n";
        let own = "/dev/vda1 / ext4 rw 0 0\ntmpfs /home tmpfs ro 0 0\n";
        assert_eq!(hidden_mounts(host, own), vec!["/home", "/home/data"]);
        assert!(hidden_mounts(host, host).is_empty());

        for root in ["overlay / overlay rw 0 0", "fuse-overlayfs / fuse.fuse-overlayfs rw 0 0"] {
            assert_eq!(list_real_mountpoints(&format!("{root}\ntmpfs /etc/hosts tmpfs rw 0 0\n")), vec!["/"]);
        }
    }

    #[test]
    fn sockets_arm_cpus_containers_and_ifaces_behave_as_specified() {
        let v4 = "TCP: inuse 78 orphan 1 tw 7\nUDP: inuse 2\nUDPLITE: inuse 3\n";
        let v6 = "TCP6: inuse 5\nUDP6: inuse 4\nUDPLITE6: inuse 1\n";
        assert_eq!(parse_sockstat(v4, Some(v6)), Some((83, 10)));
        assert_eq!(parse_sockstat(v4, None), Some((78, 5)));
        assert_eq!(parse_sockstat("bad\n", None), None);

        let header = b" sl local rem st\n";
        let tw = b" 0: 0:0 0:0 06 ";
        let pad = vec![b'x'; READ_BUF_CAP * 3];
        let est = b"\n 1: 0:0 0:0 01";
        let stream = std::io::Cursor::new(header).chain(tw.as_slice()).chain(pad.as_slice()).chain(est.as_slice());
        assert_eq!(count_socket_table(stream, true).unwrap(), 1);

        let core = |imp: u32, part: u32| format!("processor\t: 0\nCPU implementer\t: {imp:#x}\nCPU part\t: {part:#x}\n");
        assert_eq!(decode_arm_cpu(&core(0x41, 0xd0c)).as_deref(), Some("Neoverse-N1"));
        assert_eq!(decode_arm_cpu(&[core(0x41, 0xd05), core(0x41, 0xd0b)].concat()).as_deref(), Some("Cortex-A55/Cortex-A76"));
        assert_eq!(decode_arm_cpu(&core(0xc0, 0xac5)).as_deref(), Some("Ampere"));
        assert_eq!(decode_arm_cpu(&core(0x99, 0xd0c)), None);

        let root = ScopedDir::create("virt");
        fs::create_dir_all(root.0.join("run/systemd")).unwrap();
        fs::write(root.0.join("run/systemd/container"), "lxc\n").unwrap();
        assert_eq!(detect_container(&root.0, "").as_deref(), Some("lxc"));
        assert_eq!(resolve_virtualization(None, "6.6.87.2-microsoft-standard-WSL2"), "wsl");

        let sys = ScopedDir::create("net");
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        fs::create_dir_all(sys.0.join("tun_p")).unwrap();
        fs::write(sys.0.join("tun_p/tun_flags"), "0x1001\n").unwrap();
        assert!(!is_reportable_addr(&sys.0, "tun_p", ip("203.0.113.8"), true));
        fs::create_dir_all(sys.0.join("vmbr0/brif/eno1")).unwrap();
        fs::create_dir_all(sys.0.join("eno1/device")).unwrap();
        assert!(is_reportable_addr(&sys.0, "vmbr0", ip("203.0.113.10"), true));

        let inet6 = "24098a1e3b4179f0a1b2c3d4e5f60718 02 40 00 01 eth0\n\
                     24098a1e3b4179f00211223344556677 02 40 00 00 eth0\n";
        let temp = parse_transient_v6(inet6);
        assert_eq!(temp, vec!["2409:8a1e:3b41:79f0:a1b2:c3d4:e5f6:718".parse::<Ipv6Addr>().unwrap()]);
        let addrs = [ip("2409:8a1e:3b41:79f0:a1b2:c3d4:e5f6:718"), ip("2409:8a1e:3b41:79f0:211:2233:4455:6677")];
        assert_eq!(pick(&addrs, &temp).1, "2409:8a1e:3b41:79f0:211:2233:4455:6677");

        let dev_table = "h1\nh2\neth0: 50 1 0 0 0 0 0 0 1000 2 0 0 0 0 0 0\neth1: 1008 1 0 0 0 0 0 0 60 2 0 0 0 0 0 0\npppoe-wan: 99 1 0 0 0 0 0 0 88 2 0 0 0 0 0 0\n";
        let sum_with = |spec: &str| {
            let f = Ifaces::parse(spec).unwrap();
            let rows: Vec<_> = iter_net_dev(dev_table).filter(|(n, ..)| f.includes_linux(Path::new("/nonexistent"), n)).collect();
            super::super::network::totals(&rows)
        };
        assert_eq!(sum_with(""), (1058, 1060));
        assert_eq!(sum_with("pppoe-wan"), (99, 88));
        assert_eq!(sum_with("-eth0"), (1008, 60));

        let mut cache = HashMap::new();
        fs::create_dir_all(sys.0.join("vx100")).unwrap();
        fs::write(sys.0.join("vx100/ifindex"), "13\n").unwrap();
        fs::write(sys.0.join("vx100/type"), "1\n").unwrap();
        fs::write(sys.0.join("vx100/uevent"), "DEVTYPE=vxlan\n").unwrap();
        assert!(is_counted_elsewhere_cached(&sys.0, "vx100", &mut cache));
        assert!(is_counted_elsewhere_cached(&sys.0, "vx100", &mut cache));
    }

    #[test]
    fn host_crosscheck_with_free_df_and_virt() {
        let mut collector = Collector::default();
        let sample = collector.collect();
        let run_tool = |bin: &str, args: &[&str]| -> String {
            let out = std::process::Command::new(bin).args(args).env("LC_ALL", "C").output().unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let free = run_tool("free", &["-b"]);
        let mut mem_cols = free.lines().nth(1).unwrap().split_whitespace().skip(1);
        assert_eq!(sample.mem_total, mem_cols.next().unwrap().parse::<u64>().unwrap());
        let free_used = mem_cols.next().unwrap().parse::<u64>().unwrap();
        assert!(sample.mem_used.abs_diff(free_used) < (64 << 20));

        let mut swap_cols = free.lines().nth(2).unwrap().split_whitespace().skip(1);
        assert_eq!(sample.swap_total, swap_cols.next().unwrap().parse::<u64>().unwrap());
        let swap_used_ref = swap_cols.next().unwrap().parse::<u64>().unwrap();
        assert!(sample.swap_used.abs_diff(swap_used_ref) < (1 << 20));

        let (root_tot, root_used) = sum_mount_usage(&["/".to_string()]);
        let df = run_tool("df", &["-B1", "--output=size,used", "/"]);
        let mut df_cols = df.lines().nth(1).unwrap().split_whitespace();
        assert_eq!(root_tot, df_cols.next().unwrap().parse::<u64>().unwrap());
        assert!(root_used.abs_diff(df_cols.next().unwrap().parse::<u64>().unwrap()) < (64 << 20));

        let virt_out = std::process::Command::new("systemd-detect-virt").output().unwrap();
        let virt_raw = String::from_utf8_lossy(&virt_out.stdout);
        let expected = match virt_raw.trim() {
            "microsoft" => "hyper-v",
            "oracle" => "virtualbox",
            "amazon" | "google" => "kvm",
            other => other,
        };
        let mounts_raw = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let kernel_raw = read_trim("/proc/sys/kernel/osrelease").unwrap_or_default();
        assert_eq!(resolve_virtualization(detect_container(Path::new("/"), &mounts_raw), &kernel_raw), expected);
    }
}
