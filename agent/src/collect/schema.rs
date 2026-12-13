//! Wire-compatible telemetry payload structures and two-decimal float rounding
//! shared across all RustProbe agent platform collectors.

use serde::{Serialize, Serializer};
pub use wire_codec::telemetry::{RouteInfo, ServiceStatus, UnlockInfo};

/// Scale factor used for two-decimal-place telemetry rounding.
const HUNDREDTHS: f64 = 100.0;

#[inline]
pub fn round2(raw: f32) -> f64 {
    round2_f64(f64::from(raw))
}

#[inline]
pub fn round2_f64(raw: f64) -> f64 {
    match raw.is_finite() {
        true => (raw * HUNDREDTHS).round() / HUNDREDTHS,
        false => 0.0,
    }
}

fn ser_f32_2dp<S: Serializer>(val: &f32, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_f64(round2(*val))
}

fn ser_opt_f32_2dp<S: Serializer>(val: &Option<f32>, ser: S) -> Result<S::Ok, S::Error> {
    match val {
        Some(inner) => ser.serialize_f64(round2(*inner)),
        None => ser.serialize_none(),
    }
}

fn ser_load_2dp<S: Serializer>(triple: &[f32; 3], ser: S) -> Result<S::Ok, S::Error> {
    [round2(triple[0]), round2(triple[1]), round2(triple[2])].serialize(ser)
}

fn ser_f64_2dp<S: Serializer>(val: &f64, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_f64(round2_f64(*val))
}

fn ser_opt_f64_2dp<S: Serializer>(val: &Option<f64>, ser: S) -> Result<S::Ok, S::Error> {
    match val {
        Some(inner) => ser.serialize_f64(round2_f64(*inner)),
        None => ser.serialize_none(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub virt: String,
    pub cpu_name: String,
    pub cpu_cores: u32,
    pub agent_version: String,
    pub ipv4: String,
    pub ipv6: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiskMount {
    pub mount: String,
    pub fs: String,
    pub total: u64,
    pub used: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContainerInfo {
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    #[serde(serialize_with = "ser_f64_2dp")]
    pub cpu: f64,
    pub mem: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GpuInfo {
    pub name: String,
    #[serde(serialize_with = "ser_f64_2dp")]
    pub util: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f64_2dp")]
    pub temp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f64_2dp")]
    pub power_w: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SmartInfo {
    pub device: String,
    pub model: String,
    pub health: String,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f64_2dp")]
    pub temp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wear_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_hours: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PveInfo {
    pub lxc_running: u32,
    pub lxc_total: u32,
    pub qemu_running: u32,
    pub qemu_total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpsInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_secs: Option<u64>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZfsPool {
    pub alloc: u64,
    pub health: String,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    pub boot_id: String,
    pub iface: String,
    pub uptime: u64,
    #[serde(serialize_with = "ser_f32_2dp")]
    pub cpu: f32,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f32_2dp")]
    pub cpu_steal: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f32_2dp")]
    pub cpu_iowait: Option<f32>,
    #[serde(serialize_with = "ser_load_2dp")]
    pub load: [f32; 3],
    pub mem_total: u64,
    pub mem_used: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_cached: Option<u64>,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disk_total: u64,
    pub disk_used: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_write: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskMount>,
    pub net_rx_total: u64,
    pub net_tx_total: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub tcp: u32,
    pub udp: u32,
    pub procs: u32,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_f32_2dp")]
    pub temp: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub containers_running: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub containers_total: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<ContainerInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub smart: Vec<SmartInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oom_kills: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<RouteInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceStatus>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unlocks: Vec<UnlockInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pve: Option<PveInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_failed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ups: Option<UpsInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub zfs: Vec<ZfsPool>,
}
