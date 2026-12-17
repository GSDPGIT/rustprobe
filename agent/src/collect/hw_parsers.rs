//! Pure parsers and sysfs scanners for container, GPU, and S.M.A.R.T.
//! telemetry. Compiled across Linux, macOS, Windows, and unit tests.
#![cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]

use std::{borrow::Cow, fs, path::Path};
use crate::transport::Deserialize;
use super::{round2_f64, GpuInfo, SmartInfo};

pub(super) use wire_codec::telemetry::{MAX_CONTAINERS, MAX_GPUS, MAX_SMART as MAX_SMART_DISKS};

// Keep the value optional: a malformed "file" resets the cgroup fallback,
// whereas other counters retain the most recent valid value.
// SKIP counts columns between the name and its value: cgroup files
// use "name value"; ARC uses "name type value".
pub(super) fn stat_fields<const SKIP: usize>(text: &str) -> impl Iterator<Item = (&str, Option<u64>)> {
    text.lines().filter_map(|row| {
        let mut fields = row.split_ascii_whitespace();
        Some((fields.next()?, fields.nth(SKIP).and_then(|word| word.parse().ok())))
    })
}

pub(super) fn working_set((raw, stat): (&str, &str)) -> Option<(u64, u64)> {
    let current = raw.trim().parse::<u64>().ok()?;
    let mut pages = None;
    let (mut inactive, mut active, mut slab, mut shared) = (0u64, 0u64, 0u64, 0u64);
    for pair in stat_fields::<0>(stat) {
        match pair {
            ("file", bytes) => pages = bytes,
            ("inactive_file", Some(n)) => inactive = n,
            ("active_file", Some(n)) => active = n,
            ("slab_reclaimable", Some(n)) => slab = n,
            ("shmem", Some(n)) => shared = n,
            _ => (),
        }
    }
    let reclaim = pages.unwrap_or_else(|| inactive.saturating_add(active)).saturating_add(slab).saturating_sub(shared);
    Some((current.saturating_sub(reclaim), reclaim))
}

pub(super) fn parse_cgroup_cpu_usec(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok().map(|ns| ns / 1000).or_else(|| {
        stat_fields::<0>(text.trim()).find_map(|(key, value)| value.filter(|_| matches!(key, "usage_usec" | "usage")))
    })
}

#[derive(Default, Deserialize, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(super) struct RawContainer {
    pub(super) id: String,
    #[serde(rename = "Names", deserialize_with = "container_name")]
    pub(super) name: String,
    pub(super) image: String,
    pub(super) state: String,
    pub(super) status: String,
}

fn container_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let names = Vec::<String>::deserialize(d)?;
    let mut cleaned = names.iter().map(|s| s.trim().trim_start_matches('/'));
    Ok(cleaned.find(|s| !s.is_empty()).unwrap_or_default().to_owned())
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

pub(super) type Inventory<Rows = Vec<RawContainer>> = (u64, u64, Rows);
struct DockerInventory;

impl<'de> serde::de::Visitor<'de> for DockerInventory {
    type Value = Inventory;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an array of containers")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut rows: A) -> Result<Inventory, A::Error> {
        let mut visible = Vec::new();
        let (mut running, mut total) = (0u64, 0u64);
        while let Some(mut row) = rows.next_element::<RawContainer>()? {
            total = total.saturating_add(1);
            let state = row.state.trim();
            running += u64::from(state.eq_ignore_ascii_case("running"));
            if row.name.is_empty() {
                row.name = row.id.chars().take(12).collect();
            }
            if !row.name.is_empty() {
                let before = |other: &RawContainer| other.name <= row.name;
                if let Some(index) = super::prefix_slot(&mut visible, MAX_CONTAINERS, before) {
                    row.state = if state.is_empty() { "unknown".into() } else { state.to_ascii_lowercase() };
                    visible.insert(index, row);
                }
            }
        }
        Ok((running, total, visible))
    }
}

// Keep validating and counting after the display limit. A bad tail or
// trailing JSON must invalidate the sample, not publish a partial result.
pub(super) fn parse_containers_json(bytes: &[u8]) -> Option<Inventory> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let inventory = serde::Deserializer::deserialize_seq(&mut input, DockerInventory).ok()?;
    input.end().ok()?;
    Some(inventory)
}

pub(super) fn children(root: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(root).into_iter().flatten().filter_map(Result::ok)
}

fn child_names(dir: &Path) -> impl Iterator<Item = String> {
    children(dir).filter_map(|entry| entry.file_name().into_string().ok())
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

// Sort names before reading attributes; only successful readings count towards the cap.
pub(super) fn devices<T>(
    base: &Path,
    accept: impl Fn(&str) -> bool,
    limit: usize,
    mut read: impl FnMut(String, &Path) -> Option<T>,
) -> Vec<T> {
    let mut names: Vec<_> = child_names(base).filter(|name| accept(name)).collect();
    names.sort();
    let mut path = base.to_owned();
    let probe = |name: String| {
        path.push(&name);
        let item = read(name, &path);
        path.pop();
        item
    };
    names.into_iter().filter_map(probe).take(limit).collect()
}

// Connectors, NVML devices, and headless cards without metrics are not DRM samples.
pub(super) fn scan_drm_gpus_in(sys_drm: &Path, remaining: usize) -> Vec<GpuInfo> {
    devices(
        sys_drm,
        |s| numbered(s, "card"),
        remaining.min(MAX_GPUS),
        |card, path| {
            let dev = path.join("device");
            let label = match read_trimmed(dev.join("vendor"))?.to_ascii_lowercase().as_str() {
                "0x1002" => "AMD GPU",
                "0x8086" => "Intel GPU",
                _ => return Option::None,
            };
            let counter = |key: &str| number::<u64>(&dev.join(key));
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
                (counter("mem_info_vram_used").unwrap_or_default(), total),
                sensors,
            ))
        },
    )
}

pub(super) fn gpu_sample(
    label: impl Into<String>,
    usage: f64,
    (used, total): (u64, u64),
    (temp, power_w): (Option<f64>, Option<f64>),
) -> GpuInfo {
    GpuInfo {
        name: label.into(),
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
    celsius(number::<i64>(&dir.join("temp1_input"))? as f64 / 1000.0)
}

fn scan_hwmon_temp_and_power(root: &Path) -> (Option<f64>, Option<f64>) {
    let mut temp = None;
    let mut power = None;
    'hwmon: for dir in children(root).map(|sensor| sensor.path()) {
        temp = temp.or_else(|| temperature(&dir));
        power = power.or_else(|| {
            let raw =
                number::<u64>(&dir.join("power1_average")).or_else(|| number::<u64>(&dir.join("power1_input")))?;
            watts(raw as f64 / 1_000_000.0)
        });
        if temp.is_some() && power.is_some() {
            break 'hwmon;
        }
    }
    (temp, power)
}

/// Parses `Model:` line from `/proc/driver/nvidia/gpus/*/information`.
pub(super) fn parse_nvidia_proc_info(text: &str) -> Option<String> {
    text.lines().find_map(|row| {
        let model = row.strip_prefix("Model:")?.trim();
        (!model.is_empty()).then(|| model.to_owned())
    })
}

/// Parses `nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits`.
pub(super) fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuInfo> {
    let mib = |field: &str| field.parse::<u64>().unwrap_or_default().saturating_mul(1024 * 1024);
    let parse_row = |row: &str| {
        let mut fields = row.split(',').map(str::trim);
        let name = fields.next().filter(|name| !name.is_empty())?;
        let usage = fields.next()?.parse().unwrap_or_default();
        let used = mib(fields.next()?);
        let total = mib(fields.next()?);
        let mut reading = || fields.next()?.parse::<f64>().ok();
        let sensors = (reading().and_then(celsius), reading().and_then(watts));
        Some(gpu_sample(name, usage, (used, total), sensors))
    };
    text.lines().filter_map(parse_row).take(MAX_GPUS).collect()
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
            let device = child_names(dir)
                .filter(|candidate| numbered(candidate, &prefix))
                .min()
                .unwrap_or(name);
            // Depending on the kernel, hwmonX is nested or directly below the controller.
            let temp = children(&dir.join("hwmon"))
                .find_map(|entry| temperature(&entry.path()))
                .or_else(|| {
                    children(dir)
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

macro_rules! smart_readings {
    ($($node:ident { $($key:ident: $kind:ty,)+ })+) => {
        $(
            #[derive(Debug, Default, Deserialize)]
            struct $node {
                $($key: Option<$kind>,)+
            }
        )+
    };
}

smart_readings! {
    SmartctlDoc {
        model_name: String,
        scsi_model_name: String,
        smart_status: SmartStatusNode,
        temperature: SmartTempNode,
        power_on_time: SmartPowerTimeNode,
        nvme_smart_health_information_log: NvmeHealthLog,
        ata_smart_attributes: AtaAttributes,
    }
    SmartStatusNode { passed: bool, }
    SmartTempNode { current: f64, }
    SmartPowerTimeNode { hours: u64, }
    AtaRawVal { value: u64, }
    NvmeHealthLog {
        critical_warning: u64,
        temperature: f64,
        percentage_used: u64,
        power_on_hours: u64,
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "snake_case")]
struct AtaAttributes {
    table: Vec<AtaAttrRow>,
}

#[derive(Debug, Deserialize)]
struct AtaAttrRow {
    id: u32,
    value: Option<u64>,
    raw: Option<AtaRawVal>,
}

/// Parses `smartctl -j -A -H -n standby /dev/<device>` JSON into `SmartInfo`.
pub(super) fn parse_smartctl_json(device: &str, json_bytes: &[u8]) -> Option<SmartInfo> {
    let doc: SmartctlDoc = serde_json::from_slice(json_bytes).ok()?;
    let model = doc
        .model_name
        .or(doc.scsi_model_name)
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())?;

    let nvme = doc.nvme_smart_health_information_log.unwrap_or_default();
    let valid_temp = |degrees: &f64| (1.0..=120.0).contains(degrees);
    let mut temp = doc.temperature.and_then(|t| t.current).filter(valid_temp)
        .or_else(|| nvme.temperature.filter(valid_temp));
    let mut power_hours = doc.power_on_time.and_then(|t| t.hours).or(nvme.power_on_hours);
    let mut wear_pct = nvme.percentage_used.map(|used| used.min(100) as u8);
    let mut bad_sectors = false;

    // ATA attributes fill gaps in the generic and NVMe readings. Evaluate
    // wear thresholds once, after choosing the highest-priority source.
    for attr in doc.ata_smart_attributes.into_iter().flat_map(|ata| ata.table) {
        let raw = attr.raw.and_then(|r| r.value);
        match attr.id {
            5 | 197 | 198 => bad_sectors |= raw.unwrap_or_default() > 0,
            9 => power_hours = power_hours.or(raw),
            190 | 194 if temp.is_none() => {
                temp = raw.map(|r| (r & 0xff) as f64).filter(valid_temp);
            }
            177 | 202 | 231 | 233 if wear_pct.is_none() => {
                wear_pct = attr.value.filter(|&v| v <= 100).map(|remaining| 100 - remaining as u8);
            }
            _ => (),
        }
    }

    let health = match doc.smart_status.and_then(|s| s.passed) {
        Some(false) => "crit",
        _ if nvme.critical_warning.unwrap_or_default() != 0 || wear_pct == Some(100) => "crit",
        _ if bad_sectors || wear_pct.is_some_and(|p| p >= 90) => "warn",
        Some(true) => "ok",
        None => "unknown",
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
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

fn number<T: std::str::FromStr>(path: &Path) -> Option<T> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

scenarios! {
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    @check {
        streamed_inventory_keeps_stable_prefix_and_checks_the_tail {
            use serde_json::json as row_json;

            let mut rows: Vec<_> = (0..40).rev().map(|i| {
                row_json!({"Id": i.to_string(), "Names": ["/same"], "State": " RUNNING "})
            }).collect();
            rows.push(row_json!({"Id": "abcdefghijklm", "Names": [" /", ""]}));
            rows.push(row_json!({"State": "running"}));
            let parse = |rows: &[_]| parse_containers_json(&serde_json::to_vec(rows).unwrap());
            let (running, total, visible) = parse(&rows).unwrap();
            assert_eq!((running, total, visible.len()), (41, 42, 32));
            assert_eq!(visible[0].name, "abcdefghijkl");
            assert_eq!(visible[0].state, "unknown");
            assert_eq!(visible[1].id, "39");
            assert_eq!(visible[31].id, "9");

            rows.push(row_json!({"Names": [5]}));
            assert!(parse(&rows).is_none());
            assert!(parse_containers_json(b"[] trailing").is_none());
        }

        docker_http_chunked_and_containers_json_parse_sort_and_count {
            let json = br#"[
            {"Id":"aaa111222333444","Names":["/redis-cache"],"Image":"redis:7","State":"running","Status":"Up 3 days"},
            {"Id":"bbb111222333444","Names":["/alpine-job"],"Image":"alpine:3","State":"exited","Status":"Exited (0) 1 hour ago"},
            {"Id":"ccc111222333444","Names":["/nginx-proxy"],"Image":"nginx:alpine","State":"running","Status":"Up 12 days"}
        ]"#;
            // Wrap in HTTP/1.1 chunked framing to verify socket HTTP decoder too.
            let half = json.len() / 2;
            let part1 = &json[..half];
            let part2 = &json[half..];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                part1.len()
            );
            let mut raw_http = head.into_bytes();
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
            let memory = |stat| working_set(("8192\n", stat));
            assert_eq!(memory("file 4096\nslab_reclaimable 2048\nshmem 1024\n"), Some((3072, 5120)));
            assert_eq!(memory("file 10\nfile bad\nactive_file 3\ninactive_file 4"), Some((8185, 7)));
            assert_eq!(memory("active_file 2\nactive_file -1\nshmem 5"), Some((8192, 0)));
            assert_eq!(memory("file 18446744073709551615\nslab_reclaimable 1"), Some((0, u64::MAX)));
            assert_eq!(working_set(("bad", "file 10")), None);
        }
    }

    @check(tmp = crate::scratch::TempDir::new("drm")) {
        drm_sysfs_and_nvidia_parsers_extract_gpu_utilization_vram_temp_and_power {
            for (file, value) in [
                ("vendor", "0x1002"), ("product_name", "AMD Radeon PRO W7900"),
                ("gpu_busy_percent", "67"), ("mem_info_vram_used", "8589934592"),
                ("mem_info_vram_total", "48318382080"),
                ("hwmon/hwmon2/temp1_input", "58500"), ("hwmon/hwmon2/power1_average", "215400000"),
            ] {
                tmp.write(&format!("card0/device/{file}"), format!("{value}\n"));
            }
            fs::create_dir_all(tmp.0.join("card0-DP-1")).unwrap();
            tmp.write("card1/device/vendor", "0x1af4\n");

            let proc_info = "Model: \t\t NVIDIA RTX 4090\nIRQ:   \t\t 142\n";
            assert_eq!(parse_nvidia_proc_info(proc_info).as_deref(), Some("NVIDIA RTX 4090"));
            let csv = "NVIDIA RTX 4090, 78.5, 16384, 24576, 64, 315.25\n";
            let amd = ("AMD Radeon PRO W7900", 67.0, 8_589_934_592u64, 48_318_382_080u64, 58.5, 215.4);
            let nvidia = ("NVIDIA RTX 4090", 78.5, 16384 * 1024 * 1024, 24576 * 1024 * 1024, 64.0, 315.25);
            for (rows, (name, usage, used, total, temp, power)) in [
                (scan_drm_gpus_in(&tmp.0, MAX_GPUS), amd),
                (parse_nvidia_smi_csv(csv), nvidia),
            ] {
                assert_eq!(rows.len(), 1, "{name}");
                let gpu = &rows[0];
                assert_eq!(gpu.name, name);
                assert_eq!(gpu.util, usage);
                assert_eq!(gpu.mem_used, used);
                assert_eq!(gpu.mem_total, total);
                assert_eq!(gpu.temp, Some(temp));
                assert_eq!(gpu.power_w, Some(power));
            }
        }
    }

    @check(tmp = crate::scratch::TempDir::new("nvme")) {
        nvme_sysfs_and_smartctl_json_parsers_evaluate_health_wear_and_hours {
            fs::create_dir_all(tmp.0.join("nvme0/nvme0n1")).unwrap();
            tmp.write("nvme0/model", "Samsung SSD 990 PRO 2TB                 \n");
            tmp.write("nvme0/state", "live\n");
            tmp.write("nvme0/hwmon1/temp1_input", "41000\n");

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
}
