//! Native macOS Apple Silicon / Intel GPU (`IOKit` `IOAccelerator`) and
//! low-frequency NVMe S.M.A.R.T. collector (`#[cfg(target_os = "macos")]`).

use std::ffi::{c_char, c_int, c_long, c_void, CStr};
use std::path::Path;
use std::time::Duration;

use super::refresh::{device_temperature, run_cmd_bounded, Background, Refresh};
use super::hw_parsers::{parse_smartctl_json, MAX_GPUS};
use super::{round2_f64, GpuInfo, SmartInfo};

const GPU_CADENCE: Duration = Duration::from_secs(3);
const SMART_CADENCE: Duration = Duration::from_secs(600);
const SMARTCTL_TIMEOUT: Duration = Duration::from_secs(2);

type CFTypeRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFTypeID = usize;
type CFStringEncoding = u32;
type CFNumberType = c_long;

const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: CFNumberType = 4;
const KERN_SUCCESS: c_int = 0;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFDictionaryRef;
    fn IOServiceGetMatchingServices(main_port: u32, matching: CFDictionaryRef, existing: *mut u32) -> c_int;
    fn IOIteratorNext(iterator: u32) -> u32;
    fn IORegistryEntryCreateCFProperties(
        entry: u32,
        properties: *mut CFDictionaryRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> c_int;
    fn IOObjectRelease(object: u32) -> c_int;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: CFStringEncoding,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: c_long,
        encoding: CFStringEncoding,
    ) -> u8;
    fn CFNumberGetValue(number: CFNumberRef, the_type: CFNumberType, value_ptr: *mut c_void) -> u8;
}

pub(super) type MacExtCollector = Background<(Vec<GpuInfo>, Vec<SmartInfo>, Option<f32>)>;

pub(super) fn collect_in_background() -> MacExtCollector {
    let mut smart = Vec::new();
    let mut refresh = Refresh::default();
    Background::start("macos-hw", GPU_CADENCE, move |now| {
        let gpus = query_iokit_gpus();
        if refresh.due(now, SMART_CADENCE) {
            smart = query_macos_smart();
        }
        let temp = device_temperature(&gpus, &smart);
        (gpus, smart.clone(), temp)
    })
}

fn cf_str(key: &CStr) -> Option<CFStringRef> {
    let s = unsafe { CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    (!s.is_null()).then_some(s)
}

fn dict_get_string(dict: CFDictionaryRef, key: &CStr) -> Option<String> {
    let k = cf_str(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, k) };
    unsafe { CFRelease(k) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = [0 as c_char; 128];
    let ok = unsafe { CFStringGetCString(val, buf.as_mut_ptr(), buf.len() as c_long, K_CF_STRING_ENCODING_UTF8) };
    if ok == 0 {
        return None;
    }
    let text = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn dict_get_i64(dict: CFDictionaryRef, key: &CStr) -> Option<i64> {
    let k = cf_str(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, k) };
    unsafe { CFRelease(k) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut n: i64 = 0;
    let ok = unsafe { CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&raw mut n).cast::<c_void>()) };
    (ok != 0).then_some(n)
}

fn dict_get_subdict(dict: CFDictionaryRef, key: &CStr) -> Option<CFDictionaryRef> {
    let k = cf_str(key)?;
    let val = unsafe { CFDictionaryGetValue(dict, k) };
    unsafe { CFRelease(k) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFDictionaryGetTypeID() } {
        return None;
    }
    Some(val)
}

fn query_iokit_gpus() -> Vec<GpuInfo> {
    let matching = unsafe { IOServiceMatching(c"IOAccelerator".as_ptr()) };
    if matching.is_null() {
        return Vec::new();
    }
    let mut iter: u32 = 0;
    // Note: `IOServiceGetMatchingServices` consumes one reference on `matching`.
    if unsafe { IOServiceGetMatchingServices(0, matching, &mut iter) } != KERN_SUCCESS || iter == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    loop {
        let entry = unsafe { IOIteratorNext(iter) };
        if entry == 0 {
            break;
        }
        if out.len() < MAX_GPUS {
            let mut props: CFDictionaryRef = std::ptr::null();
            let kr = unsafe { IORegistryEntryCreateCFProperties(entry, &mut props, std::ptr::null(), 0) };
            if kr == KERN_SUCCESS && !props.is_null() {
                if let Some(gpu) = extract_iokit_gpu(props) {
                    if !out.iter().any(|g: &GpuInfo| g.name == gpu.name && g.mem_used == gpu.mem_used) {
                        out.push(gpu);
                    }
                }
                unsafe { CFRelease(props) };
            }
        }
        unsafe {
            let _ = IOObjectRelease(entry);
        }
    }
    unsafe {
        let _ = IOObjectRelease(iter);
    }
    out
}

fn extract_iokit_gpu(props: CFDictionaryRef) -> Option<GpuInfo> {
    let perf = dict_get_subdict(props, c"PerformanceStatistics")?;
    let name = dict_get_string(props, c"model")
        .or_else(|| dict_get_string(props, c"IOClass"))
        .unwrap_or_else(|| "Apple GPU".into());

    let util_raw = dict_get_i64(perf, c"Device Utilization %")
        .or_else(|| dict_get_i64(perf, c"Renderer Utilization %"))
        .or_else(|| dict_get_i64(perf, c"GPU Activity(%)"))
        .unwrap_or(0)
        .clamp(0, 100);

    let mem_used = dict_get_i64(perf, c"In use system memory")
        .or_else(|| dict_get_i64(perf, c"vramUsedBytes"))
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);

    let mem_total = dict_get_i64(perf, c"Alloc system memory")
        .or_else(|| dict_get_i64(props, c"VRAM,totalMB").map(|mb| mb.saturating_mul(1024 * 1024)))
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(mem_used)
        .max(mem_used);

    let temp = dict_get_i64(perf, c"Temperature(C)")
        .filter(|&c| (1..=150).contains(&c))
        .map(|c| round2_f64(c as f64));

    Some(GpuInfo {
        name,
        util: f64::from(util_raw as u32),
        mem_used,
        mem_total,
        temp,
        power_w: None,
    })
}

fn query_macos_smart() -> Vec<SmartInfo> {
    let candidates = ["/opt/homebrew/sbin/smartctl", "/usr/local/sbin/smartctl", "smartctl"];
    for bin in candidates {
        if bin.starts_with('/') && !Path::new(bin).exists() {
            continue;
        }
        let Some(stdout) = run_cmd_bounded(bin, &["-j", "-a", "disk0"], SMARTCTL_TIMEOUT) else {
            if bin.starts_with('/') {
                break;
            }
            continue;
        };
        if let Some(info) = parse_smartctl_json("disk0", &stdout) {
            return vec![info];
        }
        break;
    }
    Vec::new()
}
