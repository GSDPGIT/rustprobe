//! Typed agent telemetry payload definitions, sanitization deserializers,
//! sticky field recovery, and minute-level aggregation.

use crate::api::endpoint::{Deserialize, Serialize, Value};
use anyhow::{ensure, Result};
use serde_json::Number;
use crate::tsdb::MetricSample;
pub(super) use wire_codec::telemetry::{MAX_CONTAINERS, MAX_DISKS, MAX_GPUS, MAX_SMART};
pub(crate) use wire_codec::OpsIdentity;
pub use wire_codec::telemetry::{RouteInfo, ServiceStatus, UnlockInfo};

pub(super) const IFACE_MAX_BYTES: usize = 1024;
pub(super) const MAX_ROUTES: usize = 16;
pub const MAX_SERVICES: usize = 32;
pub(super) const MAX_UNLOCKS: usize = 16;
pub(super) const MAX_PVE_GUESTS: usize = 64;
pub(super) const MAX_ZFS_POOLS: usize = 16;

// Mount records require every field; all other extensions accept sparse input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct DiskMount {
    pub(crate) fs: String,
    pub(crate) mount: String,
    pub(crate) total: u64,
    pub(crate) used: u64,
}

macro_rules! extensions {
    (
        $($(#[$extra:meta])* $kind:ident {
            $($(#[$attr:meta])* $field:ident => $ty:ty $(= $decoder:literal)?,)+
        })+
    ) => {
        $(
            #[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
            #[serde(default, rename_all = "snake_case")]
            $(#[$extra])*
            pub struct $kind {
                $(
                    $(#[$attr])*
                    $(#[serde(deserialize_with = $decoder)])?
                    pub $field: $ty,
                )+
            }
        )+
    };
}

extensions! {
    OpsReply {
        req_id => String,
        ok => bool,
        error => String,
        status => String,
        data => Value,
    }

    ContainerInfo {
        cpu => f64 = "de_nonneg_f64",
        image => String,
        mem => u64,
        name => String,
        state => String,
        status => String,
    }

    GpuInfo {
        mem_total => u64,
        mem_used => u64,
        name => String,
        power_w => f64 = "de_nonneg_f64",
        temp => f64 = "de_nonneg_f64",
        util => f64 = "de_nonneg_f64",
    }

    SmartInfo {
        device => String,
        health => String,
        model => String,
        #[serde(rename = "power_hours", skip_serializing_if = "Option::is_none")]
        power_hours => Option<u64>,
        temp => f64 = "de_nonneg_f64",
        #[serde(deserialize_with = "de_opt_wear", skip_serializing_if = "Option::is_none")]
        wear_pct => Option<u8>,
    }

    PveGuest {
        cpu => f64 = "de_nonneg_f64",
        kind => String,
        mem => u64,
        mem_max => u64,
        name => String,
        status => String,
        vmid => u32,
    }

    PveInfo {
        #[serde(deserialize_with = "de_guests", skip_serializing_if = "Vec::is_empty")]
        guests => Vec<PveGuest>,
        lxc_running => u32,
        lxc_total => u32,
        qemu_running => u32,
        qemu_total => u32,
    }

    UpsInfo {
        #[serde(skip_serializing_if = "Option::is_none")]
        charge_pct => Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        load_pct => Option<f64>,
        #[serde(rename = "power_w", skip_serializing_if = "Option::is_none")]
        power_w => Option<f64>,
        #[serde(alias = "runtime_s", skip_serializing_if = "Option::is_none")]
        runtime_secs => Option<u64>,
        status => String,
    }

    #[derive(Eq)]
    ZfsPool {
        alloc => u64,
        errors => u64,
        frag_pct => u8,
        free => u64,
        health => String,
        name => String,
        size => u64,
    }
}

fn de_nonneg_f64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let number = Option::<f64>::deserialize(d)?;
    Ok(number.filter(|n| n.is_finite() && *n >= 0.0).unwrap_or_default())
}

fn de_opt_wear<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    Ok(Option::<u64>::deserialize(d)?.map(|v| v.min(100) as u8))
}

fn de_present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Option::Some)
}

fn bounded_label<'de, D: serde::Deserializer<'de>>(input: D, limit: usize) -> Result<Option<String>, D::Error> {
    let raw = Value::deserialize(input)?;
    let Value::String(text) = raw else { return Ok(None) };
    Ok((text.len() <= limit).then_some(text))
}

fn de_iface<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    bounded_label(d, IFACE_MAX_BYTES)
}

fn de_ssh_ip<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(bounded_label(d, 96)?.map(|ip| crate::db::reported_text(&ip, 64)).filter(|ip| !ip.is_empty()))
}

fn de_ssh_status<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let state = bounded_label(d, "unavailable".len())?;
    Ok(state.filter(|s| matches!(s.as_str(), "file" | "journal" | "unavailable")))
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

// Centralize list limits, text widths and empty/null handling. Guests
// always yield a Vec. An empty monitored inventory retires previous items,
// whereas an omitted field (or JSON null for ZFS) means no observation.
macro_rules! report_lists {
    ($($decode:ident: $kind:ident, $cap:ident, $mode:ident,
        { $($field:ident: $width:literal),+ } $(, |$row:ident| $adjust:expr)? ;)+) => {
        $(
            fn $decode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<report_lists!(@out $mode $kind), D::Error> {
                let Limited(mut rows) = report_lists!(@read $mode d $kind $cap);
                for row in &mut rows {
                    $(row.$field = crate::db::reported_text(&row.$field, $width);)+
                    $(let $row = row; $adjust;)?
                }
                Ok(report_lists!(@finish $mode rows))
            }
        )+
    };
    (@out required $kind:ident) => { Vec<$kind> };
    (@out $mode:ident $kind:ident) => { Option<Vec<$kind>> };
    (@read nullable $d:ident $kind:ident $cap:ident) => {
        match Option::<Limited<$kind, $cap>>::deserialize($d)? {
            Some(list) => list,
            None => return Ok(None),
        }
    };
    (@read $mode:ident $d:ident $kind:ident $cap:ident) => { Limited::<$kind, $cap>::deserialize($d)? };
    (@finish required $rows:ident) => { $rows };
    (@finish explicit $rows:ident) => { Some($rows) };
    (@finish nullable $rows:ident) => { Some($rows) };
    (@finish optional $rows:ident) => { (!$rows.is_empty()).then_some($rows) };
}

report_lists! {
    de_disks: DiskMount, MAX_DISKS, explicit, { mount: 256, fs: 64 };
    de_containers: ContainerInfo, MAX_CONTAINERS, explicit,
        { name: 128, image: 256, state: 32, status: 128 };
    de_gpus: GpuInfo, MAX_GPUS, explicit,
        { name: 128 }, |gpu| gpu.util = gpu.util.clamp(0.0, 100.0);
    de_smart: SmartInfo, MAX_SMART, explicit, { device: 64, model: 128, health: 16 };
    de_routes: RouteInfo, MAX_ROUTES, optional, { carrier: 16, detail: 128, line: 64 };
    de_services: ServiceStatus, MAX_SERVICES, explicit, { detail: 128, kind: 16, name: 64, target: 128 };
    de_unlocks: UnlockInfo, MAX_UNLOCKS, optional, { region: 16, service: 32, status: 16 };
    de_guests: PveGuest, MAX_PVE_GUESTS, required, { kind: 16, name: 64, status: 24 };
    de_zfs: ZfsPool, MAX_ZFS_POOLS, nullable,
        { name: 64, health: 24 }, |pool| pool.frag_pct = pool.frag_pct.min(100);
}

fn de_ups<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<UpsInfo>, D::Error> {
    Option::<UpsInfo>::deserialize(d).map(|sample| sample.map(|mut ups| {
        ups.status = crate::db::reported_text(&ups.status, 32);
        let valid = |v: &f64| v.is_finite() && *v >= 0.0;
        ups.charge_pct = ups.charge_pct.filter(valid).map(|v| v.min(100.0));
        ups.load_pct = ups.load_pct.filter(valid).map(|v| v.min(200.0));
        ups.power_w = ups.power_w.filter(|w| w.is_finite() && *w >= 0.0);
        ups
    }))
}

macro_rules! define_report {
    (
        views: {
            $($vis:vis $view:ident: $owned:ty $(= $decoder:literal)? => $borrow:ident($ty:ty),)+
        }
        numbers: [$($field:ident),+ $(,)?]
    ) => {
        #[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
        #[serde(default, rename_all = "snake_case")]
        pub(crate) struct Report {
            #[serde(deserialize_with = "de_present", skip_serializing_if = "Option::is_none")] pub(super) boot_id: Option<Value>,
            $(
                #[serde(skip_serializing_if = "Option::is_none" $(, deserialize_with = $decoder)?)]
                $vis $view: Option<$owned>,
            )+
            #[serde(deserialize_with = "de_ssh_ip", skip_serializing)]
            pub(super) ssh_alert_ip: Option<String>,
            $( #[serde(deserialize_with = "de_present", skip_serializing_if = "Option::is_none")] pub(super) $field: Option<Number>, )*
        }

        impl crate::agent_ws::report::Report {
            $(
                pub(crate) fn $view(&self) -> Option<&$ty> {
                    self.$view.$borrow()
                }
            )+

            pub(super) fn carries(&self, field: &str) -> bool {
                match field {
                    "boot_id" => matches!(&self.boot_id, Some(id) if !id.is_null() && *id != ""),
                    $(stringify!($view) => self.$view.is_some(),)+
                    $(stringify!($field) => self.$field.is_some(),)+
                    _other => false,
                }
            }

            // Fail on the first bad field without building a per-frame array
            // of names and pointers to every counter.
            pub(super) fn check_numbers(&self) -> Result<()> {
                fn valid(n: &Number) -> bool {
                    n.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0)
                }
                $(ensure!(self.$field.as_ref().is_none_or(valid), concat!("invalid report field ", stringify!($field)));)+
                self.load.iter().flatten().all(valid).then_some(()).ok_or_else(|| anyhow::anyhow!("invalid load"))
            }

            #[cfg(test)]
            pub(super) const NUMERIC_KEYS: &'static [&'static str] = &[$(stringify!($field)),*];

            $(
                pub(crate) fn $field(&self) -> Option<&Number> {
                    self.$field.as_ref()
                }
            )+

            pub(crate) fn figure(&self, field_key: &str) -> Option<&Number> {
                match field_key { $(stringify!($field) => self.$field(),)* _ => None }
            }
        }
    };
}

define_report! {
    views: {
        iface: String = "de_iface" => as_deref(str),
        pub(super) load: [Number; 3] = "de_present" => as_ref([Number; 3]),
        disks: Vec<DiskMount> = "de_disks" => as_deref([DiskMount]),
        containers: Vec<ContainerInfo> = "de_containers" => as_deref([ContainerInfo]),
        gpus: Vec<GpuInfo> = "de_gpus" => as_deref([GpuInfo]),
        smart: Vec<SmartInfo> = "de_smart" => as_deref([SmartInfo]),
        routes: Vec<RouteInfo> = "de_routes" => as_deref([RouteInfo]),
        services: Vec<ServiceStatus> = "de_services" => as_deref([ServiceStatus]),
        unlocks: Vec<UnlockInfo> = "de_unlocks" => as_deref([UnlockInfo]),
        pve: PveInfo => as_ref(PveInfo),
        ups: UpsInfo = "de_ups" => as_ref(UpsInfo),
        zfs: Vec<ZfsPool> = "de_zfs" => as_deref([ZfsPool]),
        ssh_status: String = "de_ssh_status" => as_deref(str),
    }
    numbers: [
        uptime, cpu, cpu_steal, cpu_iowait, mem_total, mem_used, mem_cached, swap_total, swap_used,
        disk_total, disk_used, disk_read, disk_write, disk_mount_count, net_rx_total, net_tx_total, net_rx, net_tx,
        tcp, udp, procs, temp, containers_running, containers_total, oom_kills, ssh_failed,
    ]
}

impl crate::agent_ws::report::Report {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        ensure!(raw.trim_start().starts_with('{'), "report must be an object");
        Ok(serde_json::from_str(raw)?)
    }

    pub(crate) fn boot_id_str(&self) -> Option<&str> {
        self.boot_id.as_ref()?.as_str().filter(|s| !s.is_empty())
    }

    pub(super) fn transfer_at<T>(&self, arrival: T) -> Option<crate::db::Transfer<&str, T>> {
        let counters = (self.net_rx_total()?.as_i64()?, self.net_tx_total()?.as_i64()?);
        Some(crate::db::Transfer { epoch: self.boot_id_str()?, counters, arrival })
    }

    pub(super) fn boot_time(&self, seen: i64) -> Option<i64> {
        self.uptime()?.as_i64().filter(|&seconds| seconds > 0).map(|seconds| seen - seconds)
    }

    pub(super) fn heartbeat(&self, seen: i64, minute: Option<MetricSample>) -> crate::db::ReportWrite {
        crate::db::ReportWrite { seen, capacities: self.capacities(), minute }
    }

    pub(crate) fn capacities(&self) -> [Option<i64>; 3] {
        [self.mem_total(), self.swap_total(), self.disk_total()].map(|n| n.and_then(Number::as_i64))
    }

    pub(super) fn instantaneous_rates(&self) -> (i64, i64) {
        let [rx_bps, tx_bps] = [self.net_rx(), self.net_tx()].map(|n| n.and_then(Number::as_i64).unwrap_or_default());
        (rx_bps, tx_bps)
    }
}

// Advertise exactly the fields a connection remembers. A rejected report
// can still carry a valid change to these fields, but never to live metrics.
macro_rules! sticky_fields {
    ($($key:ident: $ty:ty => $decode:literal),+ $(,)?) => {
        pub(super) const STICKY_KEYS: &[&str] = &[$(stringify!($key)),+];

        #[derive(Default, Debug, Deserialize)]
        #[serde(default, rename_all = "snake_case")]
        pub(super) struct Sticky {
            $(#[serde(deserialize_with = $decode)] $key: Option<$ty>,)+
        }

        impl crate::agent_ws::report::Sticky {
            pub fn remember(&mut self, raw: &str) {
                if raw.trim_start().starts_with('{') {
                    if let Ok(update) = serde_json::from_str::<Self>(raw) {
                        $(if update.$key.is_some() { self.$key = update.$key; })+
                    }
                }
            }

            pub fn decode(&mut self, raw: &str) -> Result<Report> {
                let mut decoded = Report::parse(raw).inspect_err(|_| self.remember(raw))?;
                $(
                    match &decoded.$key {
                        Some(v) if self.$key.as_ref() != Some(v) => self.$key = Some(v.clone()),
                        None => decoded.$key.clone_from(&self.$key),
                        _other => {}
                    }
                )+
                Ok(decoded)
            }
        }
    };
}

sticky_fields! {
    boot_id: Value => "de_present",
    iface: String => "de_iface",
    mem_total: Number => "de_present",
    swap_total: Number => "de_present",
    disk_total: Number => "de_present",
}

#[derive(Default, Debug)]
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
        match self.sum.is_finite() {
            true => self.value(),
            false => 0.0,
        }
    }
}

// Keep sparse counters independent: a missing sample is not a zero sample.
macro_rules! minute_fields {
    (float: $($float:ident),+; rounded: $($int:ident),+) => {
        #[derive(Default, Debug)]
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
