//! Pure parsers and sysfs scanners for container, GPU, and S.M.A.R.T.
//! telemetry. Compiled across Linux, macOS, Windows, and unit tests.
#![cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]

use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::{round2_f64, GpuInfo, SmartInfo};

pub(super) const MAX_CONTAINERS: usize = 32;
pub(super) const MAX_GPUS: usize = 8;
pub(super) const MAX_SMART_DISKS: usize = 16;

/// Reclaimable page-cache + slab bytes from cgroup v2 `memory.stat`.
pub(super) fn parse_cgroup_mem_stat(text: &str) -> u64 {
    let mut file = None;
    let mut inactive_file = 0u64;
    let mut active_file = 0u64;
    let mut slab_reclaimable = 0u64;
    let mut shmem = 0u64;

    for line in text.lines() {
        let mut it = line.split_ascii_whitespace();
        let Some(key) = it.next() else { continue };
        let counter = match key {
            "file" => {
                file = it.next().and_then(|v| v.parse::<u64>().ok());
                continue;
            }
            "inactive_file" => &mut inactive_file,
            "active_file" => &mut active_file,
            "slab_reclaimable" => &mut slab_reclaimable,
            "shmem" => &mut shmem,
            _ => continue,
        };
        if let Some(value) = it.next().and_then(|v| v.parse().ok()) {
            *counter = value;
        }
    }
    let file_bytes = file.unwrap_or_else(|| inactive_file.saturating_add(active_file));
    file_bytes.saturating_add(slab_reclaimable).saturating_sub(shmem)
}

/// Parses cumulative CPU usage in microseconds from cgroup v2 `cpu.stat`
/// (`usage_usec <N>`) or cgroup v1 `cpuacct.usage` (bare nanoseconds integer).
pub(super) fn parse_cgroup_cpu_usec(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ns) = trimmed.parse::<u64>() {
        return Some(ns / 1000);
    }
    for line in trimmed.lines() {
        let mut it = line.split_ascii_whitespace();
        if matches!(it.next(), Some("usage_usec" | "usage")) {
            if let Some(v) = it.next().and_then(|s| s.parse::<u64>().ok()) {
                return Some(v);
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawContainer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) image: String,
    pub(super) state: String,
    pub(super) status: String,
}

#[derive(Deserialize)]
struct DockerContainerRow {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "Image", default)]
    image: String,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
}

/// Extracts and decodes an HTTP/1.1 `200` JSON body (handling both `Content-Length`
/// and `Transfer-Encoding: chunked` responses emitted by Docker/Podman sockets).
pub(super) fn decode_http_json_body(resp: &[u8]) -> Option<Vec<u8>> {
    let (hdr_end, sep_len) = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4usize))
        .or_else(|| resp.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2usize)))?;

    let header = std::str::from_utf8(resp.get(..hdr_end)?).ok()?;
    let status_line = header.lines().next()?;
    let code = status_line.split_ascii_whitespace().nth(1)?.parse::<u16>().ok()?;
    if code != 200 {
        return None;
    }
    let body = resp.get(hdr_end + sep_len..)?;
    let chunked = header.lines().skip(1).any(|line| {
        let Some((k, v)) = line.split_once(':') else { return false };
        k.trim().eq_ignore_ascii_case("transfer-encoding")
            && v.split(',').any(|t| t.trim().eq_ignore_ascii_case("chunked"))
    });
    if chunked {
        Some(decode_chunked(body))
    } else {
        Some(body.to_vec())
    }
}

fn decode_chunked(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    while !input.is_empty() {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else { break };
        let hdr = std::str::from_utf8(&input[..crlf]).unwrap_or("");
        let hex_len = hdr.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex_len, 16) else { break };
        if len == 0 {
            break;
        }
        let start = crlf + 2;
        let avail = input.len().saturating_sub(start);
        let take = len.min(avail);
        if let Some(slice) = input.get(start..start + take) {
            out.extend_from_slice(slice);
        }
        if avail < len + 2 {
            break;
        }
        input = &input[start + len + 2..];
    }
    out
}

/// Parses `/containers/json?all=1` into `(running_count, total_count, sorted_top_32)`.
pub(super) fn parse_containers_json(json_bytes: &[u8]) -> Option<(u64, u64, Vec<RawContainer>)> {
    let rows: Vec<DockerContainerRow> = serde_json::from_slice(json_bytes).ok()?;
    let total = rows.len() as u64;
    let mut running = 0u64;
    let mut parsed = Vec::with_capacity(rows.len());

    for row in rows {
        let state = row.state.trim().to_ascii_lowercase();
        if state == "running" {
            running = running.saturating_add(1);
        }
        let name = row
            .names
            .iter()
            .find_map(|n| {
                let stripped = n.trim().trim_start_matches('/');
                (!stripped.is_empty()).then(|| stripped.to_owned())
            })
            .unwrap_or_else(|| row.id.chars().take(12).collect());
        if name.is_empty() {
            continue;
        }
        parsed.push(RawContainer {
            id: row.id,
            name,
            image: row.image,
            state: if state.is_empty() { "unknown".into() } else { state },
            status: row.status,
        });
    }

    parsed.sort_by(|a, b| a.name.cmp(&b.name));
    parsed.truncate(MAX_CONTAINERS);
    Some((running, total, parsed))
}

/// Scans AMD (`0x1002`) and Intel (`0x8086`) DRM cards under `sys_drm` (`/sys/class/drm`).
/// Skips connector directories (`card0-DP-1`), NVIDIA cards (`0x10de`, handled via NVML),
/// and virtual/headless framebuffers (`virtio_gpu`, `simpledrm`, `ast`, `bochs`) that
/// expose neither busy-percent nor VRAM telemetry.
pub(super) fn scan_drm_gpus_in(sys_drm: &Path) -> Vec<GpuInfo> {
    let Ok(entries) = fs::read_dir(sys_drm) else {
        return Vec::new();
    };
    let mut cards: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let fname = e.file_name().into_string().ok()?;
            let suffix = fname.strip_prefix("card")?;
            (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
                .then(|| (fname, e.path().join("device")))
        })
        .collect();
    cards.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    for (card_name, dev_dir) in cards {
        if out.len() >= MAX_GPUS {
            break;
        }
        let vendor = read_trimmed(&dev_dir.join("vendor")).unwrap_or_default().to_ascii_lowercase();
        let vendor_label = match vendor.as_str() {
            "0x1002" => "AMD GPU",
            "0x8086" => "Intel GPU",
            _ => continue,
        };

        let busy = read_u64(&dev_dir.join("gpu_busy_percent"))
            .or_else(|| read_u64(&dev_dir.join("gt/gt0/rps_act_freq_mhz")).and_then(|act| {
                let max = read_u64(&dev_dir.join("gt/gt0/rps_max_freq_mhz")).filter(|&m| m > 0)?;
                Some((act.saturating_mul(100) / max).min(100))
            }));
        let vram_used = read_u64(&dev_dir.join("mem_info_vram_used")).unwrap_or(0);
        let vram_total = read_u64(&dev_dir.join("mem_info_vram_total")).unwrap_or(0);

        if busy.is_none() && vram_total == 0 {
            continue;
        }

        let name = read_trimmed(&dev_dir.join("product_name"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{vendor_label} ({card_name})"));
        let (temp, power_w) = scan_hwmon_temp_and_power(&dev_dir.join("hwmon"));

        out.push(GpuInfo {
            name,
            util: round2_f64((busy.unwrap_or(0) as f64).clamp(0.0, 100.0)),
            mem_used: vram_used.min(vram_total),
            mem_total: vram_total,
            temp,
            power_w,
        });
    }
    out
}

fn scan_hwmon_temp_and_power(hwmon_root: &Path) -> (Option<f64>, Option<f64>) {
    let Ok(entries) = fs::read_dir(hwmon_root) else {
        return (None, None);
    };
    let mut temp = None;
    let mut power_w = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if temp.is_none() {
            if let Some(milli) = read_i64(&dir.join("temp1_input")) {
                let c = milli as f64 / 1000.0;
                if (1.0..=150.0).contains(&c) {
                    temp = Some(round2_f64(c));
                }
            }
        }
        if power_w.is_none() {
            let micro_w = read_u64(&dir.join("power1_average"))
                .or_else(|| read_u64(&dir.join("power1_input")));
            if let Some(uw) = micro_w.filter(|&v| v > 0) {
                let w = uw as f64 / 1_000_000.0;
                if (0.1..=2000.0).contains(&w) {
                    power_w = Some(round2_f64(w));
                }
            }
        }
    }
    (temp, power_w)
}

/// Parses `Model:` line from `/proc/driver/nvidia/gpus/*/information`.
pub(super) fn parse_nvidia_proc_info(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Model:") {
            let model = rest.trim();
            if !model.is_empty() {
                return Some(model.to_owned());
            }
        }
    }
    None
}

/// Parses `nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits`.
pub(super) fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        if out.len() >= MAX_GPUS {
            break;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 4 || cols[0].is_empty() {
            continue;
        }
        let util = cols[1].parse::<f64>().unwrap_or(0.0).clamp(0.0, 100.0);
        // `nvidia-smi` reports MiB when `nounits` is specified.
        let mem_used = cols[2].parse::<u64>().unwrap_or(0).saturating_mul(1024 * 1024);
        let mem_total = cols[3].parse::<u64>().unwrap_or(0).saturating_mul(1024 * 1024);
        let temp = cols
            .get(4)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|&c| (1.0..=150.0).contains(&c))
            .map(round2_f64);
        let power_w = cols
            .get(5)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|&w| (0.1..=2000.0).contains(&w))
            .map(round2_f64);

        out.push(GpuInfo {
            name: cols[0].to_owned(),
            util: round2_f64(util),
            mem_used: mem_used.min(mem_total),
            mem_total,
            temp,
            power_w,
        });
    }
    out
}

/// Non-blocking unprivileged NVMe health/model/temp scan via `/sys/class/nvme`.
pub(super) fn scan_nvme_sysfs_in(sys_nvme: &Path) -> Vec<SmartInfo> {
    let Ok(entries) = fs::read_dir(sys_nvme) else {
        return Vec::new();
    };
    let mut ctrls: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with("nvme").then_some((name, e.path()))
        })
        .collect();
    ctrls.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    for (ctrl_name, ctrl_dir) in ctrls {
        if out.len() >= MAX_SMART_DISKS {
            break;
        }
        let Some(model) = read_trimmed(&ctrl_dir.join("model")).filter(|m| !m.is_empty()) else {
            continue;
        };
        let state = read_trimmed(&ctrl_dir.join("state")).unwrap_or_else(|| "live".into());
        let health = match state.as_str() {
            "live" => "ok",
            "dead" | "deleting" => "crit",
            _ => "warn",
        };
        let device = find_nvme_namespace(&ctrl_dir, &ctrl_name).unwrap_or(ctrl_name);
        let temp = find_nvme_temp(&ctrl_dir);

        out.push(SmartInfo {
            device,
            model,
            health: health.into(),
            temp,
            wear_pct: None,
            power_hours: None,
        });
    }
    out
}

fn find_nvme_namespace(ctrl_dir: &Path, ctrl_name: &str) -> Option<String> {
    let prefix = format!("{ctrl_name}n");
    let entries = fs::read_dir(ctrl_dir).ok()?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            let rest = n.strip_prefix(&prefix)?;
            (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())).then_some(n)
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

fn find_nvme_temp(ctrl_dir: &Path) -> Option<f64> {
    // Depending on kernel version, hwmon lives either at `nvme0/hwmon/hwmonX` or `nvme0/hwmonX`.
    if let (Some(t), _) = scan_hwmon_temp_and_power(&ctrl_dir.join("hwmon")) {
        return Some(t);
    }
    let entries = fs::read_dir(ctrl_dir).ok()?;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        if fname.as_encoded_bytes().starts_with(b"hwmon") {
            if let Some(milli) = read_i64(&entry.path().join("temp1_input")) {
                let c = milli as f64 / 1000.0;
                if (1.0..=150.0).contains(&c) {
                    return Some(round2_f64(c));
                }
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct SmartctlDoc {
    model_name: Option<String>,
    scsi_model_name: Option<String>,
    smart_status: Option<SmartStatusNode>,
    temperature: Option<SmartTempNode>,
    power_on_time: Option<SmartPowerTimeNode>,
    nvme_smart_health_information_log: Option<NvmeHealthLog>,
    ata_smart_attributes: Option<AtaAttributes>,
}

#[derive(Deserialize)]
struct SmartStatusNode {
    passed: Option<bool>,
}

#[derive(Deserialize)]
struct SmartTempNode {
    current: Option<f64>,
}

#[derive(Deserialize)]
struct SmartPowerTimeNode {
    hours: Option<u64>,
}

#[derive(Deserialize)]
struct NvmeHealthLog {
    critical_warning: Option<u64>,
    temperature: Option<f64>,
    percentage_used: Option<u64>,
    power_on_hours: Option<u64>,
}

#[derive(Deserialize)]
struct AtaAttributes {
    #[serde(default)]
    table: Vec<AtaAttrRow>,
}

#[derive(Deserialize)]
struct AtaAttrRow {
    id: u32,
    value: Option<u64>,
    raw: Option<AtaRawVal>,
}

#[derive(Deserialize)]
struct AtaRawVal {
    value: Option<u64>,
}

/// Parses `smartctl -j -A -H -n standby /dev/<device>` JSON into `SmartInfo`.
pub(super) fn parse_smartctl_json(device: &str, json_bytes: &[u8]) -> Option<SmartInfo> {
    let doc: SmartctlDoc = serde_json::from_slice(json_bytes).ok()?;
    let model = doc
        .model_name
        .or(doc.scsi_model_name)
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())?;

    let smart_passed = doc.smart_status.as_ref().and_then(|s| s.passed);
    let mut is_crit = smart_passed == Some(false);
    let mut is_warn = false;
    let mut temp = doc
        .temperature
        .as_ref()
        .and_then(|t| t.current)
        .filter(|&c| (1.0..=120.0).contains(&c));
    let mut wear_pct: Option<u8> = None;
    let mut power_hours = doc.power_on_time.as_ref().and_then(|p| p.hours);

    if let Some(nvme) = doc.nvme_smart_health_information_log {
        if nvme.critical_warning.unwrap_or(0) != 0 {
            is_crit = true;
        }
        if temp.is_none() {
            temp = nvme.temperature.filter(|&c| (1.0..=120.0).contains(&c));
        }
        if power_hours.is_none() {
            power_hours = nvme.power_on_hours;
        }
        if let Some(pct_used) = nvme.percentage_used {
            if pct_used >= 100 {
                is_crit = true;
            } else if pct_used >= 90 {
                is_warn = true;
            }
            wear_pct = Some(pct_used.min(100) as u8);
        }
    }

    if let Some(ata) = doc.ata_smart_attributes {
        for attr in ata.table {
            let raw_val = attr.raw.as_ref().and_then(|r| r.value);
            match attr.id {
                // Reallocated / Pending / Uncorrectable sectors indicate degrading media.
                5 | 197 | 198 if raw_val.unwrap_or(0) > 0 => {
                    is_warn = true;
                }
                9 if power_hours.is_none() => {
                    power_hours = raw_val;
                }
                190 | 194 if temp.is_none() => {
                    if let Some(v) = raw_val.map(|r| (r & 0xff) as f64).filter(|&c| (1.0..=120.0).contains(&c)) {
                        temp = Some(v);
                    }
                }
                // Normalized SSD remaining-life attributes (100 = brand new, 0 = worn out).
                177 | 202 | 231 | 233 if wear_pct.is_none() => {
                    if let Some(rem) = attr.value.filter(|&v| v <= 100) {
                        let used = (100 - rem) as u8;
                        if used >= 100 {
                            is_crit = true;
                        } else if used >= 90 {
                            is_warn = true;
                        }
                        wear_pct = Some(used);
                    }
                }
                _ => {}
            }
        }
    }

    let health = if is_crit {
        "crit"
    } else if is_warn {
        "warn"
    } else if smart_passed == Some(true) {
        "ok"
    } else {
        "unknown"
    };

    Some(SmartInfo {
        device: device.to_owned(),
        model,
        health: health.into(),
        temp: temp.map(round2_f64),
        wear_pct,
        power_hours,
    })
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

fn read_i64(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct ScopedTempDir(std::path::PathBuf);

    impl ScopedTempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("rustprobe-agent-v3-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for ScopedTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn docker_http_chunked_and_containers_json_parse_sort_and_count() {
        let json = br#"[
            {"Id":"aaa111222333444","Names":["/redis-cache"],"Image":"redis:7","State":"running","Status":"Up 3 days"},
            {"Id":"bbb111222333444","Names":["/alpine-job"],"Image":"alpine:3","State":"exited","Status":"Exited (0) 1 hour ago"},
            {"Id":"ccc111222333444","Names":["/nginx-proxy"],"Image":"nginx:alpine","State":"running","Status":"Up 12 days"}
        ]"#;
        // Wrap in HTTP/1.1 chunked framing to verify socket HTTP decoder too.
        let half = json.len() / 2;
        let part1 = &json[..half];
        let part2 = &json[half..];
        let mut raw_http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            part1.len()
        )
        .into_bytes();
        raw_http.extend_from_slice(part1);
        raw_http.extend_from_slice(format!("\r\n{:x}\r\n", part2.len()).as_bytes());
        raw_http.extend_from_slice(part2);
        raw_http.extend_from_slice(b"\r\n0\r\n\r\n");

        let body = decode_http_json_body(&raw_http).unwrap();
        let (running, total, list) = parse_containers_json(&body).unwrap();
        assert_eq!(running, 2);
        assert_eq!(total, 3);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].name, "alpine-job");
        assert_eq!(list[0].state, "exited");
        assert_eq!(list[1].name, "nginx-proxy");
        assert_eq!(list[1].image, "nginx:alpine");
        assert_eq!(list[2].name, "redis-cache");
        assert_eq!(list[2].id, "aaa111222333444");

        // Non-200 HTTP responses return None cleanly.
        assert!(decode_http_json_body(b"HTTP/1.1 403 Forbidden\r\n\r\ndenied").is_none());

        // Cgroup v2 and v1 CPU/mem parsers.
        assert_eq!(parse_cgroup_cpu_usec("usage_usec 482500\nuser_usec 300000\n"), Some(482_500));
        assert_eq!(parse_cgroup_cpu_usec("9500000\n"), Some(9_500));
        assert_eq!(parse_cgroup_mem_stat("file 4096\nslab_reclaimable 2048\nshmem 1024\n"), 5120);
        assert_eq!(parse_cgroup_mem_stat("file 10\nfile bad\nactive_file 3\ninactive_file 4"), 7);
        assert_eq!(parse_cgroup_mem_stat("active_file 2\nactive_file -1\nshmem 5"), 0);
        assert_eq!(parse_cgroup_mem_stat("file 18446744073709551615\nslab_reclaimable 1"), u64::MAX);
    }

    #[test]
    fn drm_sysfs_and_nvidia_parsers_extract_gpu_utilization_vram_temp_and_power() {
        let tmp = ScopedTempDir::new("drm");
        // Valid AMD card0 with VRAM + hwmon temp & power.
        let c0 = tmp.0.join("card0").join("device");
        let h0 = c0.join("hwmon").join("hwmon2");
        fs::create_dir_all(&h0).unwrap();
        fs::write(c0.join("vendor"), "0x1002\n").unwrap();
        fs::write(c0.join("product_name"), "AMD Radeon PRO W7900\n").unwrap();
        fs::write(c0.join("gpu_busy_percent"), "67\n").unwrap();
        fs::write(c0.join("mem_info_vram_used"), "8589934592\n").unwrap();
        fs::write(c0.join("mem_info_vram_total"), "48318382080\n").unwrap();
        fs::write(h0.join("temp1_input"), "58500\n").unwrap();
        fs::write(h0.join("power1_average"), "215400000\n").unwrap();

        // Connector dir `card0-DP-1` and headless `card1` (`virtio_gpu` vendor `0x1af4`) must be ignored.
        fs::create_dir_all(tmp.0.join("card0-DP-1")).unwrap();
        let c1 = tmp.0.join("card1").join("device");
        fs::create_dir_all(&c1).unwrap();
        fs::write(c1.join("vendor"), "0x1af4\n").unwrap();

        let drm_gpus = scan_drm_gpus_in(&tmp.0);
        assert_eq!(drm_gpus.len(), 1);
        assert_eq!(drm_gpus[0].name, "AMD Radeon PRO W7900");
        assert_eq!(drm_gpus[0].util, 67.0);
        assert_eq!(drm_gpus[0].mem_used, 8_589_934_592);
        assert_eq!(drm_gpus[0].mem_total, 48_318_382_080);
        assert_eq!(drm_gpus[0].temp, Some(58.5));
        assert_eq!(drm_gpus[0].power_w, Some(215.4));

        // NVIDIA procfs & nvidia-smi CSV fallback parsers.
        let proc_info = "Model: \t\t NVIDIA RTX 4090\nIRQ:   \t\t 142\n";
        assert_eq!(parse_nvidia_proc_info(proc_info).as_deref(), Some("NVIDIA RTX 4090"));

        let csv = "NVIDIA RTX 4090, 78.5, 16384, 24576, 64, 315.25\n";
        let smi_gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(smi_gpus.len(), 1);
        assert_eq!(smi_gpus[0].name, "NVIDIA RTX 4090");
        assert_eq!(smi_gpus[0].util, 78.5);
        assert_eq!(smi_gpus[0].mem_used, 16384 * 1024 * 1024);
        assert_eq!(smi_gpus[0].mem_total, 24576 * 1024 * 1024);
        assert_eq!(smi_gpus[0].temp, Some(64.0));
        assert_eq!(smi_gpus[0].power_w, Some(315.25));
    }

    #[test]
    fn nvme_sysfs_and_smartctl_json_parsers_evaluate_health_wear_and_hours() {
        let tmp = ScopedTempDir::new("nvme");
        let nv0 = tmp.0.join("nvme0");
        fs::create_dir_all(nv0.join("nvme0n1")).unwrap();
        fs::create_dir_all(nv0.join("hwmon1")).unwrap();
        fs::write(nv0.join("model"), "Samsung SSD 990 PRO 2TB                 \n").unwrap();
        fs::write(nv0.join("state"), "live\n").unwrap();
        fs::write(nv0.join("hwmon1").join("temp1_input"), "41000\n").unwrap();

        let sysfs_list = scan_nvme_sysfs_in(&tmp.0);
        assert_eq!(sysfs_list.len(), 1);
        assert_eq!(sysfs_list[0].device, "nvme0n1");
        assert_eq!(sysfs_list[0].model, "Samsung SSD 990 PRO 2TB");
        assert_eq!(sysfs_list[0].health, "ok");
        assert_eq!(sysfs_list[0].temp, Some(41.0));

        // 1. Healthy NVMe smartctl JSON.
        let nvme_json = br#"{
            "model_name": "Samsung SSD 990 PRO 2TB",
            "smart_status": { "passed": true },
            "nvme_smart_health_information_log": {
                "critical_warning": 0,
                "temperature": 42,
                "percentage_used": 3,
                "power_on_hours": 4280
            }
        }"#;
        let s1 = parse_smartctl_json("nvme0n1", nvme_json).unwrap();
        assert_eq!(s1.health, "ok");
        assert_eq!(s1.temp, Some(42.0));
        assert_eq!(s1.wear_pct, Some(3));
        assert_eq!(s1.power_hours, Some(4280));

        // 2. SATA SSD with reallocated sectors + 92% wear -> "warn".
        let sata_warn = br#"{
            "model_name": "Crucial MX500",
            "smart_status": { "passed": true },
            "ata_smart_attributes": {
                "table": [
                    { "id": 5, "value": 99, "raw": { "value": 4 } },
                    { "id": 9, "value": 95, "raw": { "value": 18500 } },
                    { "id": 194, "value": 64, "raw": { "value": 36 } },
                    { "id": 231, "value": 8, "raw": { "value": 0 } }
                ]
            }
        }"#;
        let s2 = parse_smartctl_json("sda", sata_warn).unwrap();
        assert_eq!(s2.health, "warn");
        assert_eq!(s2.wear_pct, Some(92));
        assert_eq!(s2.power_hours, Some(18500));
        assert_eq!(s2.temp, Some(36.0));

        // 3. Failing SMART status -> "crit".
        let crit_json = br#"{
            "model_name": "WDC WD40EFRX",
            "smart_status": { "passed": false }
        }"#;
        assert_eq!(parse_smartctl_json("sdb", crit_json).unwrap().health, "crit");
        const { assert!(MAX_CONTAINERS == 32 && MAX_GPUS == 8 && MAX_SMART_DISKS == 16) };
    }
}
