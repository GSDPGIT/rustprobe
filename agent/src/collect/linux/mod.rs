//! Linux host telemetry collector combining `/proc`, `/sys`, `statvfs`, and
//! cached container/GPU/S.M.A.R.T. probes (`linux_ext`).

mod arm_cpus;
mod mounts;
mod sysfs;

use std::{collections::HashMap, fs, path::Path, time::Instant};

use super::linux_ext::{collect_in_background, ExtSnapshot};
use super::refresh::Background;
use super::{accumulate, skip_iface, CounterWindow, DiskInventory, Facts, Ifaces, Metrics, Readings, Storage};

pub use mounts::{hidden_mounts, shadowed_mounts, unreadable_mounts};
pub(super) use sysfs::{read_into, read_small_str, read_trim};

use mounts::scan_disks;
use sysfs::{
    apply_cgroup_memory, collect_host_addresses,
    count_running_procs, detect_container, is_counted_elsewhere,
    is_counted_elsewhere_cached, is_physical_disk, is_stacked_iface, iter_diskstats, iter_net_dev,
    locate_cgroup_dir, parse_cgroup_cpu_quota, parse_meminfo, parse_oom_kills,
    parse_zfs_arc_shrinkable, read_cpu_counters, read_cpu_model_and_cores, read_loadavg,
    read_os_pretty_name, read_socket_totals, read_uptime_secs, resolve_virtualization,
    TemperatureSources, READ_BUF_CAP, SYS_BLOCK,
    SYS_BTRFS, SYS_HWMON, SYS_NET, SYS_THERMAL,
};

type LinkCache = HashMap<String, (u32, bool)>;

// Both interface enumeration and throughput accounting must use exactly
// the same selection rule. Only periodic samples retain classification.
fn selected_links<'a, 's>(
    table: &'a str, spec: &'s Ifaces, sys: &'s Path, mut cache: Option<&'s mut LinkCache>,
) -> impl Iterator<Item = (&'a str, u64, u64)> + 's where 'a: 's {
    iter_net_dev(table).filter(move |(name, ..)| {
        match spec.matches_explicit(name) {
            Some(include) => include,
            None if skip_iface(name) || is_stacked_iface(name) => false,
            None => match cache.as_deref_mut() {
                Some(saved) => !is_counted_elsewhere_cached(sys, name, saved),
                None => !is_counted_elsewhere(sys, name),
            },
        }
    })
}

pub(super) struct Driver {
    in_container: bool,
    sensors: TemperatureSources,
    scratch: String,
    iface_skip_cache: LinkCache,
    disk_io: CounterWindow,
    phys_disk_cache: HashMap<String, ((), bool)>,
    ext: Background<ExtSnapshot>,
}

impl Driver {
    pub(super) fn init() -> (Self, String, Facts) {
        let mut scratch = String::with_capacity(READ_BUF_CAP);
        let boot_uuid = read_trim("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let os_label = read_os_pretty_name();
        let kernel_release =
            read_trim("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".to_string());
        let mounts_slice = read_into("/proc/self/mounts", &mut scratch).unwrap_or_default();
        let container_kind = detect_container(Path::new("/"), mounts_slice);
        let in_container = container_kind.is_some();
        let virt_label = resolve_virtualization(container_kind, &kernel_release);

        let (cpu_model, raw_cores) = read_cpu_model_and_cores(&mut scratch);
        let cpu_cores = in_container.then(locate_cgroup_dir).flatten()
            .and_then(|dir| read_into(dir.join("cpu.max"), &mut scratch))
            .map_or(raw_cores, |limit| parse_cgroup_cpu_quota(limit, raw_cores));
        let sensors = TemperatureSources::scan(Path::new(SYS_THERMAL), Path::new(SYS_HWMON));
        scratch.clear();

        let identity = Facts::host(os_label, kernel_release, virt_label, cpu_model, cpu_cores);
        let driver = Self {
            in_container,
            sensors,
            scratch,
            iface_skip_cache: HashMap::new(),
            disk_io: CounterWindow::default(),
            phys_disk_cache: HashMap::new(),
            ext: collect_in_background(raw_cores),
        };
        (driver, boot_uuid, identity)
    }

    pub(super) fn interface_names(ifaces: &Ifaces) -> Vec<String> {
        let content = fs::read_to_string("/proc/net/dev").unwrap_or_default();
        selected_links(&content, ifaces, Path::new(SYS_NET), None).map(|(name, ..)| name.to_owned()).collect()
    }

    pub(super) fn capacity_sample(&mut self, inventory: DiskInventory) -> Storage {
        let mem = read_into("/proc/meminfo", &mut self.scratch).map(parse_meminfo).unwrap_or_default();
        let (total, used, cache) = if self.in_container {
            let host = mem.usage(0);
            locate_cgroup_dir().map_or(host, |dir| {
                let mut max = [0; 64];
                let mut cur = [0; 64];
                let limit = read_small_str(dir.join("memory.max"), &mut max).unwrap_or_default();
                let current = read_small_str(dir.join("memory.current"), &mut cur).unwrap_or_default();
                let stat = read_into(dir.join("memory.stat"), &mut self.scratch).unwrap_or_default();
                apply_cgroup_memory(host, limit, current, stat)
            })
        } else {
            let arc = read_into("/proc/spl/kstat/zfs/arcstats", &mut self.scratch)
                .map_or(0, parse_zfs_arc_shrinkable);
            mem.usage(arc)
        };
        let disks = read_into("/proc/self/mounts", &mut self.scratch)
            .map(|mounts| scan_disks(mounts, Path::new(SYS_BTRFS), inventory))
            .unwrap_or_default();
        Storage {
            memory: (total, used, (total > 0).then_some(cache)),
            swap: mem.swap,
            disks,
        }
    }

    pub(super) fn local_identity() -> ((String, String), String) {
        (
            collect_host_addresses(),
            read_trim("/proc/sys/kernel/hostname").unwrap_or_else(|| "unknown".to_string()),
        )
    }

    pub(super) fn sample(&mut self, ifaces: &Ifaces, now: Instant, frame: &mut Metrics) -> Readings<&str> {
        let storage = self.capacity_sample(DiskInventory::default());
        (frame.disk_read, frame.disk_write) = self.sample_disk_io(now);
        let sockets = read_socket_totals();
        let cpu = read_cpu_counters();
        self.ext.read().project(frame);
        frame.oom_kills = read_into("/proc/vmstat", &mut self.scratch).and_then(parse_oom_kills);
        frame.uptime = read_uptime_secs();
        frame.load = read_loadavg();
        frame.procs = count_running_procs();
        frame.temp = self.sensors.peak();

        // Borrow names from the final read of this poll, without copying /proc.
        let links = read_into("/proc/net/dev", &mut self.scratch)
            .map(|text| selected_links(text, ifaces, Path::new(SYS_NET), Some(&mut self.iface_skip_cache)).collect());
        Readings { cpu, links, sockets, storage }
    }

    fn sample_disk_io(&mut self, now: Instant) -> (Option<u64>, Option<u64>) {
        let table = read_into("/proc/diskstats", &mut self.scratch);
        let Some(rows) = table.map(iter_diskstats) else { return (None, None) };
        let mut delta = [0, 0];
        let cache = &mut self.phys_disk_cache;
        for (dev, read, write) in rows.filter(|(dev, ..)| is_physical_disk(Path::new(SYS_BLOCK), dev, cache)) {
            let sectors = [read, write];
            if let Some(prior) = self.disk_io.record(dev, sectors) {
                accumulate(&mut delta, sectors, prior);
            }
        }
        let [read, write] = self.disk_io.rates(now, delta, 512);
        let active = !self.disk_io.devices.is_empty();
        (active.then_some(read), active.then_some(write))
    }
}

scenarios! {
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    shared {
        use std::{io::Read, net::Ipv6Addr};

        use super::super::{round2, Addresses, Collector, DiskMount};
        use super::arm_cpus::decode_arm_cpu;
        use super::mounts::{list_real_mountpoints, scan_disks_with, sum_mount_usage, VolumeStat};
        use super::sysfs::{
            count_socket_table, is_reportable_addr, parse_cpu_line, parse_sockstat, parse_transient_v6, MemSnapshot,
        };

        use crate::scratch::TempDir;

        fn meminfo(rows: &[(&str, u64)]) -> MemSnapshot {
            let text: String = rows.iter().map(|(field, kb)| format!("{field}: {kb} kB\n")).collect();
            parse_meminfo(&text)
        }
    }

    @check {
        meminfo_and_swap_match_free_semantics {
            let snap = meminfo(&[
                ("MemTotal", 4_008_884), ("MemFree", 602_756), ("MemAvailable", 2_947_484),
                ("Buffers", 129_100), ("Cached", 2_351_560), ("SReclaimable", 154_008),
                ("Shmem", 2_176), ("SwapTotal", 1_048_572), ("SwapFree", 987_264),
            ]);
            let (tot, used, cached) = snap.usage(0);
            assert_eq!(tot, 4_008_884 * 1024);
            assert_eq!(used, (4_008_884 - 2_947_484) * 1024);
            assert_eq!(cached, (129_100 + 2_351_560 + 154_008 - 2_176) * 1024);
            assert!(used + cached <= tot);
            assert_eq!(snap.swap, (1_048_572 * 1024, (1_048_572 - 987_264) * 1024));

            for (sample, expected) in [
                (meminfo(&[("MemTotal", 1000), ("MemFree", 200), ("Buffers", 100), ("Cached", 300)]), (1000, 400)),
                (MemSnapshot::default(), (0, 0)),
                (meminfo(&[("MemTotal", 1000), ("MemFree", 10), ("MemAvailable", 0), ("Cached", 200)]), (1000, 1000)),
                (meminfo(&[("MemTotal", 1_000_000), ("MemFree", 300_000), ("MemAvailable", 1_200_000)]), (1_000_000, 700_000)),
            ] {
                let (total, used, _) = sample.usage(0);
                assert_eq!((total, used), (expected.0 * 1024, expected.1 * 1024));
            }
        }

        zfs_arc_and_cgroup_v2_adjust_memory_and_cpu {
            let arc_raw = "header\nname type data\nc_min 4 1073741824\nsize 4 17179869184\n";
            let arc = parse_zfs_arc_shrinkable(arc_raw);
            assert_eq!(arc, 15 * 1024 * 1024 * 1024);

            let mib = 1u64 << 20;
            let gib = mib * 1024;
            let snap = meminfo(&[
                ("MemTotal", 32 * gib / 1024), ("MemFree", 8 * gib / 1024),
                ("MemAvailable", (9 * gib + 512 * mib) / 1024), ("Buffers", 0),
                ("Cached", 2 * gib / 1024), ("SReclaimable", 0), ("Shmem", 0),
            ]);
            assert_eq!(snap.usage(arc), (32 * gib, 7 * gib + 512 * mib, 17 * gib));

            let host = (64u64 << 30, 16u64 << 30, 8u64 << 30);
            assert_eq!(apply_cgroup_memory(host, "max\n", "1048576\n", ""), host);
            assert_eq!(apply_cgroup_memory(host, "9223372036854771712\n", "1048576\n", ""), host);
            let mut stat = String::new();
            for (key, units) in [("anon", 460u64), ("file", 200), ("slab_reclaimable", 50), ("shmem", 10)] {
                stat.push_str(&format!("{key} {}\n", units * mib));
            }
            let field = |n: u64| format!("{}\n", n * mib);
            let limited = apply_cgroup_memory(host, &field(2048), &field(700), &stat);
            assert_eq!(limited, (2048 * mib, 460 * mib, 240 * mib));
            for (quota, cores, expected) in [("max", 16, 16), ("200000", 16, 2), ("50000", 16, 1), ("250000", 16, 3), ("6400000", 8, 8)] {
                let max = format!("{quota} 100000\n");
                assert_eq!(parse_cgroup_cpu_quota(&max, cores), expected, "{quota}");
            }
        }

        cpu_deltas_and_initial_sample_work {
            let a = parse_cpu_line("cpu  100 0 50 800 30 0 0 20 0 0\n").unwrap();
            let b = parse_cpu_line("cpu  160 0 60 890 50 0 0 40 0 0\n").unwrap();
            assert!(parse_cpu_line("bad").is_none());
            let (busy, iow, stl) = b.delta(a);
            assert_eq!((round2(busy), iow.map(round2), stl.map(round2)), (45.0, Some(10.0), Some(10.0)));
            assert_eq!(a.delta(b).0, 0.0);
            let mut collector = Collector::new(Ifaces::default());
            assert_eq!(collector.collect().cpu, 0.0);
            let mut baseline = None;
            assert_eq!(super::super::CpuSample::advance(&mut baseline, Some(a)), (0.0, Some(0.0), Some(0.0)));
            assert_eq!(super::super::CpuSample::advance(&mut baseline, None), (0.0, None, None));
            assert_eq!(super::super::CpuSample::advance(&mut baseline, Some(b)), (busy, iow, stl));
        }

        host_crosscheck_with_free_df_and_virt {
            let mut collector = Collector::new(Ifaces::default());
            let sample = collector.collect();
            let verify = |bin: &str, args: &[&str], rows: &[(u64, u64, u64)], skip| {
                let out = std::process::Command::new(bin).args(args).env("LC_ALL", "C").output().unwrap();
                assert!(out.status.success());
                let text = String::from_utf8_lossy(&out.stdout);
                let mut lines = text.lines().skip(1);
                for &(total, used, tolerance) in rows {
                    let mut fields = lines.next().unwrap().split_whitespace().skip(skip);
                    let mut bytes = || fields.next().unwrap().parse::<u64>().unwrap();
                    assert_eq!(total, bytes(), "{bin}");
                    assert!(used.abs_diff(bytes()) < tolerance, "{bin}");
                }
            };
            verify("free", &["-b"], &[
                (sample.mem_total, sample.mem_used, 64 << 20),
                (sample.swap_total, sample.swap_used, 1 << 20),
            ], 1);
            let (size, used) = sum_mount_usage(&["/".to_string()]);
            verify("df", &["-B1", "--output=size,used", "/"], &[(size, used, 64 << 20)], 0);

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

    @check(dir = crate::scratch::TempDir::new("blk-temp")) {
        physical_disks_and_temp_sensors_filter_correctly {
            let blk = dir.0.join("block");
            // Each row models both sysfs topology and the associated diskstats entry.
            let mut sample = String::new();
            for (major, minor, name, physical, partition, reads, writes) in [
                (7, 0, "loop0", false, false, 8000, 0),
                (253, 0, "dm-0", false, false, 8000, 8000),
                (8, 0, "sda", true, false, 200, 400),
                (8, 1, "sda1", true, true, 200, 400),
                (259, 0, "nvme0n1", true, false, 300, 600),
                (259, 1, "nvme0n1p1", true, true, 300, 600),
            ] {
                let path = blk.join(name);
                if physical {
                    fs::create_dir_all(path.join("device"))?;
                }
                if partition {
                    fs::write(path.join("partition"), "1\n")?;
                }
                sample.push_str(&format!("{major} {minor} {name} 100 0 {reads} 10 50 0 {writes} 20 0 0 0\n"));
            }
            let mut devices = HashMap::new();
            let got: Vec<_> = iter_diskstats(&sample)
                .filter(|(n, ..)| is_physical_disk(&blk, n, &mut devices))
                .collect();
            assert_eq!(got, vec![("sda", 200, 400), ("nvme0n1", 300, 600)]);

            let thermal = dir.0.join("thermal");
            let hwmon = dir.0.join("hwmon");
            let sample = || TemperatureSources::scan(&thermal, &hwmon).peak().map(round2);
            for (index, kind, value) in [(0, "acpitz", "35000"), (1, "x86_pkg_temp", "250000")] {
                dir.write(&format!("thermal/thermal_zone{index}/type"), format!("{kind}\n"));
                dir.write(&format!("thermal/thermal_zone{index}/temp"), format!("{value}\n"));
            }
            assert_eq!(sample(), Some(35.0));

            dir.write("hwmon/hwmon0/name", "k10temp\n");
            for (i, milli) in [58250, 64750, -50000].into_iter().enumerate() {
                dir.write(&format!("hwmon/hwmon0/temp{}_input", i + 1), format!("{milli}\n"));
            }
            assert_eq!(sample(), Some(64.75));
        }
    }

    @check(dir = crate::scratch::TempDir::new("btrfs")) {
        mounts_dedup_btrfs_zfs_shadowed_and_overlay {
            dir.write("1111-2222/devices/sdb1", "");
            dir.write("1111-2222/devices/sdc1", "");

            let (gib, mib) = (1u64 << 30, 1u64 << 20);
            let mut table = String::new();
            let mut stats = HashMap::new();
            let mut mount = |dev: &str, path: &str, fs: &str, unit: u64, [total, used, avail, fsid]: [u64; 4]| {
                table.push_str(&format!("{dev} {path} {fs} 0 0\n"));
                stats.insert(path.to_owned(), VolumeStat {
                    total: total * unit,
                    used: used * unit,
                    avail: avail * unit,
                    fsid,
                });
            };
            mount("/dev/sda1", "/boot/efi", "vfat rw", mib, [32, 8, 24, 1]);
            mount("/dev/sda2", "/", "ext4 rw", gib, [40, 10, 28, 2]);
            mount("/dev/sdb1", "/data", "btrfs rw,subvol=/@data", gib, [500, 200, 300, 99]);
            mount("/dev/sdc1", "/backup", "btrfs rw,subvol=/@backup", gib, [500, 200, 300, 99]);
            mount("tank/root", "/tank", "zfs rw", gib, [850, 50, 800, 10]);
            mount("tank/vms", "/tank/vms", "zfs rw", gib, [950, 150, 800, 11]);
            table.push_str("tank@snap /tank/.zfs/snapshot/snap zfs ro 0 0\n");
            let DiskInventory { total: tot, used, visible: list, .. } =
                scan_disks_with(&table, &dir.0, DiskInventory::default(), |mp| stats.get(mp).copied());
            assert_eq!(tot, 32 * mib + 1540 * gib);
            assert_eq!(used, 8 * mib + 410 * gib);
            let expected = [
                ("/", "ext4", 40, 10),
                ("/data", "btrfs", 500, 200),
                ("/tank", "zfs", 1000, 200),
            ];
            assert_eq!(list, expected.map(|(mount, fs, total, used)| DiskMount {
                mount: mount.into(),
                fs: fs.into(),
                total: total * gib,
                used: used * gib,
            }));

            let root = "/dev/vda1 / ext4 rw 0 0\n";
            let home = "/dev/vdb1 /home ext4 rw 0 0\n";
            let tmp = "tmpfs /home tmpfs ro 0 0\n";
            let shadowed = [root, home, tmp].concat();
            assert_eq!(list_real_mountpoints(&shadowed), vec!["/"]);
            assert_eq!(shadowed_mounts(&shadowed), vec!["/home"]);

            let host = [root, home, "/dev/vdc1 /home/data ext4 rw 0 0\n"].concat();
            let own = [root, tmp].concat();
            for (table, hidden) in [(&own, vec!["/home", "/home/data"]), (&host, vec![])] {
                assert_eq!(hidden_mounts(&host, table), hidden);
            }

            for (dev, kind) in [("overlay", "overlay"), ("fuse-overlayfs", "fuse.fuse-overlayfs")] {
                let table = format!("{dev} / {kind} rw 0 0\ntmpfs /etc/hosts tmpfs rw 0 0\n");
                assert_eq!(list_real_mountpoints(&table), vec!["/"]);
            }
        }
    }

    @check(root = crate::scratch::TempDir::new("virt")) {
        sockets_arm_cpus_containers_and_ifaces_behave_as_specified {
            let v4 = "TCP: inuse 78 orphan 1 tw 7\nUDP: inuse 2\nUDPLITE: inuse 3\n";
            let v6 = "TCP6: inuse 5\nUDP6: inuse 4\nUDPLITE6: inuse 1\n";
            assert_eq!(parse_sockstat(v4, Some(v6)), Some((83, 10)));
            assert_eq!(parse_sockstat(v4, None), Some((78, 5)));
            let repeated = "TCP: inuse x\nTCP: inuse 7\nTCP: inuse 2\nUDP: inuse 4294967295";
            assert_eq!(parse_sockstat(repeated, Some(v6)), Some((12, u32::MAX)));
            assert_eq!(parse_sockstat("bad\n", None), None);

            let header = b" sl local rem st\n";
            let tw = b" 0: 0:0 0:0 06 ";
            let pad = vec![b'x'; READ_BUF_CAP * 3];
            let est = b"\n 1: 0:0 0:0 01";
            let stream = std::io::Cursor::new(header).chain(tw.as_slice()).chain(pad.as_slice()).chain(est.as_slice());
            assert_eq!(count_socket_table(stream, true).unwrap(), 1);

            let core = |imp: u32, part: u32| format!("processor\t: 0\nCPU implementer\t: {imp:#x}\nCPU part\t: {part:#x}\n");
            for (cpuinfo, model) in [
                (core(0x41, 0xd0c), Some("Neoverse-N1")),
                ([core(0x41, 0xd05), core(0x41, 0xd0b)].concat(), Some("Cortex-A55/Cortex-A76")),
                (core(0xc0, 0xac5), Some("Ampere")),
                (core(0x99, 0xd0c), None),
            ] {
                assert_eq!(decode_arm_cpu(&cpuinfo).as_deref(), model);
            }

            root.write("run/systemd/container", "lxc\n");
            assert_eq!(detect_container(&root.0, "").as_deref(), Some("lxc"));
            assert_eq!(resolve_virtualization(None, "6.6.87.2-microsoft-standard-WSL2"), "wsl");

            let sys = TempDir::new("net");
            sys.write("tun_p/tun_flags", "0x1001\n");
            assert!(!is_reportable_addr(&sys.0, "tun_p", "203.0.113.8".parse().unwrap()));
            fs::create_dir_all(sys.0.join("vmbr0/brif/eno1")).unwrap();
            fs::create_dir_all(sys.0.join("eno1/device")).unwrap();
            assert!(is_reportable_addr(&sys.0, "vmbr0", "203.0.113.10".parse().unwrap()));

            let temporary = "2409:8a1e:3b41:79f0:a1b2:c3d4:e5f6:718".parse::<Ipv6Addr>().unwrap();
            let permanent = "2409:8a1e:3b41:79f0:211:2233:4455:6677".parse::<Ipv6Addr>().unwrap();
            let table = [(temporary, "01"), (permanent, "00")].map(|(address, flags)| {
                format!("{:032x} 02 40 00 {flags} eth0\n", u128::from(address))
            });
            let temp = parse_transient_v6(&table.concat());
            assert_eq!(temp, vec![temporary]);
            let mut chosen = Addresses::default();
            for address in [temporary, permanent] {
                chosen.consider(address.into(), &temp);
            }
            assert_eq!(chosen.finish().1, permanent.to_string());

            let dev_table = "h1\nh2\neth0: 50 1 0 0 0 0 0 0 1000 2 0 0 0 0 0 0\neth1: 1008 1 0 0 0 0 0 0 60 2 0 0 0 0 0 0\npppoe-wan: 99 1 0 0 0 0 0 0 88 2 0 0 0 0 0 0\n";
            for (spec, expected) in [
                ("", (1058, 1060)),
                ("pppoe-wan", (99, 88)),
                ("-eth0", (1008, 60)),
            ] {
                let f = Ifaces::parse(spec).unwrap();
                let rows = selected_links(dev_table, &f, Path::new("/nonexistent"), None).collect::<Vec<_>>();
                let mut tracker = super::super::NetRateTracker::default();
                let (_, rx, tx, _, _) = tracker.report("boot", Some(&rows), Instant::now());
                assert_eq!((rx, tx), expected, "{spec}");
            }

            let mut cache = LinkCache::default();
            sys.write("vx100/ifindex", "13\n");
            sys.write("vx100/type", "1\n");
            sys.write("vx100/uevent", "DEVTYPE=vxlan\n");
            assert!(is_counted_elsewhere_cached(&sys.0, "vx100", &mut cache));
            assert!(is_counted_elsewhere_cached(&sys.0, "vx100", &mut cache));
        }
    }
}
