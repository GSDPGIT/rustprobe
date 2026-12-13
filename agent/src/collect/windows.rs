//! Native Win32/IPHelper/Registry collector (`#[cfg(windows)]`).
//! Zero WMI, zero PowerShell subprocesses, zero external runtime dependencies.

use std::ffi::c_void;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, GetTcpStatisticsEx, GetUdpStatisticsEx, MIB_IF_ROW2, MIB_IF_TABLE2,
    MIB_TCPSTATS_LH, MIB_UDPSTATS,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW, GetNativeSystemInfo, GetTickCount64,
    GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

use super::windows_ext::{collect_in_background, WindowsResources};
use super::{
    cpu_percent, pick, CpuSample, DiskMount, Facts, HostInfo, Ifaces, Metrics, NetRateTracker,
    MAX_DISK_MOUNTS, MIN_DISK_MOUNT_BYTES,
};

/// Win32 `DRIVE_FIXED` constant (`winbase.h`).
const DRIVE_FIXED: u32 = 3;

/// IANA interface types excluded from physical NIC traffic accounting.
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;

/// `IF_OPER_STATUS::IfOperStatusUp`.
const IF_OPER_STATUS_UP: i32 = 1;

/// Bit 1 (`0x02`) of `MIB_IF_ROW2.InterfaceAndOperStatusFlags`: `FilterInterface`.
const FILTER_INTERFACE_BIT: u8 = 0x02;

pub struct Collector {
    ifaces: Ifaces,
    raw_boot_id: String,
    host: HostInfo,
    prev_cpu: Option<CpuSample>,
    net_tracker: NetRateTracker,
    resources: Arc<Mutex<WindowsResources>>,
}

impl Collector {
    pub fn new(ifaces: Ifaces) -> Self {
        let (os, kernel) = windows_version_info();
        let cpu_name = registry_cpu_name().unwrap_or_else(|| "unknown".into());
        let cpu_cores = native_cpu_cores();
        let virt = detect_windows_virt();
        let raw_boot_id = compute_boot_id();

        Self {
            ifaces,
            raw_boot_id,
            host: HostInfo { os, kernel, virt, cpu_name, cpu_cores },
            prev_cpu: None,
            net_tracker: NetRateTracker::default(),
            resources: collect_in_background(),
        }
    }

    pub fn counted_ifaces(&self) -> Vec<String> {
        query_net_interfaces(&self.ifaces).unwrap_or_default().into_iter().map(|(name, _, _)| name).collect()
    }

    pub fn capacities(&self) -> [(&'static str, u64); 3] {
        let (mem_total, _, _, swap_total, _, _) = memory_and_procs();
        let disk_total = self.resources.lock().ok()
            .and_then(|r| r.disks.as_ref().map(|(total, _, _)| *total))
            .unwrap_or(0);
        [("mem_total", mem_total), ("swap_total", swap_total), ("disk_total", disk_total)]
    }

    pub fn disk_metrics_ready(&self) -> bool {
        self.resources.lock().is_ok_and(|r| r.disks.is_some())
    }

    pub fn facts(&self) -> Facts {
        self.host.facts(windows_addresses(), windows_hostname())
    }

    pub fn collect(&mut self) -> Metrics {
        let now = Instant::now();
        let cpu = cpu_percent(&mut self.prev_cpu, read_system_times());
        let (mem_total, mem_used, mem_cached, swap_total, swap_used, procs) = memory_and_procs();
        let resources = self.resources.lock().map(|r| r.clone()).unwrap_or_default();
        let disks = resources.disks.unwrap_or_default();

        let iface_rows = query_net_interfaces(&self.ifaces);
        let borrowed = iface_rows.as_ref().map(|rows| {
            rows.iter().map(|(n, rx, tx)| (n.as_str(), *rx, *tx)).collect::<Vec<_>>()
        });
        let network = self.net_tracker.report(&self.raw_boot_id, borrowed.as_deref(), now);
        let sockets = socket_counts();
        // `GetTickCount64` returns milliseconds since boot; clamp at 1s once booted.
        let uptime = (unsafe { GetTickCount64() } / 1000).max(1);
        let WindowsResources { gpus, smart, temp, .. } = resources;

        Metrics {
            uptime,
            cpu,
            procs,
            temp,
            gpus,
            smart,
            ..Metrics::from_host(
                &self.ifaces,
                (mem_total, mem_used, mem_cached),
                (swap_total, swap_used),
                disks,
                network,
                sockets,
            )
        }
    }
}

fn filetime_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

fn read_system_times() -> Option<CpuSample> {
    let mut idle: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    // On Windows, `lpKernelTime` includes `lpIdleTime`.
    let idle_ticks = filetime_u64(idle);
    let total_ticks = filetime_u64(kernel).saturating_add(filetime_u64(user));
    Some(CpuSample { total: total_ticks, idle: idle_ticks })
}

fn memory_and_procs() -> (u64, u64, Option<u64>, u64, u64, u32) {
    let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let mem_ok = unsafe { GlobalMemoryStatusEx(&mut ms) } != 0;

    let (mem_total, mem_used, swap_total, swap_used) = if mem_ok {
        let total = ms.ullTotalPhys;
        let avail = ms.ullAvailPhys.min(total);
        let used = total.saturating_sub(avail);
        // `ullTotalPageFile` is the system commit limit (RAM + page files).
        let sw_total = ms.ullTotalPageFile.saturating_sub(total);
        let commit_used = ms.ullTotalPageFile.saturating_sub(ms.ullAvailPageFile);
        let sw_used = commit_used.saturating_sub(used).min(sw_total);
        (total, used, sw_total, sw_used)
    } else {
        (0, 0, 0, 0)
    };

    let mut perf: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    perf.cb = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    let perf_ok = unsafe { GetPerformanceInfo(&mut perf, perf.cb) } != 0;

    let (mem_cached, procs) = if perf_ok {
        let page_size = perf.PageSize as u64;
        let cache = (perf.SystemCache as u64)
            .saturating_mul(page_size)
            .min(mem_total.saturating_sub(mem_used));
        ((mem_total > 0).then_some(cache), perf.ProcessCount)
    } else {
        (None, 0)
    };

    (mem_total, mem_used, mem_cached, swap_total, swap_used, procs)
}

pub(super) fn scan_fixed_drives() -> (u64, u64, Vec<DiskMount>) {
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return (0, 0, Vec::new());
    }
    let mut disk_total = 0u64;
    let mut disk_used = 0u64;
    let mut disks = Vec::new();

    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_w: [u16; 4] = [letter as u16, b':' as u16, b'\\' as u16, 0];
        let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if dtype != DRIVE_FIXED {
            continue;
        }

        let mut avail_caller = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail_caller, &mut total, &mut total_free)
        };
        if ok == 0 || total == 0 {
            continue;
        }
        let used = total.saturating_sub(total_free);
        disk_total = disk_total.saturating_add(total);
        disk_used = disk_used.saturating_add(used);

        if total > MIN_DISK_MOUNT_BYTES && disks.len() < MAX_DISK_MOUNTS {
            let fs = volume_filesystem(&root_w).unwrap_or_else(|| "NTFS".into());
            disks.push(DiskMount { mount: format!("{letter}:\\"), fs, total, used });
        }
    }

    (disk_total, disk_used, disks)
}

fn volume_filesystem(root_w: &[u16; 4]) -> Option<String> {
    let mut fs_buf = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationW(
            root_w.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let s = utf16_z(&fs_buf);
    (!s.is_empty()).then_some(s)
}

struct MibTableGuard(*mut MIB_IF_TABLE2);

impl Drop for MibTableGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeMibTable(self.0.cast::<c_void>());
            }
        }
    }
}

fn query_net_interfaces(ifaces: &Ifaces) -> Option<Vec<(String, u64, u64)>> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    let status = unsafe { GetIfTable2(&mut table) };
    if status != ERROR_SUCCESS || table.is_null() {
        return None;
    }
    let _guard = MibTableGuard(table);

    let count = unsafe { (*table).NumEntries } as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let first_ptr = unsafe { std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>() };
    let rows = unsafe { std::slice::from_raw_parts(first_ptr, count) };

    let mut out: Vec<(String, u64, u64)> = Vec::new();
    for row in rows {
        let alias = utf16_z(&row.Alias);
        if alias.is_empty() {
            continue;
        }
        let desc = utf16_z(&row.Description);
        let flags_byte = if std::mem::size_of_val(&row.InterfaceAndOperStatusFlags) >= 1 {
            unsafe { *(&raw const row.InterfaceAndOperStatusFlags).cast::<u8>() }
        } else {
            0
        };
        // Never double-count NDIS lightweight filter attachment rows.
        if (flags_byte & FILTER_INTERFACE_BIT) != 0 {
            continue;
        }

        let include = match ifaces.matches_explicit(&alias) {
            Some(explicit) => explicit,
            None => is_physical_windows_nic(row, &alias, &desc),
        };
        if !include {
            continue;
        }
        // Deduplicate by alias in case multiple bindings share one friendly name.
        if let Some(existing) = out.iter_mut().find(|(n, _, _)| n == &alias) {
            existing.1 = existing.1.max(row.InOctets);
            existing.2 = existing.2.max(row.OutOctets);
        } else {
            out.push((alias, row.InOctets, row.OutOctets));
        }
    }
    Some(out)
}

fn is_physical_windows_nic(row: &MIB_IF_ROW2, alias: &str, desc: &str) -> bool {
    if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.Type == IF_TYPE_TUNNEL || row.TunnelType != 0 {
        return false;
    }
    if row.OperStatus != IF_OPER_STATUS_UP {
        return false;
    }
    if alias.ends_with("-0000") {
        return false;
    }
    let al = alias.to_ascii_lowercase();
    let dl = desc.to_ascii_lowercase();

    // Exclude virtual bridges/switches, VPNs, proxies, and NDIS filter/miniport rows.
    // Note: Azure/Hyper-V guest primary NICs use Description "Microsoft Hyper-V Network Adapter"
    // with Alias "Ethernet", which MUST be counted, whereas local Hyper-V switches use
    // Alias "vEthernet (...)" and Description "Hyper-V Virtual Ethernet Adapter".
    let skip_alias = [
        "vethernet",
        "loopback",
        "wsl",
        "tailscale",
        "wireguard",
        "wintun",
        "clash",
        "mihomo",
        "meta",
        "utun",
        "docker",
        "zerotier",
        "teredo",
        "isatap",
    ];
    if skip_alias.iter().any(|p| al.starts_with(p) || al.contains(p)) {
        return false;
    }

    let skip_desc = [
        "hyper-v virtual ethernet",
        "wan miniport",
        "qos packet scheduler",
        "lightweight filter",
        "filter driver",
        "wintun",
        "wireguard",
        "tailscale",
        "tap-windows",
        "openvpn",
        "vmware virtual ethernet",
        "virtualbox host-only",
        "loopback",
        "teredo",
        "isatap",
        "kernel debug",
    ];
    !skip_desc.iter().any(|p| dl.contains(p))
}

fn socket_counts() -> (u32, u32) {
    let mut tcp = 0u32;
    let mut udp = 0u32;
    for family in [u32::from(AF_INET), u32::from(AF_INET6)] {
        let mut ts: MIB_TCPSTATS_LH = unsafe { std::mem::zeroed() };
        if unsafe { GetTcpStatisticsEx(&mut ts, family) } == ERROR_SUCCESS {
            tcp = tcp.saturating_add(ts.dwCurrEstab);
        }
        let mut us: MIB_UDPSTATS = unsafe { std::mem::zeroed() };
        if unsafe { GetUdpStatisticsEx(&mut us, family) } == ERROR_SUCCESS {
            udp = udp.saturating_add(us.dwNumAddrs);
        }
    }
    (tcp, udp)
}

fn windows_addresses() -> (String, String) {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    let usable = |ip: IpAddr| match ip {
        IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local(),
        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unicast_link_local(),
    };

    let mut primary: Vec<IpAddr> = Vec::new();
    let mut fallback: Vec<IpAddr> = Vec::new();
    for iface in all {
        if !iface.is_oper_up() || iface.is_loopback() {
            continue;
        }
        let ip = iface.ip();
        if !usable(ip) {
            continue;
        }
        let lower = iface.name.to_ascii_lowercase();
        let is_docker_bridge = matches!(ip, IpAddr::V4(v4) if v4.octets()[..2] == [172, 17]);
        if is_docker_bridge {
            continue;
        }
        fallback.push(ip);
        let is_virtual = [
            "vethernet",
            "wsl",
            "tailscale",
            "wireguard",
            "wintun",
            "clash",
            "mihomo",
            "meta",
            "docker",
            "vmware",
            "virtualbox",
        ]
        .iter()
        .any(|p| lower.contains(p));
        if !is_virtual && super::lends_address(&lower, ip) {
            primary.push(ip);
        }
    }

    if !primary.is_empty() {
        pick(&primary, &[])
    } else {
        pick(&fallback, &[])
    }
}

fn windows_hostname() -> String {
    let mut len = 0u32;
    unsafe {
        let _ = GetComputerNameExW(ComputerNamePhysicalDnsHostname, std::ptr::null_mut(), &mut len);
    }
    if len > 0 && len <= 1024 {
        let mut buf = vec![0u16; len as usize + 1];
        let mut actual = len + 1;
        let ok = unsafe {
            GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut actual)
        };
        if ok != 0 {
            let s = String::from_utf16_lossy(&buf[..actual as usize]).trim().to_owned();
            if !s.is_empty() {
                return s;
            }
        }
    }
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "windows".into())
}

fn native_cpu_cores() -> u32 {
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    unsafe {
        GetNativeSystemInfo(&mut info);
    }
    if info.dwNumberOfProcessors > 0 {
        info.dwNumberOfProcessors
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
    }
}

fn compute_boot_id() -> String {
    // SystemBootEnvironmentInformation exposes the boot identifier written by the kernel.
    #[repr(C)]
    struct BootEnvironment {
        boot_id: [u32; 4],
        firmware_type: u32,
        boot_flags: u64,
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(class: u32, out: *mut c_void, len: u32, written: *mut u32) -> i32;
    }
    const SYSTEM_BOOT_ENVIRONMENT_INFORMATION: u32 = 90;
    let mut boot: BootEnvironment = unsafe { std::mem::zeroed() };
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_BOOT_ENVIRONMENT_INFORMATION,
            (&raw mut boot).cast(),
            std::mem::size_of::<BootEnvironment>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status >= 0 && boot.boot_id != [0; 4] {
        let [a, b, c, d] = boot.boot_id;
        return format!("win-{a:08x}{b:08x}{c:08x}{d:08x}");
    }
    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let up_secs = unsafe { GetTickCount64() } / 1000;
    let boot_epoch = now_secs.saturating_sub(up_secs);
    let guid = read_reg_sz(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid")
        .unwrap_or_else(windows_hostname);
    let short: String = guid.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    format!("win-{short}-{boot_epoch}")
}

fn registry_cpu_name() -> Option<String> {
    read_reg_sz(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn windows_version_info() -> (String, String) {
    const CV: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut product = read_reg_sz(CV, "ProductName").unwrap_or_else(|| "Windows".into());
    let display_ver = read_reg_sz(CV, "DisplayVersion")
        .or_else(|| read_reg_sz(CV, "ReleaseId"))
        .unwrap_or_default();
    let build_str = read_reg_sz(CV, "CurrentBuildNumber")
        .or_else(|| read_reg_sz(CV, "CurrentBuild"))
        .unwrap_or_else(|| "0".into());
    let build_num = build_str.trim().parse::<u32>().unwrap_or(0);
    let ubr = read_reg_dword(CV, "UBR");

    // Windows 11 retains "Windows 10 ..." in `ProductName` for compatibility; normalize builds >= 22000.
    if build_num >= 22000 && !product.contains("Server") && product.contains("Windows 10") {
        product = product.replace("Windows 10", "Windows 11");
    }
    let os = if !display_ver.is_empty() && !product.contains(&display_ver) {
        format!("{product} {display_ver}")
    } else {
        product
    };
    let kernel = match ubr {
        Some(r) if build_num > 0 => format!("10.0.{build_num}.{r}"),
        _ if build_num > 0 => format!("10.0.{build_num}"),
        _ => "10.0".into(),
    };
    (os, kernel)
}

fn detect_windows_virt() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        if __cpuid(1).ecx >> 31 != 0 {
            let leaf = __cpuid(0x4000_0000);
            let mut sig = [0u8; 12];
            for (dst, reg) in sig.chunks_mut(4).zip([leaf.ebx, leaf.ecx, leaf.edx]) {
                dst.copy_from_slice(&reg.to_le_bytes());
            }
            return match &sig {
                b"Microsoft Hv" => "hyper-v".into(),
                b"KVMKVMKVM\0\0\0" | b"Linux KVM Hv" => "kvm".into(),
                b"VMwareVMware" => "vmware".into(),
                b"VBoxVBoxVBox" => "virtualbox".into(),
                b"XenVMMXenVMM" => "xen".into(),
                b"TCGTCGTCGTCG" => "qemu".into(),
                _ => "vm".into(),
            };
        }
    }
    let bios = [
        read_reg_sz(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemManufacturer").unwrap_or_default(),
        read_reg_sz(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemProductName").unwrap_or_default(),
    ]
    .join(" ")
    .to_ascii_lowercase();
    for (needle, label) in [
        ("virtual machine", "hyper-v"),
        ("hyper-v", "hyper-v"),
        ("kvm", "kvm"),
        ("qemu", "kvm"),
        ("vmware", "vmware"),
        ("virtualbox", "virtualbox"),
        ("amazon ec2", "kvm"),
    ] {
        if bios.contains(needle) {
            return label.into();
        }
    }
    "none".into()
}

fn read_reg_sz(subkey: &str, value_name: &str) -> Option<String> {
    let sk: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let vn: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut bytes = 0u32;
    let st = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            sk.as_ptr(),
            vn.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if st != ERROR_SUCCESS || bytes == 0 || bytes > 4096 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
    let mut cap = (buf.len() * 2) as u32;
    let st = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            sk.as_ptr(),
            vn.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut cap,
        )
    };
    if st != ERROR_SUCCESS {
        return None;
    }
    Some(utf16_z(&buf))
}

fn read_reg_dword(subkey: &str, value_name: &str) -> Option<u32> {
    let sk: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let vn: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val = 0u32;
    let mut sz = std::mem::size_of::<u32>() as u32;
    let st = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            sk.as_ptr(),
            vn.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut val).cast::<c_void>(),
            &mut sz,
        )
    };
    (st == ERROR_SUCCESS).then_some(val)
}

fn utf16_z(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end]).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_boot_id_comes_from_the_kernel() {
        let first = compute_boot_id();
        let guid = first.strip_prefix("win-").unwrap();
        assert_eq!(guid.len(), 32);
        assert!(guid.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(compute_boot_id(), first);
    }
}
