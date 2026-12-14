//! Low-frequency cached Linux hardware & container telemetry (`#[cfg(target_os = "linux")]`):
//! - Docker / Podman containers via read-only Unix domain socket + cgroup CPU/mem (10s TTL)
//! - NVIDIA (NVML `dlopen` / `nvidia-smi` / `/proc/driver/nvidia`) + AMD/Intel DRM GPUs (5s TTL)
//! - NVMe sysfs + non-waking `smartctl -j -A -H -n standby` S.M.A.R.T. health (30min TTL)

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void, CStr};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::hw_parsers::{
    decode_http_json_body, parse_cgroup_cpu_usec, parse_cgroup_mem_stat, parse_containers_json,
    parse_nvidia_proc_info, parse_nvidia_smi_csv, parse_smartctl_json, scan_drm_gpus_in,
    scan_nvme_sysfs_in, MAX_GPUS, MAX_SMART_DISKS,
};
use super::linux::{read_into, read_small_str, read_trim};
use super::{round2_f64, ContainerInfo, GpuInfo, SmartInfo};

const CONTAINER_TTL: Duration = Duration::from_secs(10);
const GPU_TTL: Duration = Duration::from_secs(5);
const SMART_TTL: Duration = Duration::from_secs(30 * 60);

const SOCKET_CANDIDATES: &[&str] = &[
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/run/podman/podman.sock",
];

type ExtSample = (Option<u64>, Option<u64>, Vec<ContainerInfo>, Vec<GpuInfo>, Vec<SmartInfo>);

#[derive(Default, Clone)]
struct ExtSnapshot {
    containers_running: Option<u64>,
    containers_total: Option<u64>,
    containers: Vec<ContainerInfo>,
    gpus: Vec<GpuInfo>,
    smart: Vec<SmartInfo>,
}

pub(super) struct ExtCollector {
    snapshot: Arc<Mutex<ExtSnapshot>>,
}

impl ExtCollector {
    pub(super) fn new(host_cores: u32) -> Self {
        let snapshot = Arc::new(Mutex::new(ExtSnapshot::default()));
        let sink = Arc::downgrade(&snapshot);
        if let Err(err) = std::thread::Builder::new()
            .name("linux-hw".into())
            .spawn(move || ext_worker(host_cores, sink))
        {
            eprintln!("cannot start Linux hardware worker: {err}");
        }
        Self { snapshot }
    }

    pub(super) fn sample(&mut self, _now: Instant) -> ExtSample {
        let Ok(g) = self.snapshot.lock() else {
            return (None, None, Vec::new(), Vec::new(), Vec::new());
        };
        (
            g.containers_running,
            g.containers_total,
            g.containers.clone(),
            g.gpus.clone(),
            g.smart.clone(),
        )
    }
}

fn ext_worker(host_cores: u32, sink: Weak<Mutex<ExtSnapshot>>) {
    let mut sampler = LinuxExtSampler::new(host_cores);
    while sink.strong_count() > 0 {
        let snap = sampler.poll(Instant::now());
        let Some(shared) = sink.upgrade() else {
            return;
        };
        if let Ok(mut state) = shared.lock() {
            *state = snap;
        }
        drop(shared);
        for _ in 0..10 {
            if sink.strong_count() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

struct LinuxExtSampler {
    max_cpu_pct: f64,
    last_containers_at: Option<Instant>,
    containers_running: Option<u64>,
    containers_total: Option<u64>,
    containers: Vec<ContainerInfo>,
    prev_cgroup_cpu: HashMap<String, (u64, Instant)>,
    cgroup_dir_cache: HashMap<String, Option<PathBuf>>,
    last_gpu_at: Option<Instant>,
    gpus: Vec<GpuInfo>,
    last_smart_at: Option<Instant>,
    smart: Vec<SmartInfo>,
    buf: String,
}

impl LinuxExtSampler {
    fn new(host_cores: u32) -> Self {
        Self {
            max_cpu_pct: f64::from(host_cores.max(1)) * 100.0,
            last_containers_at: None,
            containers_running: None,
            containers_total: None,
            containers: Vec::new(),
            prev_cgroup_cpu: HashMap::new(),
            cgroup_dir_cache: HashMap::new(),
            last_gpu_at: None,
            gpus: Vec::new(),
            last_smart_at: None,
            smart: Vec::new(),
            buf: String::with_capacity(4096),
        }
    }

    fn poll(&mut self, now: Instant) -> ExtSnapshot {
        if self.last_containers_at.is_none_or(|t| now.saturating_duration_since(t) >= CONTAINER_TTL) {
            self.refresh_containers(now);
            self.last_containers_at = Some(now);
        }
        if self.last_gpu_at.is_none_or(|t| now.saturating_duration_since(t) >= GPU_TTL) {
            self.gpus = collect_linux_gpus();
            self.last_gpu_at = Some(now);
        }
        if self.last_smart_at.is_none_or(|t| now.saturating_duration_since(t) >= SMART_TTL) {
            self.smart = collect_linux_smart();
            self.last_smart_at = Some(now);
        }
        ExtSnapshot {
            containers_running: self.containers_running,
            containers_total: self.containers_total,
            containers: self.containers.clone(),
            gpus: self.gpus.clone(),
            smart: self.smart.clone(),
        }
    }

    fn refresh_containers(&mut self, now: Instant) {
        let Some(resp) = query_container_socket() else {
            self.containers_running = None;
            self.containers_total = None;
            self.containers.clear();
            self.prev_cgroup_cpu.clear();
            return;
        };
        let Some(json_body) = decode_http_json_body(&resp) else {
            self.containers_running = None;
            self.containers_total = None;
            self.containers.clear();
            return;
        };
        let Some((running, total, raw_list)) = parse_containers_json(&json_body) else {
            self.containers_running = None;
            self.containers_total = None;
            self.containers.clear();
            return;
        };

        let mut active_ids = Vec::with_capacity(raw_list.len());
        let mut out = Vec::with_capacity(raw_list.len());

        for raw in raw_list {
            let (cpu, mem) = if raw.state == "running" && !raw.id.is_empty() {
                active_ids.push(raw.id.clone());
                self.read_container_cgroup_metrics(&raw.id, now)
            } else {
                (0.0, 0)
            };
            out.push(ContainerInfo {
                name: raw.name,
                image: raw.image,
                state: raw.state,
                status: raw.status,
                cpu: round2_f64(cpu),
                mem,
            });
        }

        if self.prev_cgroup_cpu.len() > active_ids.len() {
            self.prev_cgroup_cpu.retain(|id, _| active_ids.iter().any(|a| a == id));
        }
        if self.cgroup_dir_cache.len() > 128 {
            self.cgroup_dir_cache.clear();
        }

        self.containers_running = Some(running);
        self.containers_total = Some(total);
        self.containers = out;
    }

    fn read_container_cgroup_metrics(&mut self, id: &str, now: Instant) -> (f64, u64) {
        let cg_dir = match self.cgroup_dir_cache.get(id) {
            Some(Some(p)) if p.exists() => Some(p.clone()),
            _ => {
                let found = find_container_cgroup_dir(id);
                self.cgroup_dir_cache.insert(id.to_owned(), found.clone());
                found
            }
        };
        let Some(dir) = cg_dir else {
            return (0.0, 0);
        };

        let mut small = [0u8; 64];
        // Memory: cgroup v2 `memory.current` minus reclaimable file cache, or v1 `memory.usage_in_bytes`.
        let mem = if let Some(cur_str) = read_small_str(dir.join("memory.current"), &mut small) {
            let cur = cur_str.trim().parse::<u64>().unwrap_or(0);
            let reclaim = if read_into(dir.join("memory.stat"), &mut self.buf) {
                parse_cgroup_mem_stat(&self.buf)
            } else {
                0
            };
            cur.saturating_sub(reclaim)
        } else if let Some(v1_str) = read_small_str(dir.join("memory.usage_in_bytes"), &mut small) {
            v1_str.trim().parse::<u64>().unwrap_or(0)
        } else {
            0
        };

        // CPU%: delta `usage_usec` over wall-clock elapsed microseconds.
        let usec_now = if read_into(dir.join("cpu.stat"), &mut self.buf) {
            parse_cgroup_cpu_usec(&self.buf)
        } else if let Some(v1_cpu) = read_small_str(dir.join("cpuacct.usage"), &mut small) {
            parse_cgroup_cpu_usec(v1_cpu)
        } else {
            None
        };

        let cpu = match usec_now {
            Some(cur_u) => {
                let pct = if let Some(&(prev_u, prev_at)) = self.prev_cgroup_cpu.get(id) {
                    let wall_u = now.saturating_duration_since(prev_at).as_micros() as f64;
                    if wall_u > 0.0 && cur_u >= prev_u {
                        (((cur_u - prev_u) as f64 / wall_u) * 100.0).clamp(0.0, self.max_cpu_pct)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                self.prev_cgroup_cpu.insert(id.to_owned(), (cur_u, now));
                pct
            }
            None => 0.0,
        };

        (cpu, mem)
    }
}

fn query_container_socket() -> Option<Vec<u8>> {
    const REQ: &[u8] =
        b"GET /containers/json?all=1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    const MAX_RESP_BYTES: u64 = 256 * 1024;

    for &sock in SOCKET_CANDIDATES {
        if fs::metadata(sock).is_err() {
            continue;
        }
        let Ok(mut stream) = UnixStream::connect(sock) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
        if stream.write_all(REQ).is_err() {
            continue;
        }
        let mut resp = Vec::with_capacity(4096);
        if stream.take(MAX_RESP_BYTES).read_to_end(&mut resp).is_ok() && !resp.is_empty() {
            return Some(resp);
        }
    }
    None
}

fn find_container_cgroup_dir(id: &str) -> Option<PathBuf> {
    if id.len() < 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let cg_root = Path::new("/sys/fs/cgroup");
    let direct = [
        cg_root.join(format!("system.slice/docker-{id}.scope")),
        cg_root.join(format!("docker/{id}")),
        cg_root.join(format!("machine.slice/libpod-{id}.scope")),
        cg_root.join(format!("libpod_parent/libpod-{id}")),
        cg_root.join(format!("memory/docker/{id}")),
    ];
    for p in direct {
        if p.exists() {
            return Some(p);
        }
    }

    // Rootless Podman / custom systemd slices place scopes under `user.slice/user-*.slice/...`.
    let targets = [format!("docker-{id}.scope"), format!("libpod-{id}.scope")];
    let entries = fs::read_dir(cg_root).ok()?;
    for e1 in entries.flatten() {
        let p1 = e1.path();
        if !e1.file_name().as_encoded_bytes().ends_with(b".slice") {
            continue;
        }
        for t in &targets {
            let cand = p1.join(t);
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

// ---- NVIDIA Dynamic NVML (`dlopen`) + DRM GPU Discovery ----

#[repr(C)]
struct NvmlUtilization {
    gpu: c_uint,
    _memory: c_uint,
}

#[repr(C)]
struct NvmlMemory {
    total: c_ulonglong,
    _free: c_ulonglong,
    used: c_ulonglong,
}

type NvmlDevice = *mut c_void;

struct NvmlLib {
    device_get_count: unsafe extern "C" fn(*mut c_uint) -> c_int,
    device_get_handle: unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> c_int,
    device_get_name: unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> c_int,
    device_get_util: unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> c_int,
    device_get_mem: unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> c_int,
    device_get_temp: unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> c_int,
    device_get_power: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> c_int,
}

// SAFETY: NVML entry points are process-global thread-safe C functions once `nvmlInit_v2` succeeds,
// and the loaded `libnvidia-ml.so.1` handle remains resident for the lifetime of the agent.
unsafe impl Send for NvmlLib {}
unsafe impl Sync for NvmlLib {}

unsafe fn load_sym<F: Copy>(handle: *mut c_void, name: &CStr) -> Option<F> {
    let raw = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    // Verify pointer sizes match before copying function pointer value.
    if std::mem::size_of::<F>() != std::mem::size_of::<*mut c_void>() {
        return None;
    }
    Some(unsafe { std::ptr::read(&raw const raw as *const F) })
}

fn nvml() -> Option<&'static NvmlLib> {
    static LIB: OnceLock<Option<NvmlLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: Passing valid null-terminated library name with local binding; returns NULL on static musl or missing driver.
        let handle = unsafe {
            libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
        };
        if handle.is_null() {
            return None;
        }
        type InitFn = unsafe extern "C" fn() -> c_int;
        let init: InitFn = unsafe { load_sym(handle, c"nvmlInit_v2") }
            .or_else(|| unsafe { load_sym(handle, c"nvmlInit") })?;
        if unsafe { init() } != 0 {
            unsafe {
                let _ = libc::dlclose(handle);
            }
            return None;
        }

        let device_get_count = (unsafe {
            load_sym(handle, c"nvmlDeviceGetCount_v2")
                .or_else(|| load_sym(handle, c"nvmlDeviceGetCount"))
        })?;
        let device_get_handle = (unsafe {
            load_sym(handle, c"nvmlDeviceGetHandleByIndex_v2")
                .or_else(|| load_sym(handle, c"nvmlDeviceGetHandleByIndex"))
        })?;
        let device_get_name = (unsafe { load_sym(handle, c"nvmlDeviceGetName") })?;
        let device_get_util = (unsafe { load_sym(handle, c"nvmlDeviceGetUtilizationRates") })?;
        let device_get_mem = (unsafe { load_sym(handle, c"nvmlDeviceGetMemoryInfo") })?;
        let device_get_temp = (unsafe { load_sym(handle, c"nvmlDeviceGetTemperature") })?;
        let device_get_power = (unsafe { load_sym(handle, c"nvmlDeviceGetPowerUsage") })?;

        Some(NvmlLib {
            device_get_count,
            device_get_handle,
            device_get_name,
            device_get_util,
            device_get_mem,
            device_get_temp,
            device_get_power,
        })
    })
    .as_ref()
}

fn query_nvml_gpus() -> Option<Vec<GpuInfo>> {
    let api = nvml()?;
    let mut count: c_uint = 0;
    if unsafe { (api.device_get_count)(&mut count) } != 0 || count == 0 {
        return None;
    }
    let limit = (count as usize).min(MAX_GPUS) as c_uint;
    let mut out = Vec::with_capacity(limit as usize);

    for idx in 0..limit {
        let mut dev: NvmlDevice = std::ptr::null_mut();
        if unsafe { (api.device_get_handle)(idx, &mut dev) } != 0 || dev.is_null() {
            continue;
        }
        let mut name_buf = [0 as c_char; 96];
        let name = if unsafe { (api.device_get_name)(dev, name_buf.as_mut_ptr(), 95) } == 0 {
            unsafe { CStr::from_ptr(name_buf.as_ptr()) }.to_string_lossy().trim().to_owned()
        } else {
            format!("NVIDIA GPU {idx}")
        };

        let mut util = NvmlUtilization { gpu: 0, _memory: 0 };
        let util_pct = if unsafe { (api.device_get_util)(dev, &mut util) } == 0 {
            f64::from(util.gpu).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let mut mem = NvmlMemory { total: 0, _free: 0, used: 0 };
        let (mem_used, mem_total) = if unsafe { (api.device_get_mem)(dev, &mut mem) } == 0 {
            (mem.used.min(mem.total), mem.total)
        } else {
            (0, 0)
        };

        // `NVML_TEMPERATURE_GPU == 0`.
        let mut temp_c: c_uint = 0;
        let temp = (unsafe { (api.device_get_temp)(dev, 0, &mut temp_c) } == 0
            && (1..=150).contains(&temp_c))
        .then(|| f64::from(temp_c));

        // `nvmlDeviceGetPowerUsage` returns milliwatts.
        let mut power_mw: c_uint = 0;
        let power_w = (unsafe { (api.device_get_power)(dev, &mut power_mw) } == 0 && power_mw > 0)
            .then(|| round2_f64(f64::from(power_mw) / 1000.0));

        out.push(GpuInfo {
            name,
            util: round2_f64(util_pct),
            mem_used,
            mem_total,
            temp,
            power_w,
        });
    }
    Some(out)
}

fn collect_nvidia_gpus() -> Vec<GpuInfo> {
    if !Path::new("/dev/nvidiactl").exists() && !Path::new("/proc/driver/nvidia/gpus").exists() {
        return Vec::new();
    }
    if let Some(gpus) = query_nvml_gpus().filter(|g| !g.is_empty()) {
        return gpus;
    }
    // Static musl fallback: query `nvidia-smi` CSV under a strict 1s timeout, else read `/proc/driver/nvidia`.
    if let Some(stdout) = run_cmd_bounded(
        "nvidia-smi",
        &[
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_millis(1000),
    ) {
        if let Ok(text) = std::str::from_utf8(&stdout) {
            let parsed = parse_nvidia_smi_csv(text);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    let mut fallback = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc/driver/nvidia/gpus") {
        for e in entries.flatten().take(MAX_GPUS) {
            if let Ok(info) = fs::read_to_string(e.path().join("information")) {
                if let Some(model) = parse_nvidia_proc_info(&info) {
                    fallback.push(GpuInfo {
                        name: model,
                        util: 0.0,
                        mem_used: 0,
                        mem_total: 0,
                        temp: None,
                        power_w: None,
                    });
                }
            }
        }
    }
    fallback
}

fn collect_linux_gpus() -> Vec<GpuInfo> {
    let mut gpus = collect_nvidia_gpus();
    if gpus.len() < MAX_GPUS {
        for drm_gpu in scan_drm_gpus_in(Path::new("/sys/class/drm")) {
            if gpus.len() >= MAX_GPUS {
                break;
            }
            gpus.push(drm_gpu);
        }
    }
    gpus
}

// ---- S.M.A.R.T. Disk Health Discovery (30-min TTL) ----

fn collect_linux_smart() -> Vec<SmartInfo> {
    let mut baseline = scan_nvme_sysfs_in(Path::new("/sys/class/nvme"));
    let Some(smartctl_bin) = find_smartctl() else {
        baseline.sort_by(|a, b| a.device.cmp(&b.device));
        baseline.truncate(MAX_SMART_DISKS);
        return baseline;
    };

    for dev in candidate_smart_block_devices() {
        if baseline.len() >= MAX_SMART_DISKS && !baseline.iter().any(|s| s.device == dev) {
            break;
        }
        let dev_path = format!("/dev/{dev}");
        let Some(out) = run_cmd_bounded(
            &smartctl_bin,
            &["-j", "-A", "-H", "-n", "standby", &dev_path],
            Duration::from_secs(2),
        ) else {
            continue;
        };
        let Some(parsed) = parse_smartctl_json(&dev, &out) else {
            continue;
        };
        if let Some(slot) = baseline.iter_mut().find(|s| s.device == dev) {
            slot.health = parsed.health;
            if parsed.temp.is_some() {
                slot.temp = parsed.temp;
            }
            slot.wear_pct = parsed.wear_pct;
            slot.power_hours = parsed.power_hours;
        } else {
            baseline.push(parsed);
        }
    }

    baseline.sort_by(|a, b| a.device.cmp(&b.device));
    baseline.truncate(MAX_SMART_DISKS);
    baseline
}

fn find_smartctl() -> Option<String> {
    for candidate in ["/usr/sbin/smartctl", "/sbin/smartctl", "/usr/local/sbin/smartctl"] {
        if Path::new(candidate).exists() {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn candidate_smart_block_devices() -> Vec<String> {
    let Ok(entries) = fs::read_dir("/sys/class/block") else {
        return Vec::new();
    };
    let mut devs = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let is_physical_cand = name.starts_with("nvme") || name.starts_with("sd");
        if !is_physical_cand {
            continue;
        }
        let p = entry.path();
        if p.join("partition").exists() || !p.join("device").exists() {
            continue;
        }
        // Skip USB/removable flash sticks where SMART ATA pass-through often stalls.
        if read_trim(p.join("removable")).as_deref() == Some("1") {
            continue;
        }
        devs.push(name);
    }
    devs.sort();
    devs.truncate(MAX_SMART_DISKS);
    devs
}

/// Spawns a read-only diagnostic tool (`smartctl` / `nvidia-smi`), drains stdout on a helper
/// thread to prevent OS pipe-buffer deadlocks, and kills the child if `deadline` elapses.
fn run_cmd_bounded(program: &str, args: &[&str], deadline: Duration) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut data = Vec::with_capacity(4096);
        let _ = (&mut stdout).take(128 * 1024).read_to_end(&mut data);
        data
    });

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok().filter(|b| !b.is_empty()),
            Ok(None) => {
                if started.elapsed() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
