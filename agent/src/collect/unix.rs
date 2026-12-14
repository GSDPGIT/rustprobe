//! Native macOS & FreeBSD collector (`#[cfg(any(target_os = "macos", target_os = "freebsd"))]`)
//! built directly on `libc` (`sysctl`, Mach `host_statistics64`, `getmntinfo`, `getifaddrs`).

#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::net::IpAddr;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
use super::macos_ext::MacExtCollector;
use super::{
    cpu_percent, lends_address, pick, CpuSample, DiskMount, Facts, HostInfo, Ifaces, Metrics,
    NetRateTracker, MAX_DISK_MOUNTS, MIN_DISK_MOUNT_BYTES,
};

/// Virtual / pseudo interface prefixes skipped on Darwin & FreeBSD when `--iface` is unset.
const BSD_SKIP_IFACES: &[&str] = &[
    "lo",
    "gif",
    "stf",
    "utun",
    "awdl",
    "llw",
    "bridge",
    "ap",
    "anpi",
    "vmenet",
    "feth",
    "pktap",
    "ipsec",
    "wg",
    "tun",
    "tap",
    "tailscale",
    "docker",
    "vboxnet",
    "vmnet",
    "epair",
];

/// Non-storage / virtual filesystem types excluded from `disks` and totals.
const BSD_SKIP_FSTYPES: &[&str] = &[
    "devfs",
    "autofs",
    "nullfs",
    "procfs",
    "fdescfs",
    "linprocfs",
    "linsysfs",
    "tmpfs",
    "volfs",
    "cd9660",
    "nfs",
    "smbfs",
    "webdav",
    "fusefs",
];

pub struct Collector {
    ifaces: Ifaces,
    raw_boot_id: String,
    boot_sec: u64,
    host: HostInfo,
    page_size: u64,
    prev_cpu: Option<CpuSample>,
    net_tracker: NetRateTracker,
    /// Cached Mach host port so `mach_host_self()` is acquired once instead of leaking send rights.
    #[cfg(target_os = "macos")]
    #[allow(deprecated)]
    mach_host: libc::mach_port_t,
    /// Tracks 32-bit `if_data` byte counter wraparounds on macOS (`prev_rx32, prev_tx32, acc_rx64, acc_tx64`).
    #[cfg(target_os = "macos")]
    wrap_counters: HashMap<String, (u32, u32, u64, u64)>,
    #[cfg(target_os = "macos")]
    ext: MacExtCollector,
}

impl Collector {
    pub fn new(ifaces: Ifaces) -> Self {
        let boot_sec = read_boottime_sec();
        let raw_boot_id = format!("bsd-{boot_sec}");
        let (os, kernel) = unix_os_and_kernel();
        let (cpu_name, cpu_cores) = unix_cpu_info();
        let virt = unix_virt();
        let page_size = query_page_size();
        #[cfg(target_os = "macos")]
        #[allow(deprecated)]
        let mach_host = unsafe { libc::mach_host_self() };

        Self {
            ifaces,
            raw_boot_id,
            boot_sec,
            host: HostInfo { os, kernel, virt, cpu_name, cpu_cores },
            page_size,
            prev_cpu: None,
            net_tracker: NetRateTracker::default(),
            #[cfg(target_os = "macos")]
            mach_host,
            #[cfg(target_os = "macos")]
            wrap_counters: HashMap::new(),
            #[cfg(target_os = "macos")]
            ext: MacExtCollector::new(),
        }
    }

    pub fn counted_ifaces(&self) -> Vec<String> {
        raw_link_counters(&self.ifaces).into_iter().map(|(name, _, _)| name).collect()
    }

    pub fn capacities(&self) -> [(&'static str, u64); 3] {
        #[cfg(target_os = "macos")]
        let (mem_total, _, _) = read_memory(self.mach_host, self.page_size);
        #[cfg(target_os = "freebsd")]
        let (mem_total, _, _) = read_memory(self.page_size);
        let (swap_total, _) = read_swap();
        let (disk_total, _, _) = scan_bsd_mounts();
        [("mem_total", mem_total), ("swap_total", swap_total), ("disk_total", disk_total)]
    }

    pub fn facts(&self) -> Facts {
        self.host.facts(bsd_addresses(), bsd_hostname())
    }

    pub fn collect(&mut self) -> Metrics {
        let now = Instant::now();
        #[cfg(target_os = "macos")]
        let ticks = read_cpu_ticks(self.mach_host);
        #[cfg(target_os = "freebsd")]
        let ticks = read_cpu_ticks();
        let cpu = cpu_percent(&mut self.prev_cpu, ticks);
        let load = read_loadavg();
        #[cfg(target_os = "macos")]
        let memory = read_memory(self.mach_host, self.page_size);
        #[cfg(target_os = "freebsd")]
        let memory = read_memory(self.page_size);
        let swap = read_swap();
        let disks = scan_bsd_mounts();

        let iface_rows = self.monotonic_link_counters();
        let borrowed: Vec<(&str, u64, u64)> =
            iface_rows.iter().map(|(n, rx, tx)| (n.as_str(), *rx, *tx)).collect();
        let network = self.net_tracker.report(&self.raw_boot_id, Some(&borrowed), now);
        let sockets = bsd_socket_counts();
        let procs = bsd_proc_count();
        let now_unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let uptime = now_unix.saturating_sub(self.boot_sec).max(1);

        #[cfg(target_os = "macos")]
        let (gpus, smart, temp) = self.ext.sample(now);
        #[cfg(target_os = "freebsd")]
        let (gpus, smart, temp) = Default::default();

        Metrics {
            uptime,
            cpu,
            load,
            procs,
            temp,
            gpus,
            smart,
            ..Metrics::from_host(&self.ifaces, memory, swap, disks, network, sockets)
        }
    }

    #[cfg(target_os = "macos")]
    fn monotonic_link_counters(&mut self) -> Vec<(String, u64, u64)> {
        let raw = raw_link_counters(&self.ifaces);
        let mut out = Vec::with_capacity(raw.len());
        for (name, rx64, tx64) in raw {
            let (rx32, tx32) = (rx64 as u32, tx64 as u32);
            let entry = self
                .wrap_counters
                .entry(name.clone())
                .or_insert((rx32, tx32, u64::from(rx32), u64::from(tx32)));
            let drx = rx32.wrapping_sub(entry.0);
            let dtx = tx32.wrapping_sub(entry.1);
            entry.0 = rx32;
            entry.1 = tx32;
            entry.2 = entry.2.saturating_add(u64::from(drx));
            entry.3 = entry.3.saturating_add(u64::from(dtx));
            out.push((name, entry.2, entry.3));
        }
        out
    }

    #[cfg(target_os = "freebsd")]
    fn monotonic_link_counters(&mut self) -> Vec<(String, u64, u64)> {
        raw_link_counters(&self.ifaces)
    }
}

fn sysctl_str(name: &CStr) -> Option<String> {
    let mut len: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 || len > 1024 {
        return None;
    }
    let mut buf = vec![0u8; len + 1];
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let end = buf[..len.min(buf.len())].iter().position(|&b| b == 0).unwrap_or(len.min(buf.len()));
    let s = String::from_utf8_lossy(&buf[..end]).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut buf = [0u8; 8];
    let mut len: libc::size_t = buf.len();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    match len {
        8 => Some(u64::from_ne_bytes(buf)),
        4 => {
            let b4 = [buf[0], buf[1], buf[2], buf[3]];
            Some(u64::from(u32::from_ne_bytes(b4)))
        }
        _ => None,
    }
}

fn query_page_size() -> u64 {
    if let Some(ps) = sysctl_u64(c"hw.pagesize").filter(|&v| v > 0) {
        return ps;
    }
    let sc = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(sc).ok().filter(|&v| v > 0).unwrap_or(4096)
}

fn read_boottime_sec() -> u64 {
    let mut mib: [c_int; 2] = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size: libc::size_t = std::mem::size_of::<libc::timeval>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut tv).cast::<c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        u64::try_from(tv.tv_sec).unwrap_or(0)
    } else {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs().saturating_sub(1))
    }
}

fn read_loadavg() -> [f32; 3] {
    let mut avg = [0.0f64; 3];
    let got = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    if got >= 3 {
        [avg[0] as f32, avg[1] as f32, avg[2] as f32]
    } else {
        [0.0; 3]
    }
}

#[cfg(target_os = "macos")]
impl Drop for Collector {
    #[allow(deprecated)]
    fn drop(&mut self) {
        extern "C" {
            fn mach_port_deallocate(
                task: libc::mach_port_t,
                name: libc::mach_port_t,
            ) -> libc::kern_return_t;
        }
        if self.mach_host != 0 {
            unsafe {
                let _ = mach_port_deallocate(libc::mach_task_self(), self.mach_host);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn read_cpu_ticks(host_port: libc::mach_port_t) -> Option<CpuSample> {
    // Prefer per-CPU `host_processor_info(PROCESSOR_CPU_LOAD_INFO)` over
    // `host_statistics(HOST_CPU_LOAD_INFO)`: XNU caches the latter for 1s
    // (`HOST_STATISTICS_TIME_WINDOW`) for unprivileged callers, causing
    // back-to-back samples within 1s to read identical ticks and report 0%.
    const PROCESSOR_CPU_LOAD_INFO: libc::c_int = 2;
    const CPU_STATE_MAX: usize = 4;

    extern "C" {
        fn host_processor_info(
            host: libc::mach_port_t,
            flavor: libc::c_int,
            out_processor_count: *mut u32,
            out_processor_info: *mut *mut libc::integer_t,
            out_processor_info_cnt: *mut libc::mach_msg_type_number_t,
        ) -> libc::kern_return_t;
        fn vm_deallocate(
            target_task: libc::mach_port_t,
            address: usize,
            size: usize,
        ) -> libc::kern_return_t;
    }

    let mut cpu_count: u32 = 0;
    let mut info_ptr: *mut libc::integer_t = std::ptr::null_mut();
    let mut info_cnt: libc::mach_msg_type_number_t = 0;
    let kr = unsafe {
        host_processor_info(
            host_port,
            PROCESSOR_CPU_LOAD_INFO,
            &mut cpu_count,
            &mut info_ptr,
            &mut info_cnt,
        )
    };
    if kr == libc::KERN_SUCCESS && !info_ptr.is_null() && info_cnt > 0 {
        let len = info_cnt as usize;
        let expected = (cpu_count as usize).saturating_mul(CPU_STATE_MAX);
        let sample = if expected > 0 && len >= expected {
            let slice = unsafe { std::slice::from_raw_parts(info_ptr, expected) };
            let mut total = 0u64;
            let mut idle = 0u64;
            for cpu in slice.as_chunks::<CPU_STATE_MAX>().0 {
                let user = u64::from(cpu[libc::CPU_STATE_USER as usize].cast_unsigned());
                let sys = u64::from(cpu[libc::CPU_STATE_SYSTEM as usize].cast_unsigned());
                let cpu_idle = u64::from(cpu[libc::CPU_STATE_IDLE as usize].cast_unsigned());
                let nice = u64::from(cpu[libc::CPU_STATE_NICE as usize].cast_unsigned());
                total = total
                    .saturating_add(user)
                    .saturating_add(sys)
                    .saturating_add(cpu_idle)
                    .saturating_add(nice);
                idle = idle.saturating_add(cpu_idle);
            }
            Some(CpuSample { total, idle })
        } else {
            None
        };
        let bytes = len.saturating_mul(std::mem::size_of::<libc::integer_t>());
        unsafe {
            let _ = vm_deallocate(libc::mach_task_self(), info_ptr as usize, bytes);
        }
        if sample.is_some() {
            return sample;
        }
    }

    let mut cpu_load: libc::host_cpu_load_info = unsafe { std::mem::zeroed() };
    let mut count = (std::mem::size_of::<libc::host_cpu_load_info>()
        / std::mem::size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
    let kr = unsafe {
        libc::host_statistics(
            host_port,
            libc::HOST_CPU_LOAD_INFO,
            (&raw mut cpu_load).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    let user = u64::from(cpu_load.cpu_ticks[libc::CPU_STATE_USER as usize]);
    let sys = u64::from(cpu_load.cpu_ticks[libc::CPU_STATE_SYSTEM as usize]);
    let idle = u64::from(cpu_load.cpu_ticks[libc::CPU_STATE_IDLE as usize]);
    let nice = u64::from(cpu_load.cpu_ticks[libc::CPU_STATE_NICE as usize]);
    let total = user.saturating_add(sys).saturating_add(idle).saturating_add(nice);
    Some(CpuSample { total, idle })
}

#[cfg(target_os = "freebsd")]
fn read_cpu_ticks() -> Option<CpuSample> {
    let mut times = [0 as libc::c_long; 5];
    let mut len: libc::size_t = std::mem::size_of_val(&times);
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.cp_time".as_ptr(),
            times.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let vals: [u64; 5] = times.map(|v| u64::try_from(v).unwrap_or(0));
    let total = vals.iter().copied().fold(0u64, u64::saturating_add);
    let idle = vals[4];
    Some(CpuSample { total, idle })
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn read_memory(host_port: libc::mach_port_t, page_size: u64) -> (u64, u64, Option<u64>) {
    let total = sysctl_u64(c"hw.memsize").unwrap_or(0);
    if total == 0 {
        return (0, 0, None);
    }
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count: libc::mach_msg_type_number_t = libc::HOST_VM_INFO64_COUNT;
    let kr = unsafe {
        libc::host_statistics64(
            host_port,
            libc::HOST_VM_INFO64,
            (&raw mut vm).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return (total, 0, None);
    }
    // macOS app memory formula: App Memory (internal - purgeable) + Wired + Compressed.
    let app_pages = u64::from(vm.internal_page_count).saturating_sub(u64::from(vm.purgeable_count));
    let used_pages = if vm.internal_page_count > 0 {
        app_pages
            .saturating_add(u64::from(vm.wire_count))
            .saturating_add(u64::from(vm.compressor_page_count))
    } else {
        u64::from(vm.active_count)
            .saturating_add(u64::from(vm.wire_count))
            .saturating_add(u64::from(vm.compressor_page_count))
    };
    let cached_pages =
        u64::from(vm.external_page_count).saturating_add(u64::from(vm.purgeable_count));

    let used = used_pages.saturating_mul(page_size).min(total);
    let cached = cached_pages.saturating_mul(page_size).min(total.saturating_sub(used));
    (total, used, Some(cached))
}

#[cfg(target_os = "freebsd")]
fn read_memory(page_size: u64) -> (u64, u64, Option<u64>) {
    let total = sysctl_u64(c"hw.physmem").unwrap_or(0);
    if total == 0 {
        return (0, 0, None);
    }
    let free = sysctl_u64(c"vm.stats.vm.v_free_count").unwrap_or(0);
    let inactive = sysctl_u64(c"vm.stats.vm.v_inactive_count").unwrap_or(0);
    let cache = sysctl_u64(c"vm.stats.vm.v_cache_count").unwrap_or(0);
    let bufspace = sysctl_u64(c"vfs.bufspace").unwrap_or(0);

    let reclaim_pages = inactive.saturating_add(cache);
    let avail = free.saturating_add(reclaim_pages).saturating_mul(page_size).min(total);
    let used = total.saturating_sub(avail);
    let cached =
        reclaim_pages.saturating_mul(page_size).saturating_add(bufspace).min(total.saturating_sub(used));
    (total, used, Some(cached))
}

#[cfg(target_os = "macos")]
fn read_swap() -> (u64, u64) {
    let mut mib: [c_int; 2] = [libc::CTL_VM, libc::VM_SWAPUSAGE];
    let mut xsw: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let mut size: libc::size_t = std::mem::size_of::<libc::xsw_usage>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut xsw).cast::<c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        (xsw.xsu_total, xsw.xsu_used.min(xsw.xsu_total))
    } else {
        (0, 0)
    }
}

#[cfg(target_os = "freebsd")]
fn read_swap() -> (u64, u64) {
    let total = sysctl_u64(c"vm.swap_total").unwrap_or(0);
    let reserved = sysctl_u64(c"vm.swap_reserved").unwrap_or(0).min(total);
    (total, reserved)
}

fn c_char_slice_str(buf: &[c_char]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let bytes: Vec<u8> = buf[..end].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
fn statfs_bytes(s: &libc::statfs) -> (u64, u64, bool) {
    let bsize = u64::from(s.f_bsize);
    let total = s.f_blocks.saturating_mul(bsize);
    let used = s.f_blocks.saturating_sub(s.f_bfree).saturating_mul(bsize);
    let is_local = (s.f_flags & (libc::MNT_LOCAL as u32)) != 0;
    (total, used, is_local)
}

#[cfg(target_os = "freebsd")]
fn statfs_bytes(s: &libc::statfs) -> (u64, u64, bool) {
    let bsize = s.f_bsize;
    let total = s.f_blocks.saturating_mul(bsize);
    let used = s.f_blocks.saturating_sub(s.f_bfree).saturating_mul(bsize);
    let is_local = (s.f_flags & (libc::MNT_LOCAL as u64)) != 0;
    (total, used, is_local)
}

/// Extracts the APFS container key (`disk3` from `/dev/disk3s1s1` or `/dev/disk3s5`)
/// so shared-pool macOS system/data/VM volumes are counted once instead of 5x.
fn apfs_container_key(dev: &str) -> &str {
    let Some(rest) = dev.strip_prefix("/dev/disk") else {
        return dev;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return dev;
    }
    &dev[.."/dev/disk".len() + digits]
}

fn scan_bsd_mounts() -> (u64, u64, Vec<DiskMount>) {
    let mut mntbuf: *mut libc::statfs = std::ptr::null_mut();
    let count = unsafe { libc::getmntinfo(&mut mntbuf, libc::MNT_NOWAIT) };
    if count <= 0 || mntbuf.is_null() {
        return (0, 0, Vec::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(mntbuf, count as usize) };

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut disk_total = 0u64;
    let mut disk_used = 0u64;
    let mut disks = Vec::new();

    for st in slice {
        let (total, used, is_local) = statfs_bytes(st);
        if !is_local || total == 0 {
            continue;
        }
        let fstype = c_char_slice_str(&st.f_fstypename);
        if BSD_SKIP_FSTYPES.iter().any(|&skip| fstype.eq_ignore_ascii_case(skip)) {
            continue;
        }
        let mount = c_char_slice_str(&st.f_mntonname);
        let dev = c_char_slice_str(&st.f_mntfromname);

        // Skip transient macOS simulator / helper APFS mounts; root `/` already reflects
        // the shared APFS container's total and free blocks.
        if mount.starts_with("/System/Volumes/")
            || mount.starts_with("/Library/Developer/")
            || mount.starts_with("/private/var/vm")
        {
            continue;
        }

        let dedup_key = if fstype == "apfs" {
            format!("apfs:{}", apfs_container_key(&dev))
        } else if fstype == "zfs" {
            format!("zfs:{}", dev.split('/').next().unwrap_or(&dev))
        } else {
            dev
        };
        if !seen_keys.insert(dedup_key) {
            continue;
        }

        disk_total = disk_total.saturating_add(total);
        disk_used = disk_used.saturating_add(used);
        if total > MIN_DISK_MOUNT_BYTES {
            disks.push(DiskMount { mount, fs: fstype, total, used });
        }
    }

    disks.sort_by(|a, b| a.mount.cmp(&b.mount));
    disks.truncate(MAX_DISK_MOUNTS);
    (disk_total, disk_used, disks)
}

fn raw_link_counters(ifaces: &Ifaces) -> Vec<(String, u64, u64)> {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return Vec::new();
    }

    let mut out: Vec<(String, u64, u64)> = Vec::new();
    let mut cur = ifap;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() || ifa.ifa_data.is_null() {
            continue;
        }
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        if family != libc::AF_LINK {
            continue;
        }
        let flags = ifa.ifa_flags as c_int;
        if (flags & libc::IFF_LOOPBACK) != 0 || (flags & libc::IFF_UP) == 0 {
            continue;
        }
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
        let include = match ifaces.matches_explicit(&name) {
            Some(explicit) => explicit,
            None => !BSD_SKIP_IFACES.iter().any(|p| name.starts_with(p)),
        };
        if !include {
            continue;
        }

        let data = unsafe { &*(ifa.ifa_data.cast::<libc::if_data>()) };
        #[cfg(target_os = "macos")]
        let (rx, tx) = (u64::from(data.ifi_ibytes), u64::from(data.ifi_obytes));
        #[cfg(target_os = "freebsd")]
        let (rx, tx) = (data.ifi_ibytes, data.ifi_obytes);

        if !out.iter().any(|(n, _, _)| n == &name) {
            out.push((name, rx, tx));
        }
    }

    unsafe {
        libc::freeifaddrs(ifap);
    }
    out
}

fn bsd_addresses() -> (String, String) {
    let held: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| {
            if !i.is_oper_up() || i.is_loopback() {
                return false;
            }
            let ip = i.ip();
            let link_local = match ip {
                IpAddr::V4(v4) => v4.is_link_local(),
                IpAddr::V6(v6) => v6.is_unicast_link_local(),
            };
            !link_local
                && !BSD_SKIP_IFACES.iter().any(|p| i.name.starts_with(p))
                && lends_address(&i.name, ip)
        })
        .map(|i| i.ip())
        .collect();
    pick(&held, &[])
}

fn bsd_socket_counts() -> (u32, u32) {
    let tcp = sysctl_u64(c"net.inet.tcp.pcbcount").unwrap_or(0).min(u64::from(u32::MAX)) as u32;
    let udp = sysctl_u64(c"net.inet.udp.pcbcount").unwrap_or(0).min(u64::from(u32::MAX)) as u32;
    (tcp, udp)
}

#[cfg(target_os = "macos")]
fn bsd_proc_count() -> u32 {
    extern "C" {
        fn proc_listpids(t: u32, typeinfo: u32, buffer: *mut c_void, buffersize: c_int) -> c_int;
    }
    // `PROC_ALL_PIDS == 1`; passing a null buffer returns the byte size needed for all `pid_t`s.
    let bytes = unsafe { proc_listpids(1, 0, std::ptr::null_mut(), 0) };
    if bytes <= 0 {
        return 1;
    }
    ((bytes as usize) / std::mem::size_of::<libc::pid_t>()).max(1) as u32
}

#[cfg(target_os = "freebsd")]
fn bsd_proc_count() -> u32 {
    if let Some(n) = sysctl_u64(c"kern.proc.count").filter(|&n| n > 0) {
        return n.min(u64::from(u32::MAX)) as u32;
    }
    let mut mib: [c_int; 3] = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PROC];
    let mut len: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0)
    };
    let elem = std::mem::size_of::<libc::kinfo_proc>();
    if rc == 0 && elem > 0 && len >= elem {
        (len / elem) as u32
    } else {
        1
    }
}

fn bsd_hostname() -> String {
    let mut buf = [0 as c_char; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) };
    if rc == 0 {
        let s = c_char_slice_str(&buf);
        if !s.is_empty() {
            return s;
        }
    }
    sysctl_str(c"kern.hostname").unwrap_or_else(|| "bsd-host".into())
}

fn unix_os_and_kernel() -> (String, String) {
    let ostype = sysctl_str(c"kern.ostype").unwrap_or_else(|| std::env::consts::OS.into());
    let osrelease = sysctl_str(c"kern.osrelease").unwrap_or_else(|| "unknown".into());

    #[cfg(target_os = "macos")]
    let os = {
        let prod_ver = sysctl_str(c"kern.osproductversion").unwrap_or_default();
        if prod_ver.is_empty() {
            "macOS".into()
        } else {
            format!("macOS {prod_ver}")
        }
    };

    #[cfg(target_os = "freebsd")]
    let os = format!("{ostype} {osrelease}");

    #[cfg(target_os = "macos")]
    let _ = &ostype;

    (os, osrelease)
}

fn unix_cpu_info() -> (String, u32) {
    let name = sysctl_str(c"machdep.cpu.brand_string")
        .or_else(|| sysctl_str(c"hw.model"))
        .unwrap_or_else(|| std::env::consts::ARCH.into());
    let cores = sysctl_u64(c"hw.logicalcpu")
        .or_else(|| sysctl_u64(c"hw.ncpu"))
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u32));
    (name, cores)
}

fn unix_virt() -> String {
    #[cfg(target_os = "macos")]
    {
        if sysctl_u64(c"kern.hv_vmm_present").unwrap_or(0) != 0 {
            return "apple-vz".into();
        }
        "none".into()
    }
    #[cfg(target_os = "freebsd")]
    {
        if sysctl_u64(c"security.jail.jailed").unwrap_or(0) != 0 {
            return "jail".into();
        }
        if let Some(guest) = sysctl_str(c"kern.vm_guest").filter(|g| g != "none") {
            return guest.to_ascii_lowercase();
        }
        "none".into()
    }
}
