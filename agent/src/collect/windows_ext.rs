//! Native Windows deep hardware telemetry (`#[cfg(windows)]`):
//! - Dynamic `nvml.dll` loading (`LoadLibraryExW`) + `nvidia-smi` fallback for GPUs
//! - `DeviceIoControl` (`IOCTL_STORAGE_QUERY_PROPERTY` + `IOCTL_STORAGE_PREDICT_FAILURE`) + `smartctl` for S.M.A.R.T.

use std::ffi::c_void;
use std::process::Stdio;
use tokio::process::Command;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, IOCTL_STORAGE_PREDICT_FAILURE,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::hw_parsers::{parse_nvidia_smi_csv, parse_smartctl_json, MAX_SMART_DISKS};
use super::native_gpu::{Nvml, SMI_FIELDS};
use super::refresh::{device_temperature, DeviceFeed, Refresh};
use super::{GpuInfo, SmartInfo};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GPU_CADENCE: Duration = Duration::from_secs(3);
const SMI_CADENCE: Duration = Duration::from_secs(10);
const SMART_CADENCE: Duration = Duration::from_secs(600);

#[repr(C)]
struct StoragePredictFailure {
    predict_failure: u32,
    vendor_specific: [u8; 512],
}

pub(super) fn collect_in_background() -> DeviceFeed {
    DeviceFeed::start_with("windows-metrics", GPU_CADENCE, || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        let mut sampler = WinExtCollector::new();
        Some(move |now| runtime.block_on(sampler.sample(now)))
    })
}

#[derive(Default)]
struct WinExtCollector {
    nvml: Option<Nvml>,
    smi_available: Option<bool>,
    gpu_refresh: Refresh,
    cached_gpus: Vec<GpuInfo>,
    smart_refresh: Refresh,
    cached_smart: Vec<SmartInfo>,
}

impl WinExtCollector {
    pub(super) fn new() -> Self {
        Self {
            nvml: Nvml::try_load(),
            ..Default::default()
        }
    }

    async fn sample(&mut self, now: Instant) -> (Vec<GpuInfo>, Vec<SmartInfo>, Option<f32>) {
        let gpu_interval = if self.nvml.is_some() { GPU_CADENCE } else { SMI_CADENCE };
        if self.gpu_refresh.due(now, gpu_interval) {
            self.cached_gpus = self.collect_gpus().await;
        }
        if self.smart_refresh.due(now, SMART_CADENCE) {
            self.cached_smart = collect_windows_smart().await;
        }

        let max_temp = device_temperature(&self.cached_gpus, &self.cached_smart);
        (self.cached_gpus.clone(), self.cached_smart.clone(), max_temp)
    }

    async fn collect_gpus(&mut self) -> Vec<GpuInfo> {
        if let Some(nvml) = &self.nvml {
            let list = nvml.query_gpus();
            if !list.is_empty() {
                return list;
            }
        }
        if self.smi_available == Some(false) {
            return Vec::new();
        }
        let readings = query_nvidia_smi().await.as_deref().map(parse_nvidia_smi_csv).unwrap_or_default();
        // Only the first probe determines availability; retry transient failures thereafter.
        self.smi_available.get_or_insert(!readings.is_empty());
        readings
    }
}

async fn query_nvidia_smi() -> Option<String> {
    let mut command = Command::new("nvidia-smi");
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args(SMI_FIELDS)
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
