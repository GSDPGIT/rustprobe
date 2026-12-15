//! Low-frequency cached Linux hardware & container telemetry (`#[cfg(target_os = "linux")]`):
//! - Docker / Podman containers via read-only Unix domain socket + cgroup CPU/mem (10s TTL)
//! - NVIDIA (NVML `dlopen` / `nvidia-smi` / `/proc/driver/nvidia`) + AMD/Intel DRM GPUs (5s TTL)
//! - NVMe sysfs + non-waking `smartctl -j -A -H -n standby` S.M.A.R.T. health (30min TTL)

use std::{
    collections::HashMap, fs, io::{Read, Write}, os::unix::net::UnixStream,
    path::{Path, PathBuf}, sync::OnceLock, time::{Duration, Instant},
};

use super::native_gpu::{Nvml, SMI_FIELDS};
use super::hw_parsers::{
    children, decode_http_json_body, devices, gpu_sample, parse_cgroup_cpu_usec, parse_cgroup_mem_stat, parse_containers_json,
    parse_nvidia_proc_info, parse_nvidia_smi_csv, parse_smartctl_json, scan_drm_gpus_in,
    scan_nvme_sysfs_in, MAX_GPUS, MAX_SMART_DISKS,
};
use super::linux::{read_into, read_small_str, read_trim};
use super::refresh::{run_cmd_bounded, Background, Refresh};
use super::{round2_f64, shared, ContainerInfo, GpuInfo, Samples, SmartInfo};

const CONTAINER_TTL: Duration = Duration::from_secs(10);
const GPU_TTL: Duration = Duration::from_secs(5);
const SMART_TTL: Duration = Duration::from_secs(30 * 60);

const SOCKET_CANDIDATES: &[&str] = &[
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/run/podman/podman.sock",
];

// The count pair is present even for a successful empty inventory.
// A missed container response instead clears the entire observation.
#[derive(Clone, Default)]
pub(super) struct ExtSnapshot {
    containers: Option<ContainerSample>,
    gpus: Samples<GpuInfo>,
    smart: Samples<SmartInfo>,
}

#[derive(Clone)]
struct ContainerSample {
    counts: (u64, u64),
    rows: Samples<ContainerInfo>,
}

impl ExtSnapshot {
    pub(super) fn project(self, frame: &mut super::Metrics) {
        if let Some(sample) = self.containers {
            frame.containers_running = Some(sample.counts.0);
            frame.containers_total = Some(sample.counts.1);
            frame.containers = sample.rows;
        }
        frame.gpus = self.gpus;
        frame.smart = self.smart;
    }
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
    groups: HashMap<String, Cgroup>,
    buf: String,
}

struct Cgroup {
    dir: Option<PathBuf>,
    cpu: Option<(u64, Instant)>,
    seen: Instant,
}

impl LinuxExtSampler {
    fn poll(&mut self, now: Instant) -> ExtSnapshot {
        if self.containers.due(now, CONTAINER_TTL) {
            self.snapshot.containers = self.refresh_containers(now);
        }
        let gpus = shared(collect_linux_gpus());
        if self.smart.due(now, SMART_TTL) {
            self.snapshot.smart = shared(collect_linux_smart());
        }
        ExtSnapshot { gpus, ..self.snapshot.clone() }
    }

    fn refresh_containers(&mut self, now: Instant) -> Option<ContainerSample> {
        let response = query_container_socket();
        if response.is_none() {
            self.groups.clear();
        }
        let listing = response.and_then(|buf| parse_containers_json(&decode_http_json_body(&buf)?));
        let (running, total, raw_list) = listing?;
        let mut out = Vec::with_capacity(raw_list.len());
        for raw in raw_list {
            let (cpu, mem) = match raw.state.as_str() {
                "running" if !raw.id.is_empty() => self.read_container_cgroup_metrics(&raw.id, now),
                _ => (0.0, 0),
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

        // One entry per active ID, bounded by the parsed container limit.
        self.groups.retain(|_, group| group.seen == now);
        Some(ContainerSample { counts: (running, total), rows: shared(out) })
    }

    fn read_container_cgroup_metrics(&mut self, id: &str, now: Instant) -> (f64, u64) {
        let group = match self.groups.get_mut(id) {
            Some(group) => group,
            None => self.groups.entry(id.to_owned()).or_insert(Cgroup { dir: None, cpu: None, seen: now }),
        };
        group.seen = now;
        if group.dir.as_ref().is_none_or(|dir| !dir.exists()) {
            group.dir = find_container_cgroup_dir(id);
        }
        let Some(dir) = &group.dir else { return (0.0, 0) };

        let mut small = [0u8; 64];
        // Memory: cgroup v2 `memory.current` minus reclaimable file cache, or v1 `memory.usage_in_bytes`.
        let mut bytes = |key| read_small_str(dir.join(key), &mut small)
            .map(|text| text.trim().parse::<u64>().unwrap_or(0));
        let mem = match bytes("memory.current") {
            Some(cur) => {
                let reclaim = read_into(dir.join("memory.stat"), &mut self.buf).map_or(0, parse_cgroup_mem_stat);
                cur.saturating_sub(reclaim)
            }
            None => bytes("memory.usage_in_bytes").unwrap_or(0),
        };

        // CPU%: delta `usage_usec` over wall-clock elapsed microseconds.
        let usec_now = read_into(dir.join("cpu.stat"), &mut self.buf)
            .or_else(|| read_small_str(dir.join("cpuacct.usage"), &mut small))
            .and_then(parse_cgroup_cpu_usec);

        let cpu = usec_now.and_then(|current| {
            let (before, at) = group.cpu.replace((current, now))?;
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

    SOCKET_CANDIDATES.iter().find_map(|&sock| {
        fs::metadata(sock).ok()?;
        let mut stream = UnixStream::connect(sock).ok()?;
        let timeout = Some(Duration::from_millis(250));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        stream.write_all(REQ).ok()?;
        let mut resp = Vec::with_capacity(4096);
        stream.take(MAX_RESP_BYTES).read_to_end(&mut resp).ok()?;
        (!resp.is_empty()).then_some(resp)
    })
}

fn find_container_cgroup_dir(id: &str) -> Option<PathBuf> {
    (id.len() >= 12 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
    let cg_root = Path::new("/sys/fs/cgroup");
    // Most Docker hosts resolve the first candidate. Defer path construction
    // for the other layouts until the preceding lookup actually missed.
    let paths = [
        ("system.slice/docker-", ".scope"),
        ("docker/", ""),
        ("machine.slice/libpod-", ".scope"),
        ("libpod_parent/libpod-", ""),
        ("memory/docker/", ""),
    ];
    for (prefix, suffix) in paths {
        let path = cg_root.join(format!("{prefix}{id}{suffix}"));
        if path.exists() {
            return Some(path);
        }
    }

    // Rootless Podman / custom systemd slices place scopes under `user.slice/user-*.slice/...`.
    let targets = [format!("docker-{id}.scope"), format!("libpod-{id}.scope")];
    children(cg_root)
        .filter(|entry| entry.file_name().as_encoded_bytes().ends_with(b".slice"))
        .find_map(|entry| {
            let dir = entry.path();
            targets.iter().map(|target| dir.join(target)).find(|path| path.exists())
        })
}

// ---- NVIDIA Dynamic NVML (`dlopen`) + DRM GPU Discovery ----

fn collect_nvidia_gpus() -> Vec<GpuInfo> {
    if !Path::new("/dev/nvidiactl").exists() && !Path::new("/proc/driver/nvidia/gpus").exists() {
        return Vec::new();
    }
    static DRIVER: OnceLock<Option<Nvml>> = OnceLock::new();
    if let Some(list) = DRIVER.get_or_init(Nvml::try_load).as_ref().and_then(Nvml::query_gpus) {
        return list;
    }
    // Static musl falls back to bounded CLI sampling, then procfs.
    let output = run_cmd_bounded("nvidia-smi", &SMI_FIELDS, Duration::from_secs(1));
    let list = output.as_deref().and_then(|data| std::str::from_utf8(data).ok())
        .map(parse_nvidia_smi_csv).filter(|items| !items.is_empty());
    list.unwrap_or_else(|| {
        children(Path::new("/proc/driver/nvidia/gpus"))
            .take(MAX_GPUS)
            .filter_map(|device| {
                let info = fs::read_to_string(device.path().join("information")).ok()?;
                let name = parse_nvidia_proc_info(&info)?;
                Some(gpu_sample(name, 0.0, (0, 0), (None, None)))
            })
            .collect()
    })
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
            let result = run_cmd_bounded(bin, &args, Duration::from_secs(2))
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

fn find_smartctl() -> Option<&'static str> {
    ["/usr/sbin/smartctl", "/sbin/smartctl", "/usr/local/sbin/smartctl"]
        .into_iter().find(|path| Path::new(path).exists())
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
