//! Typed agent telemetry payload definitions, sanitization deserializers,
//! sticky field recovery, and minute-level aggregation.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use crate::tsdb::MetricSample;
pub use wire_codec::telemetry::{RouteInfo, ServiceStatus, UnlockInfo};

pub(super) const MAX_DISKS: usize = 16;
pub(super) const MAX_CONTAINERS: usize = 32;
pub(super) const MAX_GPUS: usize = 8;
pub(super) const MAX_SMART: usize = 16;
pub(super) const MAX_ROUTES: usize = 16;
pub const MAX_SERVICES: usize = 32;
pub(super) const MAX_UNLOCKS: usize = 16;
pub(super) const MAX_PVE_GUESTS: usize = 64;
pub(super) const MAX_ZFS_POOLS: usize = 16;
pub(super) const IFACE_MAX_BYTES: usize = 1024;

pub(super) const STICKY_KEYS: [&str; 5] = ["boot_id", "iface", "mem_total", "swap_total", "disk_total"];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OpsIdentity { pub node: String, pub deployment: String }

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct OpsReply { pub req_id: String, pub ok: bool, pub error: String, pub status: String, pub data: Value }

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DiskMount { pub fs: String, pub mount: String, pub total: u64, pub used: u64 }

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ContainerInfo {
    #[serde(deserialize_with = "de_nonneg_f64")] pub cpu: f64,
    pub image: String, pub mem: u64, pub name: String, pub state: String, pub status: String,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct GpuInfo {
    pub mem_total: u64, pub mem_used: u64, pub name: String,
    #[serde(deserialize_with = "de_nonneg_f64")] pub power_w: f64,
    #[serde(deserialize_with = "de_nonneg_f64")] pub temp: f64,
    #[serde(deserialize_with = "de_nonneg_f64")] pub util: f64,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct SmartInfo {
    pub device: String, pub health: String, pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub power_hours: Option<u64>,
    #[serde(deserialize_with = "de_nonneg_f64")] pub temp: f64,
    #[serde(deserialize_with = "de_opt_wear", skip_serializing_if = "Option::is_none")] pub wear_pct: Option<u8>,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct PveGuest {
    #[serde(deserialize_with = "de_nonneg_f64")] pub cpu: f64,
    pub kind: String, pub mem: u64, pub mem_max: u64, pub name: String, pub status: String, pub vmid: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct PveInfo {
    #[serde(skip_serializing_if = "Vec::is_empty")] pub guests: Vec<PveGuest>,
    pub lxc_running: u32, pub lxc_total: u32, pub qemu_running: u32, pub qemu_total: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct UpsInfo {
    #[serde(deserialize_with = "de_nonneg_f64")] pub charge_pct: f64,
    #[serde(deserialize_with = "de_nonneg_f64")] pub load_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")] pub power_w: Option<f64>,
    #[serde(alias = "runtime_s", skip_serializing_if = "Option::is_none")] pub runtime_secs: Option<u64>,
    pub status: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ZfsPool {
    pub alloc: u64, pub errors: u64, pub frag_pct: u8, pub free: u64,
    pub health: String, pub name: String, pub size: u64,
}

fn de_nonneg_f64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let val = Option::<f64>::deserialize(d)?.unwrap_or(0.0);
    Ok(if val.is_finite() && val >= 0.0 { val } else { 0.0 })
}

fn de_opt_wear<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    Ok(Option::<u64>::deserialize(d)?.map(|v| v.min(100) as u8))
}

fn de_present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

fn de_iface<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if s.len() <= IFACE_MAX_BYTES => Some(s),
        _ => None,
    })
}

fn de_ssh_ip<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if !s.is_empty() && s.len() <= 96 => {
            let cleaned = crate::db::reported_text(&s, 64);
            (!cleaned.is_empty()).then_some(cleaned)
        }
        _ => None,
    })
}

fn de_ssh_status<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(d)?
        .as_str()
        .filter(|s| matches!(*s, "file" | "journal" | "unavailable"))
        .map(str::to_owned))
}

// Keep at most the contract limit in memory, while still type-checking
// every element. A malformed tail invalidates the report just as before.
struct Limited<T, const MAX: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const MAX: usize> Deserialize<'de> for Limited<T, MAX> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Items<T, const N: usize>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>, const N: usize> serde::de::Visitor<'de> for Items<T, N> {
            type Value = Limited<T, N>;

            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("a sequence")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut source: A) -> Result<Self::Value, A::Error> {
                let mut retained = Vec::with_capacity(source.size_hint().unwrap_or_default().min(N));
                while let Some(item) = source.next_element::<T>()? {
                    if retained.len() < N {
                        retained.push(item);
                    }
                }
                Ok(Limited(retained))
            }
        }

        de.deserialize_seq(Items::<T, MAX>(std::marker::PhantomData))
    }
}

fn de_disks<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<DiskMount>>, D::Error> {
    let Limited(mut items) = Limited::<DiskMount, MAX_DISKS>::deserialize(d)?;
    for entry in &mut items {
        entry.mount = crate::db::reported_text(&entry.mount, 256);
        entry.fs = crate::db::reported_text(&entry.fs, 64);
    }
    Ok(Some(items))
}

fn de_containers<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<ContainerInfo>>, D::Error> {
    let Limited(mut items) = Limited::<ContainerInfo, MAX_CONTAINERS>::deserialize(d)?;
    for c in &mut items {
        c.name = crate::db::reported_text(&c.name, 128);
        c.image = crate::db::reported_text(&c.image, 256);
        c.state = crate::db::reported_text(&c.state, 32);
        c.status = crate::db::reported_text(&c.status, 128);
    }
    Ok(Some(items))
}

fn de_gpus<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<GpuInfo>>, D::Error> {
    let Limited(mut items) = Limited::<GpuInfo, MAX_GPUS>::deserialize(d)?;
    for g in &mut items {
        g.name = crate::db::reported_text(&g.name, 128);
        g.util = g.util.clamp(0.0, 100.0);
    }
    Ok(Some(items))
}

fn de_smart<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<SmartInfo>>, D::Error> {
    let Limited(mut items) = Limited::<SmartInfo, MAX_SMART>::deserialize(d)?;
    for s in &mut items {
        s.device = crate::db::reported_text(&s.device, 64);
        s.model = crate::db::reported_text(&s.model, 128);
        s.health = crate::db::reported_text(&s.health, 16);
    }
    Ok(Some(items))
}

fn de_routes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<RouteInfo>>, D::Error> {
    let Limited(mut items) = Limited::<RouteInfo, MAX_ROUTES>::deserialize(d)?;
    for r in &mut items {
        r.carrier = crate::db::reported_text(&r.carrier, 16);
        r.detail = crate::db::reported_text(&r.detail, 128);
        r.line = crate::db::reported_text(&r.line, 64);
    }
    Ok((!items.is_empty()).then_some(items))
}

fn de_services<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<ServiceStatus>>, D::Error> {
    let Limited(mut items) = Limited::<ServiceStatus, MAX_SERVICES>::deserialize(d)?;
    for s in &mut items {
        s.detail = crate::db::reported_text(&s.detail, 128);
        s.kind = crate::db::reported_text(&s.kind, 16);
        s.name = crate::db::reported_text(&s.name, 64);
        s.target = crate::db::reported_text(&s.target, 128);
    }
    Ok((!items.is_empty()).then_some(items))
}

fn de_unlocks<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<UnlockInfo>>, D::Error> {
    let Limited(mut items) = Limited::<UnlockInfo, MAX_UNLOCKS>::deserialize(d)?;
    for u in &mut items {
        u.region = crate::db::reported_text(&u.region, 16);
        u.service = crate::db::reported_text(&u.service, 32);
        u.status = crate::db::reported_text(&u.status, 16);
    }
    Ok((!items.is_empty()).then_some(items))
}

fn de_pve<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PveInfo>, D::Error> {
    let Some(mut pve) = Option::<PveInfo>::deserialize(d)? else {
        return Ok(None);
    };
    pve.guests.truncate(MAX_PVE_GUESTS);
    for guest in &mut pve.guests {
        guest.kind = crate::db::reported_text(&guest.kind, 16);
        guest.name = crate::db::reported_text(&guest.name, 64);
        guest.status = crate::db::reported_text(&guest.status, 24);
    }
    Ok(Some(pve))
}

fn de_ups<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<UpsInfo>, D::Error> {
    let Some(mut ups) = Option::<UpsInfo>::deserialize(d)? else {
        return Ok(None);
    };
    ups.status = crate::db::reported_text(&ups.status, 32);
    ups.charge_pct = ups.charge_pct.clamp(0.0, 100.0);
    ups.load_pct = ups.load_pct.clamp(0.0, 200.0);
    if ups.power_w.is_some_and(|w| !w.is_finite() || w < 0.0) {
        ups.power_w = None;
    }
    Ok(Some(ups))
}

fn de_zfs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<ZfsPool>>, D::Error> {
    let Some(Limited(mut pools)) = Option::<Limited<ZfsPool, MAX_ZFS_POOLS>>::deserialize(d)? else {
        return Ok(None);
    };
    for pool in &mut pools {
        pool.name = crate::db::reported_text(&pool.name, 64);
        pool.health = crate::db::reported_text(&pool.health, 24);
        pool.frag_pct = pool.frag_pct.min(100);
    }
    Ok((!pools.is_empty()).then_some(pools))
}

macro_rules! define_report {
    (
        views: { $($view:ident: $ty:ty => $borrow:ident,)+ }
        numbers: [$($field:ident),+ $(,)?]
    ) => {
        #[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
        #[serde(default)]
        pub struct Report {
            #[serde(deserialize_with = "de_present", skip_serializing_if = "Option::is_none")] pub(super) boot_id: Option<Value>,
            #[serde(deserialize_with = "de_iface", skip_serializing_if = "Option::is_none")] iface: Option<String>,
            #[serde(deserialize_with = "de_present", skip_serializing_if = "Option::is_none")] pub(super) load: Option<[Number; 3]>,
            #[serde(deserialize_with = "de_disks", skip_serializing_if = "Option::is_none")] disks: Option<Vec<DiskMount>>,
            #[serde(deserialize_with = "de_containers", skip_serializing_if = "Option::is_none")] containers: Option<Vec<ContainerInfo>>,
            #[serde(deserialize_with = "de_gpus", skip_serializing_if = "Option::is_none")] gpus: Option<Vec<GpuInfo>>,
            #[serde(deserialize_with = "de_smart", skip_serializing_if = "Option::is_none")] smart: Option<Vec<SmartInfo>>,
            #[serde(deserialize_with = "de_routes", skip_serializing_if = "Option::is_none")] routes: Option<Vec<RouteInfo>>,
            #[serde(deserialize_with = "de_services", skip_serializing_if = "Option::is_none")] services: Option<Vec<ServiceStatus>>,
            #[serde(deserialize_with = "de_unlocks", skip_serializing_if = "Option::is_none")] unlocks: Option<Vec<UnlockInfo>>,
            #[serde(deserialize_with = "de_pve", skip_serializing_if = "Option::is_none")] pve: Option<PveInfo>,
            #[serde(deserialize_with = "de_ups", skip_serializing_if = "Option::is_none")] ups: Option<UpsInfo>,
            #[serde(deserialize_with = "de_zfs", skip_serializing_if = "Option::is_none")] zfs: Option<Vec<ZfsPool>>,
            #[serde(deserialize_with = "de_ssh_ip", skip_serializing)] pub(super) ssh_alert_ip: Option<String>,
            #[serde(deserialize_with = "de_ssh_status", skip_serializing_if = "Option::is_none")] ssh_status: Option<String>,
            $( #[serde(deserialize_with = "de_present", skip_serializing_if = "Option::is_none")] pub(super) $field: Option<Number>, )*
        }

        impl Report {
            $(
                pub(crate) fn $view(&self) -> Option<&$ty> {
                    self.$view.$borrow()
                }
            )+

            pub(super) fn carries(&self, key: &str) -> bool {
                match key {
                    "boot_id" => self.boot_id.as_ref().is_some_and(|v| !v.is_null() && *v != ""),
                    $(stringify!($view) => self.$view.is_some(),)+
                    _ => self.figure(key).is_some(),
                }
            }

            pub(super) fn numeric_entries(&self) -> [(&'static str, &Option<Number>); [$(stringify!($field)),*].len()] {
                [$((stringify!($field), &self.$field)),*]
            }

            pub(crate) fn figure(&self, key: &str) -> Option<&Number> {
                match key { $(stringify!($field) => self.$field.as_ref(),)* _ => None }
            }
        }
    };
}

define_report! {
    views: {
        load: [Number; 3] => as_ref,
        iface: str => as_deref,
        disks: [DiskMount] => as_deref,
        containers: [ContainerInfo] => as_deref,
        gpus: [GpuInfo] => as_deref,
        smart: [SmartInfo] => as_deref,
        routes: [RouteInfo] => as_deref,
        services: [ServiceStatus] => as_deref,
        unlocks: [UnlockInfo] => as_deref,
        pve: PveInfo => as_ref,
        ssh_status: str => as_deref,
        ups: UpsInfo => as_ref,
        zfs: [ZfsPool] => as_deref,
    }
    numbers: [
        uptime, cpu, cpu_steal, cpu_iowait, mem_total, mem_used, mem_cached, swap_total, swap_used,
        disk_total, disk_used, disk_read, disk_write, net_rx_total, net_tx_total, net_rx, net_tx,
        tcp, udp, procs, temp, containers_running, containers_total, oom_kills, ssh_failed,
    ]
}

impl Report {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        anyhow::ensure!(raw.trim_start().starts_with('{'), "report must be an object");
        Ok(serde_json::from_str(raw)?)
    }

    pub(super) fn extract_sticky(raw: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct StickySubset {
            #[serde(default, deserialize_with = "de_present")]
            boot_id: Option<Value>,
            #[serde(default, deserialize_with = "de_iface")]
            iface: Option<String>,
            #[serde(default, deserialize_with = "de_present")]
            mem_total: Option<Number>,
            #[serde(default, deserialize_with = "de_present")]
            swap_total: Option<Number>,
            #[serde(default, deserialize_with = "de_present")]
            disk_total: Option<Number>,
        }
        if !raw.trim_start().starts_with('{') {
            return None;
        }
        let s: StickySubset = serde_json::from_str(raw).ok()?;
        Some(Self {
            boot_id: s.boot_id,
            iface: s.iface,
            mem_total: s.mem_total,
            swap_total: s.swap_total,
            disk_total: s.disk_total,
            ..Self::default()
        })
    }

    pub(crate) fn boot_id_str(&self) -> Option<&str> {
        self.boot_id
            .as_ref()
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub(super) fn sync_sticky(&mut self, cache: &mut Self) {
        fn merge<T: Clone + PartialEq>(slot: &mut Option<T>, held: &mut Option<T>) {
            match (&*slot, &*held) {
                (Some(val), _) if held.as_ref() != Some(val) => *held = Some(val.clone()),
                (None, Some(val)) => *slot = Some(val.clone()),
                _ => {}
            }
        }
        merge(&mut self.boot_id, &mut cache.boot_id);
        merge(&mut self.iface, &mut cache.iface);
        merge(&mut self.mem_total, &mut cache.mem_total);
        merge(&mut self.swap_total, &mut cache.swap_total);
        merge(&mut self.disk_total, &mut cache.disk_total);
    }
}

#[derive(Debug, Default)]
struct Mean {
    sum: f64,
    count: u32,
}

impl Mean {
    fn add(&mut self, value: &Option<Number>) {
        if let Some(n) = value.as_ref().and_then(Number::as_f64) {
            self.count += 1;
            self.sum += n;
        }
    }

    fn value(&self) -> f64 {
        self.sum / f64::from(self.count.max(1))
    }

    fn finite(&self) -> f64 {
        // Match the old JSON null -> SQL zero fallback on float overflow.
        if self.sum.is_finite() { self.value() } else { 0.0 }
    }
}

// Keep sparse counters independent: a missing sample is not a zero sample.
macro_rules! minute_fields {
    (float: $($float:ident),+; rounded: $($int:ident),+) => {
        #[derive(Debug, Default)]
        pub(super) struct MinuteRollup {
            $($float: Mean,)+
            $($int: Mean,)+
            cpu_max: f64,
            rx_max: f64,
            tx_max: f64,
        }

        impl MinuteRollup {
            pub(super) fn fold(&mut self, report: &Report) {
                $(self.$float.add(&report.$float);)+
                $(self.$int.add(&report.$int);)+
                let peak = |value: &Option<Number>| value.as_ref().and_then(Number::as_f64).unwrap_or_default();
                self.cpu_max = self.cpu_max.max(peak(&report.cpu));
                self.rx_max = self.rx_max.max(peak(&report.net_rx));
                self.tx_max = self.tx_max.max(peak(&report.net_tx));
            }

            pub(super) fn finish(self, ts: i64, rates: (i64, i64)) -> MetricSample {
                MetricSample {
                    ts,
                    $( $float: self.$float.finite(), )+
                    $( $int: self.$int.value().round() as i64, )+
                    net_rx: rates.0,
                    net_tx: rates.1,
                    cpu_max: self.cpu_max,
                    net_rx_max: self.rx_max as i64,
                    net_tx_max: self.tx_max as i64,
                }
            }
        }
    };
}

minute_fields! {
    float: cpu, cpu_steal, temp;
    rounded: mem_used, swap_used, disk_used, tcp, udp, procs, disk_read, disk_write
}

impl Report {
    pub(super) fn capacities(&self) -> [Option<i64>; 3] {
        [&self.mem_total, &self.swap_total, &self.disk_total]
            .map(|value| value.as_ref().and_then(Number::as_i64))
    }

    pub(super) fn instantaneous_rates(&self) -> (i64, i64) {
        let current = |n: &Option<Number>| n.as_ref().and_then(Number::as_i64).unwrap_or_default();
        (current(&self.net_rx), current(&self.net_tx))
    }
}
