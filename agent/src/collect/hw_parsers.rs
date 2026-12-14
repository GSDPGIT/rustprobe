//! Pure parsers and sysfs scanners for container, GPU, and S.M.A.R.T.
//! telemetry. Compiled across Linux, macOS, Windows, and unit tests.
#![cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{round2_f64, GpuInfo, SmartInfo};

pub(super) const MAX_CONTAINERS: usize = 32;
pub(super) const MAX_GPUS: usize = 8;
pub(super) const MAX_SMART_DISKS: usize = 16;

// Keep the value optional: a malformed "file" resets the cgroup fallback,
// whereas other counters retain the most recent valid value.
fn stat_fields(text: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    text.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        Some((fields.next()?, fields.next()))
    })
}

pub(super) fn parse_cgroup_mem_stat(text: &str) -> u64 {
    let mut file = None;
    let (mut inactive, mut active, mut slab, mut shared) = (0u64, 0u64, 0u64, 0u64);
    for (name, raw) in stat_fields(text) {
        let value = || raw.and_then(|s| s.parse().ok());
        match name {
            "file" => file = value(),
            "inactive_file" => inactive = value().unwrap_or(inactive),
            "active_file" => active = value().unwrap_or(active),
            "slab_reclaimable" => slab = value().unwrap_or(slab),
            "shmem" => shared = value().unwrap_or(shared),
            _ => {}
        }
    }
    let pages = file.unwrap_or_else(|| inactive.saturating_add(active));
    pages.saturating_add(slab).saturating_sub(shared)
}

pub(super) fn parse_cgroup_cpu_usec(text: &str) -> Option<u64> {
    let raw = text.trim();
    if let Ok(nanoseconds) = raw.parse::<u64>() {
        return Some(nanoseconds / 1000);
    }
    stat_fields(raw).find_map(|(name, value)| match name {
        "usage_usec" | "usage" => value?.parse().ok(),
        _ => None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawContainer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) image: String,
    pub(super) state: String,
    pub(super) status: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct DockerContainerRow {
    id: String,
    names: Vec<String>,
    image: String,
    state: String,
    status: String,
}

/// Extracts and decodes an HTTP/1.1 `200` JSON body (handling both `Content-Length`
/// and `Transfer-Encoding: chunked` responses emitted by Docker/Podman sockets).
pub(super) fn decode_http_json_body(resp: &[u8]) -> Option<Cow<'_, [u8]>> {
    let (head, payload) = [b"\r\n\r\n".as_slice(), b"\n\n"].into_iter().find_map(|sep| {
        let pos = resp.windows(sep.len()).position(|part| part == sep)?;
        Some((&resp[..pos], &resp[pos + sep.len()..]))
    })?;
    let mut lines = std::str::from_utf8(head).ok()?.lines();
    let status = lines
        .next()?
        .split_ascii_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    (status == 200).then_some(())?;
    let encoded = lines
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case("transfer-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"));
    Some(match encoded {
        false => Cow::Borrowed(payload),
        true => Cow::Owned(decode_chunked(payload)),
    })
}

fn decode_chunked(mut rest: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(rest.len());
    // Keep partial data when the bounded socket read ends inside a chunk.
    while let Some(end) = rest.windows(2).position(|pair| pair == b"\r\n") {
        let size = std::str::from_utf8(&rest[..end])
            .ok()
            .and_then(|line| line.split(';').next())
            .and_then(|hex| usize::from_str_radix(hex.trim(), 16).ok());
        let Some(n) = size.filter(|&n| n > 0) else { break };
        let body = &rest[end + 2..];
        let (chunk, tail) = body.split_at(n.min(body.len()));
        data.extend_from_slice(chunk);
        rest = tail.get(2..).unwrap_or_default();
    }
    data
}

/// Parses `/containers/json?all=1` into `(running_count, total_count, sorted_top_32)`.
pub(super) fn parse_containers_json(json_bytes: &[u8]) -> Option<(u64, u64, Vec<RawContainer>)> {
    let rows: Vec<DockerContainerRow> = serde_json::from_slice(json_bytes).ok()?;
    let total = rows.len() as u64;
    let mut running = 0u64;
    let mut parsed: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let state = row.state.trim().to_ascii_lowercase();
            running += u64::from(state == "running");
            let name = row
                .names
                .iter()
                .map(|name| name.trim().trim_start_matches('/'))
                .find(|name| !name.is_empty())
                .map_or_else(|| row.id.chars().take(12).collect(), str::to_owned);
            (!name.is_empty()).then(|| RawContainer {
                id: row.id,
                name,
                image: row.image,
                state: if state.is_empty() { "unknown".into() } else { state },
                status: row.status,
            })
        })
        .collect();

    parsed.sort_by(|a, b| a.name.cmp(&b.name));
    parsed.truncate(MAX_CONTAINERS);
    Some((running, total, parsed))
}

pub(super) fn children(root: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(root).into_iter().flatten().filter_map(Result::ok)
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

// Sort names before reading attributes; only successful readings count towards the cap.
pub(super) fn devices<T>(
    root: &Path,
    accept: impl Fn(&str) -> bool,
    limit: usize,
    mut read: impl FnMut(String, PathBuf) -> Option<T>,
) -> Vec<T> {
    let mut names: Vec<_> = children(root)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| accept(name))
        .collect();
    names.sort_unstable();
    names
        .into_iter()
        .filter_map(|name| {
            let path = root.join(&name);
            read(name, path)
        })
        .take(limit)
        .collect()
}

// Connectors, NVML devices, and headless cards without metrics are not DRM samples.
pub(super) fn scan_drm_gpus_in(sys_drm: &Path) -> Vec<GpuInfo> {
    devices(
        sys_drm,
        |s| numbered(s, "card"),
        MAX_GPUS,
        |card, path| {
            let dev = path.join("device");
            let label = match read_trimmed(dev.join("vendor"))?.to_ascii_lowercase().as_str() {
                "0x1002" => "AMD GPU",
                "0x8086" => "Intel GPU",
                _ => return None,
            };
            let counter = |key: &str| read_u64(&dev.join(key));
            let busy = counter("gpu_busy_percent").or_else(|| {
                let act = counter("gt/gt0/rps_act_freq_mhz")?;
                let max = counter("gt/gt0/rps_max_freq_mhz")?;
                act.saturating_mul(100).checked_div(max)
            });
            let total = counter("mem_info_vram_total").unwrap_or_default();
            (busy.is_some() || total > 0).then_some(())?;
            let name = read_trimmed(dev.join("product_name"))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| format!("{label} ({card})"));
            let sensors = scan_hwmon_temp_and_power(&dev.join("hwmon"));
            Some(gpu_sample(
                name,
                busy.unwrap_or_default() as f64,
                counter("mem_info_vram_used").unwrap_or_default(),
                total,
                sensors,
            ))
        },
    )
}

fn gpu_sample(
    name: String,
    usage: f64,
    used: u64,
    total: u64,
    (temp, power_w): (Option<f64>, Option<f64>),
) -> GpuInfo {
    GpuInfo {
        name,
        util: round2_f64(usage.clamp(0.0, 100.0)),
        mem_used: used.min(total),
        mem_total: total,
        temp,
        power_w,
    }
}

fn celsius(c: f64) -> Option<f64> {
    (1.0..=150.0).contains(&c).then(|| round2_f64(c))
}

fn watts(w: f64) -> Option<f64> {
    (0.1..=2000.0).contains(&w).then(|| round2_f64(w))
}

fn temperature(dir: &Path) -> Option<f64> {
    celsius(read_i64(&dir.join("temp1_input"))? as f64 / 1000.0)
}

fn scan_hwmon_temp_and_power(root: &Path) -> (Option<f64>, Option<f64>) {
    let mut temp = None;
    let mut power = None;
    for dir in children(root).map(|sensor| sensor.path()) {
        temp = temp.or_else(|| temperature(&dir));
        power = power.or_else(|| {
            let raw =
                read_u64(&dir.join("power1_average")).or_else(|| read_u64(&dir.join("power1_input")))?;
            watts(raw as f64 / 1_000_000.0)
        });
        if temp.is_some() && power.is_some() {
            break;
        }
    }
    (temp, power)
}

/// Parses `Model:` line from `/proc/driver/nvidia/gpus/*/information`.
pub(super) fn parse_nvidia_proc_info(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|row| row.strip_prefix("Model:"))
        .map(str::trim)
        .find(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Parses `nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits`.
pub(super) fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuInfo> {
    let mib = |field: &str| {
        field
            .parse::<u64>()
            .unwrap_or_default()
            .saturating_mul(1024 * 1024)
    };
    text.lines()
        .filter_map(|row| {
            let mut fields = row.split(',').map(str::trim);
            let name = fields.next().filter(|name| !name.is_empty())?;
            let usage = fields.next()?.parse().unwrap_or_default();
            let used = mib(fields.next()?);
            let total = mib(fields.next()?);
            let mut reading = || fields.next()?.parse::<f64>().ok();
            let sensors = (reading().and_then(celsius), reading().and_then(watts));
            Some(gpu_sample(name.to_owned(), usage, used, total, sensors))
        })
        .take(MAX_GPUS)
        .collect()
}

/// Non-blocking unprivileged NVMe health/model/temp scan via `/sys/class/nvme`.
pub(super) fn scan_nvme_sysfs_in(sys_nvme: &Path) -> Vec<SmartInfo> {
    devices(
        sys_nvme,
        |s| s.starts_with("nvme"),
        MAX_SMART_DISKS,
        |name, dir| {
            let model = read_trimmed(dir.join("model")).filter(|value| !value.is_empty())?;
            let health = match read_trimmed(dir.join("state")).as_deref() {
                None | Some("live") => "ok",
                Some("dead" | "deleting") => "crit",
                _ => "warn",
            };
            let prefix = format!("{name}n");
            let device = children(&dir)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|candidate| numbered(candidate, &prefix))
                .min()
                .unwrap_or(name);
            // Depending on the kernel, hwmonX is nested or directly below the controller.
            let temp = children(&dir.join("hwmon"))
                .find_map(|entry| temperature(&entry.path()))
                .or_else(|| {
                    children(&dir)
                        .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"hwmon"))
                        .find_map(|entry| temperature(&entry.path()))
                });
            Some(SmartInfo {
                device,
                model,
                health: health.into(),
                temp,
                wear_pct: None,
                power_hours: None,
            })
        },
    )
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

pub(super) fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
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

    use super::super::tests::ScopedTempDir;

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
