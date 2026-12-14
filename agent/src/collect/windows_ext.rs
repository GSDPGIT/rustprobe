//! Native Windows deep hardware telemetry (`#[cfg(windows)]`):
//! - Dynamic `nvml.dll` loading (`LoadLibraryExW` / `LoadLibraryW`) + `nvidia-smi` fallback for GPUs
//! - `DeviceIoControl` (`IOCTL_STORAGE_QUERY_PROPERTY` + `IOCTL_STORAGE_PREDICT_FAILURE`) + `smartctl` for S.M.A.R.T.

use std::ffi::{c_char, c_uint, c_ulonglong, c_void, CStr};
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use tokio::process::Command;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, IOCTL_STORAGE_PREDICT_FAILURE,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use super::hw_parsers::{parse_nvidia_smi_csv, parse_smartctl_json, MAX_GPUS, MAX_SMART_DISKS};
use super::{round2_f64, GpuInfo, SmartInfo};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GPU_CADENCE: Duration = Duration::from_secs(3);
const SMI_CADENCE: Duration = Duration::from_secs(10);
const SMART_CADENCE: Duration = Duration::from_secs(600);

type NvmlDevice = *mut c_void;
type NvmlReturn = c_uint;

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
struct StoragePredictFailure {
    predict_failure: u32,
    vendor_specific: [u8; 512],
}

struct WinNvml {
    lib: HMODULE,
    shutdown: Option<unsafe extern "C" fn() -> NvmlReturn>,
    get_count: unsafe extern "C" fn(*mut c_uint) -> NvmlReturn,
    get_handle: unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn,
    get_name: unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn,
    get_util: unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn,
    get_mem: unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn,
    get_temp: Option<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>,
    get_power: Option<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>,
}

// SAFETY: NVML C API functions are thread-safe after `nvmlInit_v2`.
unsafe impl Send for WinNvml {}

impl Drop for WinNvml {
    fn drop(&mut self) {
        unsafe {
            if let Some(shutdown) = self.shutdown {
                let _ = shutdown();
            }
            if !self.lib.is_null() {
                let _ = FreeLibrary(self.lib);
            }
        }
    }
}

impl WinNvml {
    fn try_load() -> Option<Self> {
        let wide_name: Vec<u16> = "nvml.dll\0".encode_utf16().collect();
        let lib =
            unsafe { LoadLibraryExW(wide_name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if lib.is_null() {
            return None;
        }

        unsafe {
            type RawSym = unsafe extern "system" fn() -> isize;
            type FnInit = unsafe extern "C" fn() -> NvmlReturn;
            type FnCount = unsafe extern "C" fn(*mut c_uint) -> NvmlReturn;
            type FnHandle = unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn;
            type FnName = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn;
            type FnUtil = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;
            type FnMem = unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn;
            type FnTemp = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
            type FnPower = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;

            let sym = |name: &[u8]| -> Option<RawSym> { GetProcAddress(lib, name.as_ptr()) };
            let Some(init_raw) = sym(b"nvmlInit_v2\0").or_else(|| sym(b"nvmlInit\0")) else {
                let _ = FreeLibrary(lib);
                return None;
            };
            let init = std::mem::transmute::<RawSym, FnInit>(init_raw);
            if init() != 0 {
                let _ = FreeLibrary(lib);
                return None;
            };
            let shutdown = sym(b"nvmlShutdown\0").map(|f| std::mem::transmute::<RawSym, FnInit>(f));
            let Some(cnt_raw) = sym(b"nvmlDeviceGetCount_v2\0").or_else(|| sym(b"nvmlDeviceGetCount\0")) else {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                let _ = FreeLibrary(lib);
                return None;
            };
            let Some(hdl_raw) = sym(b"nvmlDeviceGetHandleByIndex_v2\0")
                .or_else(|| sym(b"nvmlDeviceGetHandleByIndex\0"))
            else {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                let _ = FreeLibrary(lib);
                return None;
            };
            let Some(name_raw) = sym(b"nvmlDeviceGetName\0") else {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                let _ = FreeLibrary(lib);
                return None;
            };
            let Some(util_raw) = sym(b"nvmlDeviceGetUtilizationRates\0") else {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                let _ = FreeLibrary(lib);
                return None;
            };
            let Some(mem_raw) = sym(b"nvmlDeviceGetMemoryInfo\0") else {
                if let Some(s) = shutdown {
                    let _ = s();
                }
                let _ = FreeLibrary(lib);
                return None;
            };

            Some(Self {
                lib,
                shutdown,
                get_count: std::mem::transmute::<RawSym, FnCount>(cnt_raw),
                get_handle: std::mem::transmute::<RawSym, FnHandle>(hdl_raw),
                get_name: std::mem::transmute::<RawSym, FnName>(name_raw),
                get_util: std::mem::transmute::<RawSym, FnUtil>(util_raw),
                get_mem: std::mem::transmute::<RawSym, FnMem>(mem_raw),
                get_temp: sym(b"nvmlDeviceGetTemperature\0").map(|f| std::mem::transmute::<RawSym, FnTemp>(f)),
                get_power: sym(b"nvmlDeviceGetPowerUsage\0").map(|f| std::mem::transmute::<RawSym, FnPower>(f)),
            })
        }
    }

    fn query_gpus(&self) -> Vec<GpuInfo> {
        let mut count: c_uint = 0;
        if unsafe { (self.get_count)(&mut count) } != 0 || count == 0 {
            return Vec::new();
        }
        let cap = (count as usize).min(MAX_GPUS);
        let mut out = Vec::with_capacity(cap);
        for idx in 0..cap as c_uint {
            let mut dev: NvmlDevice = std::ptr::null_mut();
            if unsafe { (self.get_handle)(idx, &mut dev) } != 0 || dev.is_null() {
                continue;
            }
            let mut name_buf = [0 as c_char; 96];
            let name = if unsafe { (self.get_name)(dev, name_buf.as_mut_ptr(), name_buf.len() as c_uint) } == 0
            {
                unsafe { CStr::from_ptr(name_buf.as_ptr()) }.to_string_lossy().trim().to_owned()
            } else {
                format!("NVIDIA GPU {idx}")
            };
            let mut util = NvmlUtilization { gpu: 0, memory: 0 };
            let _ = unsafe { (self.get_util)(dev, &mut util) };
            let mut mem = NvmlMemory { total: 0, free: 0, used: 0 };
            let _ = unsafe { (self.get_mem)(dev, &mut mem) };

            let temp = self.get_temp.and_then(|f| {
                let mut t: c_uint = 0;
                (unsafe { f(dev, 0, &mut t) } == 0 && (1..=150).contains(&t)).then_some(f64::from(t))
            });
            let power_w = self.get_power.and_then(|f| {
                let mut mw: c_uint = 0;
                (unsafe { f(dev, &mut mw) } == 0 && mw > 0).then(|| round2_f64(f64::from(mw) / 1000.0))
            });

            out.push(GpuInfo {
                name,
                util: f64::from(util.gpu.min(100)),
                mem_used: mem.used.min(mem.total),
                mem_total: mem.total,
                temp,
                power_w,
            });
        }
        out
    }
}

#[derive(Default, Clone)]
pub(super) struct WindowsResources {
    pub disks: Option<(u64, u64, Vec<super::DiskMount>)>,
    pub gpus: Vec<GpuInfo>,
    pub smart: Vec<SmartInfo>,
    pub temp: Option<f32>,
}

pub(super) fn collect_in_background() -> Arc<Mutex<WindowsResources>> {
    let snapshot = Arc::new(Mutex::new(WindowsResources::default()));
    let sink = Arc::downgrade(&snapshot);
    let spawned = std::thread::Builder::new().name("windows-metrics".into())
        .spawn(move || resource_worker(sink));
    if let Err(err) = spawned {
        eprintln!("cannot start Windows resource worker: {err}");
    }
    let sink = Arc::downgrade(&snapshot);
    if let Err(err) = std::thread::Builder::new().name("windows-disks".into()).spawn(move || disk_worker(sink)) {
        eprintln!("cannot start Windows disk worker: {err}");
    }
    snapshot
}

fn disk_worker(sink: Weak<Mutex<WindowsResources>>) {
    while sink.strong_count() > 0 {
        let disks = super::windows::scan_fixed_drives();
        let Some(sink) = sink.upgrade() else { return };
        if let Ok(mut state) = sink.lock() {
            state.disks = Some(disks);
        }
        drop(sink);
        std::thread::sleep(Duration::from_secs(30));
    }
}

fn resource_worker(sink: Weak<Mutex<WindowsResources>>) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    let mut sampler = WinExtCollector::new();
    while sink.strong_count() > 0 {
        let (gpus, smart, temp) = runtime.block_on(sampler.sample(Instant::now()));
        let Some(sink) = sink.upgrade() else { return };
        if let Ok(mut state) = sink.lock() {
            state.gpus = gpus;
            state.smart = smart;
            state.temp = temp;
        }
        drop(sink);
        std::thread::sleep(Duration::from_secs(3));
    }
}

struct WinExtCollector {
    nvml: Option<WinNvml>,
    smi_checked: bool,
    smi_available: bool,
    last_gpu_at: Option<Instant>,
    cached_gpus: Vec<GpuInfo>,
    last_smart_at: Option<Instant>,
    cached_smart: Vec<SmartInfo>,
}

impl WinExtCollector {
    pub(super) fn new() -> Self {
        Self {
            nvml: WinNvml::try_load(),
            smi_checked: false,
            smi_available: false,
            last_gpu_at: None,
            cached_gpus: Vec::new(),
            last_smart_at: None,
            cached_smart: Vec::new(),
        }
    }

    async fn sample(&mut self, now: Instant) -> (Vec<GpuInfo>, Vec<SmartInfo>, Option<f32>) {
        let gpu_interval = if self.nvml.is_some() { GPU_CADENCE } else { SMI_CADENCE };
        if self.last_gpu_at.is_none_or(|t| now.saturating_duration_since(t) >= gpu_interval) {
            self.last_gpu_at = Some(now);
            self.cached_gpus = self.collect_gpus().await;
        }
        if self.last_smart_at.is_none_or(|t| now.saturating_duration_since(t) >= SMART_CADENCE) {
            self.last_smart_at = Some(now);
            self.cached_smart = collect_windows_smart().await;
        }

        let max_temp = self
            .cached_gpus
            .iter()
            .filter_map(|g| g.temp)
            .chain(self.cached_smart.iter().filter_map(|s| s.temp))
            .fold(None::<f64>, |acc, t| Some(acc.map_or(t, | prev| prev.max(t))))
            .map(|t| t as f32);

        (self.cached_gpus.clone(), self.cached_smart.clone(), max_temp)
    }

    async fn collect_gpus(&mut self) -> Vec<GpuInfo> {
        if let Some(nvml) = &self.nvml {
            let list = nvml.query_gpus();
            if !list.is_empty() {
                return list;
            }
        }
        if !self.smi_checked {
            self.smi_checked = true;
            if let Some(csv) = query_nvidia_smi().await {
                let parsed = parse_nvidia_smi_csv(&csv);
                self.smi_available = !parsed.is_empty();
                return parsed;
            }
            return Vec::new();
        }
        if self.smi_available {
            if let Some(csv) = query_nvidia_smi().await {
                return parse_nvidia_smi_csv(&csv);
            }
        }
        Vec::new()
    }
}

async fn query_nvidia_smi() -> Option<String> {
    let mut command = Command::new("nvidia-smi");
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), command.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn collect_windows_smart() -> Vec<SmartInfo> {
    let mut out = Vec::new();
    for idx in 0..MAX_SMART_DISKS.min(8) {
        let dev_tag = format!("pd{idx}");
        if let Some(smart) = query_smartctl_drive(&dev_tag, &format!("/dev/pd{idx}")).await {
            out.push(smart);
            continue;
        }
        if let Some(ioctl_info) = query_ioctl_drive(idx) {
            out.push(ioctl_info);
        }
    }
    out
}

async fn query_smartctl_drive(label: &str, target: &str) -> Option<SmartInfo> {
    let mut command = Command::new("smartctl");
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-j", "-a", "-n", "standby", target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), command.output()).await.ok()?.ok()?;
    if out.stdout.is_empty() {
        return None;
    }
    parse_smartctl_json(label, &out.stdout)
}

fn query_ioctl_drive(idx: usize) -> Option<SmartInfo> {
    let path_wide: Vec<u16> = format!("\\\\.\\PhysicalDrive{idx}\0").encode_utf16().collect();
    // `dwDesiredAccess = 0` queries storage metadata & SMART failure prediction
    // without requiring exclusive disk access or spinning up sleeping drives.
    let handle: HANDLE = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return None;
    }

    let model = query_storage_model(handle);
    let failing = query_storage_predict_failure(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }

    let model = model?;
    let health = match failing {
        Some(true) => "crit",
        Some(false) => "ok",
        None => "unknown",
    };
    Some(SmartInfo {
        device: format!("PhysicalDrive{idx}"),
        model,
        health: health.into(),
        temp: None,
        wear_pct: None,
        power_hours: None,
    })
}

fn query_storage_model(handle: HANDLE) -> Option<String> {
    #[repr(C, align(8))]
    struct AlignedBuf([u8; 1024]);

    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut out_buf = AlignedBuf([0u8; 1024]);
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast::<c_void>(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            out_buf.0.as_mut_ptr().cast::<c_void>(),
            out_buf.0.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let limit = (returned as usize).min(out_buf.0.len());
    if ok == 0 || limit < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return None;
    }
    let desc = unsafe { std::ptr::read_unaligned(out_buf.0.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>()) };
    let read_cstr = |off: u32| -> &str {
        let idx = off as usize;
        if idx == 0 || idx >= limit {
            return "";
        }
        let slice = &out_buf.0[idx..limit];
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        std::str::from_utf8(&slice[..end]).unwrap_or("").trim()
    };
    let vendor = read_cstr(desc.VendorIdOffset);
    let product = read_cstr(desc.ProductIdOffset);
    let combined = if vendor.is_empty() || product.starts_with(vendor) {
        product.to_owned()
    } else if product.is_empty() {
        vendor.to_owned()
    } else {
        format!("{vendor} {product}")
    };
    let trimmed = combined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn query_storage_predict_failure(handle: HANDLE) -> Option<bool> {
    let mut pred = StoragePredictFailure {
        predict_failure: 0,
        vendor_specific: [0u8; 512],
    };
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_PREDICT_FAILURE,
            std::ptr::null(),
            0,
            (&raw mut pred).cast::<c_void>(),
            std::mem::size_of::<StoragePredictFailure>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(pred.predict_failure != 0)
}
