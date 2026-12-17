//! Native macOS & FreeBSD collector (`#[cfg(any(target_os = "macos", target_os = "freebsd"))]`)
//! built directly on `libc` (`sysctl`, Mach `host_statistics64`, `getmntinfo`, `getifaddrs`).

#[cfg(target_os = "macos")]
use super::HashMap;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
use super::macos_ext::collect_in_background;
use super::{
    lends_address, Addresses, CpuSample, DiskInventory, Facts, Readings,
    Ifaces, Metrics, Storage,
};

/// Explicit --iface selection overrides this policy for traffic, not for IP discovery.
fn ignored_link(name: &str) -> bool {
    let local = match name.as_bytes().first() {
        Some(b'a') => name.starts_with("awdl") || name.starts_with("ap") || name.starts_with("anpi"),
        Some(b'b') => name.starts_with("bridge"),
        Some(b'e') => name.starts_with("epair"),
        Some(b'f') => name.starts_with("feth"),
        Some(b'g') => name.starts_with("gif"),
        Some(b'i') => name.starts_with("ipsec"),
        Some(b'l') => name.starts_with("llw"),
        Some(b'p') => name.starts_with("pktap"),
        Some(b's') => name.starts_with("stf"),
        Some(b'v') => name.starts_with("vmenet") || name.starts_with("vboxnet") || name.starts_with("vmnet"),
        _ => bool::default(),
    };
    local || super::network::virtual_link(name)
}

/// Avoid walking the full exclusion list for common local APFS, ZFS and UFS volumes.
fn virtual_mount(fs: &str) -> bool {
    let candidates: &[&str] = match fs.len() {
        3 => &["nfs"],
        5 => &["devfs", "tmpfs", "volfs", "smbfs"],
        6 => &["autofs", "nullfs", "procfs", "cd9660", "webdav", "fusefs"],
        7 => &["fdescfs"],
        8 => &["linsysfs"],
        9 => &["linprocfs"],
        _ => &[],
    };
    candidates.iter().any(|skip| fs.eq_ignore_ascii_case(skip))
}

pub(super) struct Driver {
    boot_sec: u64,
    page_size: u64,
    /// Cached Mach host port so `mach_host_self()` is acquired once instead of leaking send rights.
    #[cfg(target_os = "macos")]
    #[allow(deprecated)]
    mach_host: libc::mach_port_t,
    /// Carry the high bits across 32-bit `if_data` reads, even after an interface gap.
    #[cfg(target_os = "macos")]
    wrap_counters: HashMap<String, [u64; 2]>,
    #[cfg(target_os = "macos")]
    ext: super::refresh::DeviceFeed,
}

impl Driver {
    pub(super) fn init() -> (Self, String, Facts) {
        let boot_sec = read_boottime_sec();
        let raw_boot_id = format!("bsd-{boot_sec}");
        let (os, kernel) = unix_os_and_kernel();
        let (cpu_name, cpu_cores) = unix_cpu_info();
        let virt = unix_virt();
        let page_size = query_page_size();
        #[cfg(target_os = "macos")]
        #[allow(deprecated)]
        let mach_host = unsafe { libc::mach_host_self() };

        let identity = Facts::host(os, kernel, virt, cpu_name, cpu_cores);
        let driver = Self {
            boot_sec,
            page_size,
            #[cfg(target_os = "macos")]
            mach_host,
            #[cfg(target_os = "macos")]
            wrap_counters: HashMap::new(),
            #[cfg(target_os = "macos")]
            ext: collect_in_background(),
        };
        (driver, raw_boot_id, identity)
    }

    pub(super) fn interface_names(ifaces: &Ifaces) -> Vec<String> {
        super::link_names(raw_link_counters(ifaces).unwrap_or_default())
    }

    pub(super) fn capacity_sample(&self, inventory: DiskInventory) -> Storage {
        #[cfg(target_os = "macos")]
        let (key, sample) = (c"hw.memsize", |total| read_memory(self.mach_host, self.page_size, total));
        #[cfg(target_os = "freebsd")]
        let (key, sample) = (c"hw.physmem", |total| read_memory(self.page_size, total));
        let memory = sysctl_u64(key).filter(|&bytes| bytes != 0).map(sample).unwrap_or_default();
        Storage { memory, swap: read_swap(), disks: scan_bsd_mounts(inventory) }
    }

    pub(super) fn local_identity() -> ((String, String), String) {
        (bsd_addresses(), bsd_hostname())
    }

    pub(super) fn sample(&mut self, ifaces: &Ifaces, _now: Instant, frame: &mut Metrics) -> Readings<String> {
        #[cfg(target_os = "macos")]
        let cpu = read_cpu_ticks(self.mach_host);
        #[cfg(target_os = "freebsd")]
        let cpu = read_cpu_ticks();
        frame.load = read_loadavg();
        let storage = self.capacity_sample(DiskInventory::default());
        let links = raw_link_counters(ifaces);
        let sockets = bsd_socket_counts();
        frame.procs = bsd_proc_count();
        let now_unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        frame.uptime = now_unix.saturating_sub(self.boot_sec).max(1);

        #[cfg(target_os = "macos")]
        let links = {
            (frame.gpus, frame.smart, frame.temp) = self.ext.read();
            links.map(|mut rows| {
                self.extend_counters(&mut rows);
                rows
            })
        };
        Readings { cpu, links, sockets, storage }
    }

    #[cfg(target_os = "macos")]
    fn extend_counters(&mut self, rows: &mut [(String, u64, u64)]) {
        for (name, rx, tx) in rows {
            match self.wrap_counters.get_mut(name) {
                Some(prior) => {
                    *rx = super::extend_byte_count(prior[0], *rx);
                    *tx = super::extend_byte_count(prior[1], *tx);
                    *prior = [*rx, *tx];
                }
                None => {
                    self.wrap_counters.insert(name.clone(), [*rx, *tx]);
                }
            }
        }
    }
}

// Only fixed-size counters and bounded strings are read here. Pass the
// buffer capacity to the kernel once and reject failed or oversized reads.
fn sysctl_into<'a>(name: &CStr, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    let mut len = buf.len();
    // SAFETY: the C name and the writable byte slice outlive this read.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0).then_some(())?;
    buf.get(..len)
}

fn sysctl_str(name: &CStr) -> Option<String> {
    let mut storage = [0; 1024];
    let bytes = sysctl_into(name, &mut storage)?.split(|&b| b == 0).next()?;
    let text = String::from_utf8_lossy(bytes);
    let value = text.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut storage = [0; 8];
    let bytes = sysctl_into(name, &mut storage)?;
    match bytes.len() {
        4 => Some(u64::from(u32::from_ne_bytes(bytes.try_into().ok()?))),
        8 => Some(u64::from_ne_bytes(bytes.try_into().ok()?)),
        _ => Option::None,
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
    match rc {
        0 => u64::try_from(tv.tv_sec).unwrap_or(0),
        _ => SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs().saturating_sub(1)),
    }
}

fn read_loadavg() -> [f32; 3] {
    let mut avg = [0.0f64; 3];
    let got = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    match got {
        3.. => avg.map(|n| n as f32),
        _ => [0.0; 3],
    }
}

#[cfg(target_os = "macos")]
impl Drop for Driver {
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
        let sample = (expected > 0 && len >= expected).then(|| {
            let slice = unsafe { std::slice::from_raw_parts(info_ptr, expected) };
            let chunks = slice.as_chunks::<CPU_STATE_MAX>().0;
            let cores = chunks.iter().map(|ticks| ticks.map(|v| u64::from(v.cast_unsigned())));
            CpuSample::states(cores, libc::CPU_STATE_IDLE as usize)
        });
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
    (kr == libc::KERN_SUCCESS).then(|| {
        CpuSample::states([cpu_load.cpu_ticks.map(u64::from)], libc::CPU_STATE_IDLE as usize)
    })
}

#[cfg(target_os = "freebsd")]
fn read_cpu_ticks() -> Option<CpuSample> {
    const WIDTH: usize = std::mem::size_of::<libc::c_long>();
    let mut buf = [0; 5 * WIDTH];
    let bytes = sysctl_into(c"kern.cp_time", &mut buf)?;
    let times: [[u8; WIDTH]; 5] = bytes.as_chunks::<WIDTH>().0.try_into().ok()?;
    let values = times.map(|v| u64::try_from(libc::c_long::from_ne_bytes(v)).unwrap_or(0));
    Some(CpuSample::states([values], 4))
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn read_memory(host_port: libc::mach_port_t, page_size: u64, total: u64) -> (u64, u64, Option<u64>) {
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
    let app_pages = match vm.internal_page_count {
        0 => vm.active_count,
        internal => internal.saturating_sub(vm.purgeable_count),
    };
    let used_pages = u64::from(app_pages)
        .saturating_add(u64::from(vm.wire_count))
        .saturating_add(u64::from(vm.compressor_page_count));
    let cached_pages =
        u64::from(vm.external_page_count).saturating_add(u64::from(vm.purgeable_count));

    let used = used_pages.saturating_mul(page_size).min(total);
    let cached = cached_pages.saturating_mul(page_size).min(total.saturating_sub(used));
    (total, used, Some(cached))
}

#[cfg(target_os = "freebsd")]
fn read_memory(page_size: u64, total: u64) -> (u64, u64, Option<u64>) {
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
    match rc {
        0 => (xsw.xsu_total, xsw.xsu_used.min(xsw.xsu_total)),
        _ => Default::default(),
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

fn local_capacity(st: &libc::statfs) -> Option<(u64, u64)> {
    #[cfg(target_os = "macos")]
    let (unit, flags) = (u64::from(st.f_bsize), u64::from(st.f_flags));
    #[cfg(target_os = "freebsd")]
    let (unit, flags) = (st.f_bsize, st.f_flags);
    let bytes = st.f_blocks.saturating_mul(unit);
    (flags & libc::MNT_LOCAL as u64 != 0 && bytes != 0).then(|| {
        let occupied = st.f_blocks.saturating_sub(st.f_bfree);
        (bytes, occupied.saturating_mul(unit))
    })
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

fn scan_bsd_mounts(mut volumes: DiskInventory) -> DiskInventory {
    let mut mntbuf: *mut libc::statfs = std::ptr::null_mut();
    let count = unsafe { libc::getmntinfo(&mut mntbuf, libc::MNT_NOWAIT) };
    if count <= 0 || mntbuf.is_null() {
        return volumes;
    }
    let slice = unsafe { std::slice::from_raw_parts(mntbuf, count as usize) };

    let mut seen = HashSet::new();
    let mounts = slice.iter().filter_map(|st| {
        let (total, used) = local_capacity(st)?;
        let fs = c_char_slice_str(&st.f_fstypename);
        let mount = c_char_slice_str(&st.f_mntonname);
        let transient = ["/System/Volumes/", "/Library/Developer/", "/private/var/vm"];
        let hidden = virtual_mount(&fs)
            || transient.iter().any(|prefix| mount.starts_with(prefix));
        (!hidden).then_some(())?;
        let device = c_char_slice_str(&st.f_mntfromname);
        let key = match fs.as_str() {
            "apfs" => format!("apfs:{}", apfs_container_key(&device)),
            "zfs" => format!("zfs:{}", super::volumes::pool_of(&device)),
            _ => device,
        };
        seen.insert(key).then_some((mount, fs, total, used))
    });
    for (mount, fs, total, used) in mounts {
        volumes.record(mount, (total, used), || fs);
    }
    volumes
}

fn raw_link_counters(ifaces: &Ifaces) -> Option<Vec<(String, u64, u64)>> {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    (unsafe { libc::getifaddrs(&mut ifap) } == 0).then_some(())?;
    if ifap.is_null() {
        return Some(Vec::new());
    }

    let mut out: Vec<(String, u64, u64)> = Vec::new();
    // No pointers or borrowed names escape the lifetime of the interface list.
    let mut cur = ifap;
    while let Some(ifa) = unsafe { cur.as_ref() } {
        cur = ifa.ifa_next;
        let flags = ifa.ifa_flags as c_int;
        let live = (flags & (libc::IFF_LOOPBACK | libc::IFF_UP)) == libc::IFF_UP;
        let usable = live
            && !ifa.ifa_name.is_null()
            && !ifa.ifa_data.is_null()
            && unsafe { ifa.ifa_addr.as_ref() }.is_some_and(|a| i32::from(a.sa_family) == libc::AF_LINK);
        if usable {
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy();
            let include = ifaces.matches_explicit(&name).unwrap_or_else(|| !ignored_link(&name));
            if include && !out.iter().any(|(n, ..)| n == name.as_ref()) {
                let data = unsafe { &*(ifa.ifa_data.cast::<libc::if_data>()) };
                #[cfg(target_os = "macos")]
                let (rx, tx) = (u64::from(data.ifi_ibytes), u64::from(data.ifi_obytes));
                #[cfg(target_os = "freebsd")]
                let (rx, tx) = (data.ifi_ibytes, data.ifi_obytes);

                out.push((name.into_owned(), rx, tx));
            }
        }
    }

    unsafe {
        libc::freeifaddrs(ifap);
    }
    Some(out)
}

fn bsd_addresses() -> (String, String) {
    Addresses::discover(&[], |name, ip, loopback| {
        !loopback && !ignored_link(name) && lends_address(name, ip)
    }).finish()
}

fn bsd_socket_counts() -> (u32, u32) {
    let counts = [c"net.inet.tcp.pcbcount", c"net.inet.udp.pcbcount"]
        .map(|name| sysctl_u64(name).unwrap_or(0).min(u64::from(u32::MAX)) as u32);
    (counts[0], counts[1])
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
        return (len / elem) as u32;
    }
    1
}

fn bsd_hostname() -> String {
    let mut buf = [0 as c_char; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) };
    (rc == 0).then(|| c_char_slice_str(&buf))
        .filter(|host| !host.is_empty())
        .or_else(|| sysctl_str(c"kern.hostname"))
        .unwrap_or_else(|| "bsd-host".into())
}

fn unix_os_and_kernel() -> (String, String) {
    let ostype = sysctl_str(c"kern.ostype").unwrap_or_else(|| std::env::consts::OS.into());
    let osrelease = sysctl_str(c"kern.osrelease").unwrap_or_else(|| "unknown".into());

    #[cfg(target_os = "macos")]
    let os = sysctl_str(c"kern.osproductversion")
        .filter(|release| !release.is_empty())
        .map_or_else(|| "macOS".into(), |release| format!("macOS {release}"));

    #[cfg(target_os = "freebsd")]
    let os = format!("{ostype} {osrelease}");

    #[cfg(target_os = "macos")]
    let _ = &ostype;

    (os, osrelease)
}

fn unix_cpu_info() -> (String, u32) {
    let model = sysctl_str(c"machdep.cpu.brand_string")
        .or_else(|| sysctl_str(c"hw.model"))
        .unwrap_or_else(|| std::env::consts::ARCH.into());
    let cores = sysctl_u64(c"hw.logicalcpu")
        .or_else(|| sysctl_u64(c"hw.ncpu"))
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u32));
    (model, cores)
}

fn unix_virt() -> String {
    #[cfg(target_os = "macos")]
    {
        if sysctl_u64(c"kern.hv_vmm_present").unwrap_or(0) != 0 {
            return "apple-vz".into();
        }
        String::from("none")
    }
    #[cfg(target_os = "freebsd")]
    {
        if sysctl_u64(c"security.jail.jailed").unwrap_or(0) != 0 {
            return "jail".into();
        }
        if let Some(guest) = sysctl_str(c"kern.vm_guest").filter(|g| g != "none") {
            return guest.to_ascii_lowercase();
        }
        String::from("none")
    }
}
