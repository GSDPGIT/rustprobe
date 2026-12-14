//! The driver ABI and sampling loop are shared; library lifetime belongs to the caller.
use super::{hw_parsers::MAX_GPUS, round2_f64, GpuInfo};
use std::ffi::{c_char, c_uint, c_ulonglong, c_void, CStr};
use std::ptr;

pub(super) const SMI_FIELDS: [&str; 2] = [
    "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
    "--format=csv,noheader,nounits",
];

#[cfg(windows)]
type Status = c_uint;
#[cfg(target_os = "linux")]
type Status = std::ffi::c_int;
type Device = *mut c_void;
type Lifecycle = unsafe extern "C" fn() -> Status;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

struct Library(*mut c_void);

// SAFETY: Linux keeps the initialized library in a process-wide OnceLock. Its
// entry points are thread-safe and the handle is never closed during use.
#[cfg(target_os = "linux")]
unsafe impl Send for Library {}
#[cfg(target_os = "linux")]
unsafe impl Sync for Library {}

impl Library {
    fn open() -> Option<Self> {
        #[cfg(target_os = "linux")]
        let handle = unsafe {
            libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
        };
        #[cfg(windows)]
        let handle = {
            use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
            let dll: Vec<_> = "nvml.dll\0".encode_utf16().collect();
            unsafe { LoadLibraryExW(dll.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
        };
        (!handle.is_null()).then(|| Self(handle))
    }

    // SAFETY: T must be the exact function pointer type exported under this name.
    unsafe fn resolve<T: Copy>(&self, symbol: &CStr) -> Option<T> {
        #[cfg(target_os = "linux")]
        let address = unsafe { libc::dlsym(self.0, symbol.as_ptr()) };
        #[cfg(windows)]
        let address = {
            use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
            unsafe { GetProcAddress(self.0, symbol.as_ptr().cast()) }? as *mut c_void
        };
        if address.is_null() || size_of::<T>() != size_of::<*mut c_void>() {
            return None;
        }
        Some(unsafe { ptr::read((&raw const address).cast::<T>()) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // A failed lookup also releases the handle, before initialization.
        unsafe {
            #[cfg(target_os = "linux")]
            libc::dlclose(self.0);
            #[cfg(windows)]
            windows_sys::Win32::Foundation::FreeLibrary(self.0);
        }
    }
}

pub(super) struct Nvml {
    _library: Library,
    shutdown: Option<Lifecycle>,
    count: unsafe extern "C" fn(*mut c_uint) -> Status,
    device: unsafe extern "C" fn(c_uint, *mut Device) -> Status,
    name: unsafe extern "C" fn(Device, *mut c_char, c_uint) -> Status,
    utilization: unsafe extern "C" fn(Device, *mut Utilization) -> Status,
    memory: unsafe extern "C" fn(Device, *mut Memory) -> Status,
    temperature: Option<unsafe extern "C" fn(Device, c_uint, *mut c_uint) -> Status>,
    power: Option<unsafe extern "C" fn(Device, *mut c_uint) -> Status>,
}

impl Drop for Nvml {
    fn drop(&mut self) {
        if let Some(stop) = self.shutdown {
            unsafe { stop() };
        }
    }
}

impl Nvml {
    pub(super) fn try_load() -> Option<Self> {
        let lib = Library::open()?;
        // SAFETY: all signatures match the driver ABI; both symbol versions
        // have identical signatures. The library outlives every call.
        unsafe {
            let start: Lifecycle = lib.resolve(c"nvmlInit_v2").or_else(|| lib.resolve(c"nvmlInit"))?;
            let count = lib.resolve(c"nvmlDeviceGetCount_v2").or_else(|| lib.resolve(c"nvmlDeviceGetCount"))?;
            let device = lib.resolve(c"nvmlDeviceGetHandleByIndex_v2")
                .or_else(|| lib.resolve(c"nvmlDeviceGetHandleByIndex"))?;
            let name = lib.resolve(c"nvmlDeviceGetName")?;
            let utilization = lib.resolve(c"nvmlDeviceGetUtilizationRates")?;
            let memory = lib.resolve(c"nvmlDeviceGetMemoryInfo")?;
            let temperature = lib.resolve(c"nvmlDeviceGetTemperature");
            let power = lib.resolve(c"nvmlDeviceGetPowerUsage");
            // Linux falls back to CLI if either extension is absent.
            if cfg!(target_os = "linux") && (temperature.is_none() || power.is_none()) {
                return None;
            }
            if start() != 0 {
                return None;
            }
            Some(Self {
                shutdown: lib.resolve(c"nvmlShutdown"),
                _library: lib,
                count,
                device,
                name,
                utilization,
                memory,
                temperature,
                power,
            })
        }
    }

    pub(super) fn query_gpus(&self) -> Vec<GpuInfo> {
        let mut count = 0;
        if unsafe { (self.count)(&mut count) } != 0 {
            return Vec::new();
        }
        (0..count.min(MAX_GPUS as c_uint)).filter_map(|idx| self.sample(idx)).collect()
    }

    fn sample(&self, index: c_uint) -> Option<GpuInfo> {
        let mut handle = ptr::null_mut();
        if unsafe { (self.device)(index, &mut handle) } != 0 || handle.is_null() {
            return None;
        }
        // Reserve a trailing NUL even for drivers that fill the entire buffer.
        let mut label = [0 as c_char; 97];
        let capacity = if cfg!(windows) { 96 } else { 95 };
        let name = if unsafe { (self.name)(handle, label.as_mut_ptr(), capacity) } == 0 {
            unsafe { CStr::from_ptr(label.as_ptr()) }.to_string_lossy().trim().to_owned()
        } else {
            format!("NVIDIA GPU {index}")
        };
        let mut load = Utilization::default();
        let mut ram = Memory::default();
        if unsafe { (self.utilization)(handle, &mut load) } != 0 && cfg!(target_os = "linux") {
            load.gpu = 0;
        }
        if unsafe { (self.memory)(handle, &mut ram) } != 0 && cfg!(target_os = "linux") {
            ram = Memory::default();
        }
        let temp = self.temperature.and_then(|read| {
            let mut degrees = 0;
            (unsafe { read(handle, 0, &mut degrees) } == 0 && (1..=150).contains(&degrees))
                .then_some(f64::from(degrees))
        });
        let power_w = self.power.and_then(|read| {
            let mut mw = 0;
            (unsafe { read(handle, &mut mw) } == 0 && mw > 0).then(|| round2_f64(f64::from(mw) / 1000.0))
        });
        Some(GpuInfo {
            name,
            util: f64::from(load.gpu.min(100)),
            mem_used: ram.used.min(ram.total),
            mem_total: ram.total,
            temp,
            power_w,
        })
    }
}
