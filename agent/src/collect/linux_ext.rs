//! Low-frequency cached Linux hardware & container telemetry (`#[cfg(target_os = "linux")]`):
//! - Docker / Podman containers via read-only Unix domain socket + cgroup CPU/mem (10s TTL)
//! - NVIDIA (NVML `dlopen` / `nvidia-smi` / `/proc/driver/nvidia`) + AMD/Intel DRM GPUs (5s TTL)
//! - NVMe sysfs + non-waking `smartctl -j -A -H -n standby` S.M.A.R.T. health (30min TTL)

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::native_gpu::{Nvml, SMI_FIELDS};
use super::hw_parsers::{
    decode_http_json_body, devices, parse_cgroup_cpu_usec, parse_cgroup_mem_stat, parse_containers_json,
    parse_nvidia_proc_info, parse_nvidia_smi_csv, parse_smartctl_json, scan_drm_gpus_in,
    scan_nvme_sysfs_in, MAX_GPUS, MAX_SMART_DISKS,
};
use super::linux::{read_into, read_small_str, read_trim};
use super::refresh::{run_cmd_bounded, Background, Refresh};
use super::{round2_f64, ContainerInfo, GpuInfo, SmartInfo};

const CONTAINER_TTL: Duration = Duration::from_secs(10);
const GPU_TTL: Duration = Duration::from_secs(5);
const SMART_TTL: Duration = Duration::from_secs(30 * 60);

const SOCKET_CANDIDATES: &[&str] = &[
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/run/podman/podman.sock",
];

#[derive(Default, Clone)]
pub(super) struct ExtSnapshot {
    pub containers_running: Option<u64>,
    pub containers_total: Option<u64>,
    pub containers: Vec<ContainerInfo>,
    pub gpus: Vec<GpuInfo>,
    pub smart: Vec<SmartInfo>,
}

pub(super) fn collect_in_background(host_cores: u32) -> Background<ExtSnapshot> {
    let mut sampler = LinuxExtSampler {
        max_cpu_pct: f64::from(host_cores.max(1)) * 100.0,
        buf: String::with_capacity(4096),
        ..Default::default()
    };
    Background::start("linux-hw", GPU_TTL, move |now| sampler.poll(now))
}

#[derive(Default)]
struct LinuxExtSampler {
    max_cpu_pct: f64,
    snapshot: ExtSnapshot,
    containers: Refresh,
    smart: Refresh,
    prev_cgroup_cpu: HashMap<String, (u64, Instant)>,
    cgroup_dir_cache: HashMap<String, PathBuf>,
    buf: String,
}

impl LinuxExtSampler {
    fn poll(&mut self, now: Instant) -> ExtSnapshot {
        if self.containers.due(now, CONTAINER_TTL) {
            self.refresh_containers(now);
        }
        self.snapshot.gpus = collect_linux_gpus();
        if self.smart.due(now, SMART_TTL) {
            self.snapshot.smart = collect_linux_smart();
        }
        self.snapshot.clone()
    }

    fn refresh_containers(&mut self, now: Instant) {
        let response = query_container_socket();
        if response.is_none() {
            self.prev_cgroup_cpu.clear();
        }
        let listing = response.as_deref()
            .and_then(decode_http_json_body)
            .as_deref()
            .and_then(parse_containers_json);
        let Some((running, total, raw_list)) = listing else {
            self.snapshot.containers_running = None;
            self.snapshot.containers_total = None;
            self.snapshot.containers.clear();
            return;
        };

        let mut active_ids = Vec::with_capacity(raw_list.len());
        let mut out = std::mem::take(&mut self.snapshot.containers);
        out.clear();
        out.reserve(raw_list.len());

        for raw in raw_list {
            let (cpu, mem) = if raw.state == "running" && !raw.id.is_empty() {
                let metrics = self.read_container_cgroup_metrics(&raw.id, now);
                active_ids.push(raw.id);
                metrics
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

        self.snapshot.containers_running = Some(running);
        self.snapshot.containers_total = Some(total);
        self.snapshot.containers = out;
    }

    fn read_container_cgroup_metrics(&mut self, id: &str, now: Instant) -> (f64, u64) {
        // Only cache positive lookups. Failed probes must retry next time.
        let cache = &mut self.cgroup_dir_cache;
        let dir = match cache.get(id).filter(|dir| dir.exists()) {
            Some(path) => path,
            None => {
                let Some(path) = find_container_cgroup_dir(id) else {
                    cache.remove(id);
                    return (0.0, 0);
                };
                cache.entry(id.to_owned()).insert_entry(path).into_mut()
            }
        };

        let mut small = [0u8; 64];
        // Memory: cgroup v2 `memory.current` minus reclaimable file cache, or v1 `memory.usage_in_bytes`.
        let mem = if let Some(cur_str) = read_small_str(dir.join("memory.current"), &mut small) {
            let cur = cur_str.trim().parse::<u64>().unwrap_or(0);
            let reclaim = read_into(dir.join("memory.stat"), &mut self.buf).map_or(0, parse_cgroup_mem_stat);
            cur.saturating_sub(reclaim)
        } else if let Some(v1_str) = read_small_str(dir.join("memory.usage_in_bytes"), &mut small) {
            v1_str.trim().parse::<u64>().unwrap_or(0)
        } else {
            0
        };

        // CPU%: delta `usage_usec` over wall-clock elapsed microseconds.
        let usec_now = read_into(dir.join("cpu.stat"), &mut self.buf)
            .or_else(|| read_small_str(dir.join("cpuacct.usage"), &mut small))
            .and_then(parse_cgroup_cpu_usec);

        let cpu = usec_now.and_then(|current| {
            let sample = (current, now);
            let Some(slot) = self.prev_cgroup_cpu.get_mut(id) else {
                self.prev_cgroup_cpu.insert(id.to_owned(), sample);
                return None;
            };
            let (before, at) = std::mem::replace(slot, sample);
            let wall = now.saturating_duration_since(at).as_micros();
            (wall != 0).then(|| {
                let percent = current.saturating_sub(before) as f64 / wall as f64 * 100.0;
                percent.min(self.max_cpu_pct)
            })
        }).unwrap_or_default();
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

fn collect_nvidia_gpus() -> Vec<GpuInfo> {
    if !Path::new("/dev/nvidiactl").exists() && !Path::new("/proc/driver/nvidia/gpus").exists() {
        return Vec::new();
    }
    static DRIVER: OnceLock<Option<Nvml>> = OnceLock::new();
    if let Some(driver) = DRIVER.get_or_init(Nvml::try_load) {
        let readings = driver.query_gpus();
        if !readings.is_empty() {
            return readings;
        }
    }
    // Static musl falls back to bounded CLI sampling, then procfs.
    if let Some(stdout) = run_cmd_bounded("nvidia-smi", &SMI_FIELDS, Duration::from_secs(1)) {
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
        let room = MAX_GPUS - gpus.len();
        gpus.extend(scan_drm_gpus_in(Path::new("/sys/class/drm")).into_iter().take(room));
    }
    gpus
}

// ---- S.M.A.R.T. Disk Health Discovery (30-min TTL) ----

fn collect_linux_smart() -> Vec<SmartInfo> {
    let mut baseline = scan_nvme_sysfs_in(Path::new("/sys/class/nvme"));
    if let Some(bin) = find_smartctl() {
        for dev in candidate_smart_block_devices() {
            let full = baseline.len() >= MAX_SMART_DISKS;
            let slot = baseline.iter_mut().find(|entry| entry.device == dev);
            if full && slot.is_none() {
                break;
            }
            let args = ["-j", "-A", "-H", "-n", "standby", &format!("/dev/{dev}")];
            let result = run_cmd_bounded(&bin, &args, Duration::from_secs(2))
                .and_then(|out| parse_smartctl_json(&dev, &out));
            match (slot, result) {
                (Some(row), Some(sample)) => {
                    row.health = sample.health;
                    row.temp = sample.temp.or(row.temp);
                    row.wear_pct = sample.wear_pct;
                    row.power_hours = sample.power_hours;
                }
                (None, Some(sample)) => baseline.push(sample),
                (_, None) => {}
            }
        }
    }
    baseline.sort_by(|a, b| a.device.cmp(&b.device));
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
    devices(
        Path::new("/sys/class/block"),
        |name| name.starts_with("nvme") || name.starts_with("sd"),
        MAX_SMART_DISKS,
        |name, path| {
            // Avoid SMART pass-through on partitions and removable media.
            (!path.join("partition").exists()
                && path.join("device").exists()
                && read_trim(path.join("removable")).as_deref() != Some("1"))
                .then_some(name)
        },
    )
}
