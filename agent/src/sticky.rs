//! Compact bitmask-driven sticky report codec and JSON/CBOR RPC envelope writer.

use anyhow::{Context as _, Result};
use crate::{cbor_wire, transport::{Message, Serialize}};
use serde::ser::SerializeMap as _;

use crate::collect::{
    self, ContainerInfo, DiskMount, GpuInfo, PveInfo, RouteInfo, ServiceStatus,
    SmartInfo, UnlockInfo, UpsInfo, ZfsPool,
};

fn is_absent<T>(value: &Option<T>) -> bool {
    value.is_none()
}

#[derive(Serialize, serde::Deserialize)]
pub(crate) struct RpcEnvelope<M, P> {
    pub method: M,
    #[serde(default, rename = "params")]
    pub params: P,
}

pub(crate) fn encode_rpc<T: Serialize>(method: &str, params: T, use_cbor: bool) -> Result<Message> {
    let frame = RpcEnvelope { method, params };
    if let Some(bytes) = try_binary(&frame, use_cbor, |v| cbor_wire::encode(v).ok()) {
        return Ok(Message::Binary(bytes.into()));
    }
    Ok(Message::Text(serde_json::to_string(&frame)?.into()))
}

// JSON is the fallback even when a peer advertises CBOR. Only create the
// intermediate tree for a binary send; reports reuse their scratch buffer.
fn try_binary<T>(frame: &impl Serialize, cbor: bool, encode: impl FnOnce(&serde_json::Value) -> Option<T>) -> Option<T> {
    cbor.then_some(())?;
    encode(&serde_json::to_value(frame).ok()?)
}

struct StickyBit<'a> {
    mask: u64,
    sent: &'a mut u64,
}

impl StickyBit<'_> {
    // Compare the borrowed form for text, slices and plain counters alike.
    // clone_into reuses the existing buffer and runs only after a change.
    fn project<'a, T: ToOwned + PartialEq + ?Sized>(
        &mut self,
        bit: u64,
        slot: &mut T::Owned,
        value: &'a T,
    ) -> Option<&'a T> {
        if self.mask & bit == 0 {
            return Some(value);
        }
        let changed = *self.sent & bit == 0 || value != std::borrow::Borrow::<T>::borrow(slot);
        changed.then(|| {
            value.clone_into(slot);
            *self.sent |= bit;
            value
        })
    }

    fn copy<T: Copy + PartialEq>(&mut self, bit: u64, slot: &mut T, value: T) -> Option<T> {
        self.project(bit, slot, &value).copied()
    }

    fn opt_ref<'a, T: Clone + PartialEq>(
        &mut self,
        bit: u64,
        slot: &mut Option<T>,
        value: Option<&'a T>,
    ) -> Option<&'a T> {
        let item = value?;
        if self.mask & bit == 0 {
            return Some(item);
        }
        match slot {
            Some(cached) => self.project(bit, cached, item),
            Option::None => {
                *slot = Some(item.clone());
                *self.sent |= bit;
                Some(item)
            }
        }
    }
}

// Each policy describes how a metric is projected before comparing it
// with its cache. The registry below owns the wire name, order and bit.
macro_rules! field_value {
    (copy, $s:ident, $b:expr, $c:expr, $v:expr) => { $s.copy($b, $c, $v) };
    (text, $s:ident, $b:expr, $c:expr, $v:expr) => { $s.project($b, $c, $v.as_ref()) };
    (slice, $s:ident, $b:expr, $c:expr, $v:expr) => {
        match $v.is_empty() {
            true => None,
            false => $s.project($b, $c, $v.as_slice()),
        }
    };
    (shared, $s:ident, $b:expr, $c:expr, $v:expr) => {
        $s.opt_ref($b, $c, $v.as_ref()).map(|items| items.as_ref())
    };
    (reference, $s:ident, $b:expr, $c:expr, $v:expr) => { $s.opt_ref($b, $c, $v.as_ref()) };
    (rounded, $s:ident, $b:expr, $c:expr, $v:expr) => { $s.copy($b, $c, collect::round2($v)) };
    (load, $s:ident, $b:expr, $c:expr, $v:expr) => { $s.copy($b, $c, $v.map(collect::round2)) };
    (optional, $s:ident, $b:expr, $c:expr, $v:expr) => {
        $v.and_then(|n| $s.copy($b, $c, n))
    };
    (optional_round, $s:ident, $b:expr, $c:expr, $v:expr) => {
        $v.and_then(|n| $s.copy($b, $c, collect::round2(n)))
    };
    (positive, $s:ident, $b:expr, $c:expr, $v:expr) => {
        $v.filter(|&n| n > 0).and_then(|n| $s.copy($b, $c, n))
    };
}

// The sampled value and the comparison cache differ for rounded and
// optional numbers. All other inputs use the cache type directly.
macro_rules! input_type {
    (text, $t:ty) => { std::sync::Arc<str> };
    (rounded, $t:ty) => { f32 };
    (optional_round, $t:ty) => { Option<f32> };
    (load, $t:ty) => { [f32; 3] };
    (positive, $t:ty) => { Option<$t> };
    (optional, $t:ty) => { Option<$t> };
    ($kind:ident, $t:ty) => { $t };
}

// Complete snapshots retain explicit zero counters, unlike a sticky update.
macro_rules! snapshot_field {
    (rounded, $v:expr) => { Some(collect::round2($v)) };
    (optional_round, $v:expr) => { $v.map(collect::round2) };
    (load, $v:expr) => { Some($v.map(collect::round2)) };
    (shared, $v:expr) => { $v.as_deref() };
    (slice, $v:expr) => { (!$v.is_empty()).then_some($v.as_slice()) };
    (copy, $v:expr) => { Some($v) };
    (text, $v:expr) => { Some($v.as_ref()) };
    ($kind:ident, $v:expr) => { $v.as_ref() };
}

macro_rules! define_sticky_codec {
    ($(
        ($bit:expr, $field:ident, $store:ty, $view:ty, $kind:ident)
        $(with $extra:ident: $plain:ty)?,
    )+) => {
        #[derive(Clone, Debug, Default)]
        pub struct Metrics {
            $(
                pub $field: input_type!($kind, $store),
                $(pub $extra: Option<$plain>,)?
            )+
        }

        impl Serialize for Metrics {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                $(
                    if let Some(value) = snapshot_field!($kind, self.$field) {
                        map.serialize_entry(stringify!($field), &value)?;
                    }
                    $(
                        if let Some(value) = self.$extra {
                            map.serialize_entry(stringify!($extra), &value)?;
                        }
                    )?
                )+
                serde::ser::SerializeMap::end(map)
            }
        }

        fn bit_for_key(key: &str) -> u64 {
            let field = key;
            match field {
                $( stringify!($field) => 1u64 << $bit, )+
                _ => 0u64,
            }
        }

        #[derive(Debug, Default)]
        pub struct StickyEncoder {
            mask: u64,
            sent: u64,
            $( $field: $store, )+
        }

        #[derive(Debug, Serialize)]
        struct DeltaReport<'a> {
            $(
                #[serde(skip_serializing_if = "is_absent")]
                $field: Option<$view>,
            )+
            // Non-sticky observations go last in the delta envelope.
            $($(
                #[serde(skip_serializing_if = "is_absent")]
                $extra: Option<$plain>,
            )?)+
        }

        impl StickyEncoder {
            fn delta<'a>(&mut self, m: &'a Metrics) -> DeltaReport<'a> {
                let mut s = StickyBit { mask: self.mask, sent: &mut self.sent };
                DeltaReport {
                    $( $field: field_value!($kind, s, 1u64 << $bit, &mut self.$field, m.$field), )+
                    $( $( $extra: m.$extra, )? )+
                }
            }
        }
    };
}

define_sticky_codec! {
    (0, boot_id, String, &'a str, text),
    (1, iface, String, &'a str, text),
    (2, uptime, u64, u64, copy),
    (3, cpu, f64, f64, rounded),
    (4, cpu_steal, f64, f64, optional_round),
    (5, cpu_iowait, f64, f64, optional_round),
    (6, load, [f64; 3], [f64; 3], load),
    (7, mem_total, u64, u64, copy),
    (8, mem_used, u64, u64, copy),
    (9, mem_cached, u64, u64, optional),
    (10, swap_total, u64, u64, copy),
    (11, swap_used, u64, u64, copy),
    (12, disk_total, u64, u64, copy),
    (13, disk_used, u64, u64, copy),
    (14, disk_read, u64, u64, optional),
    (15, disk_write, u64, u64, optional),
    (16, disks, Vec<DiskMount>, &'a [DiskMount], slice) with disk_mount_count: u32,
    (17, net_rx_total, u64, u64, copy),
    (18, net_tx_total, u64, u64, copy),
    (19, net_rx, u64, u64, copy),
    (20, net_tx, u64, u64, copy),
    (21, tcp, u32, u32, copy),
    (22, udp, u32, u32, copy),
    (23, procs, u32, u32, copy),
    (24, temp, f64, f64, optional_round),
    (25, containers_running, u64, u64, optional),
    (26, containers_total, u64, u64, optional),
    (27, containers, collect::Samples<ContainerInfo>, &'a [ContainerInfo], shared),
    (28, gpus, collect::Samples<GpuInfo>, &'a [GpuInfo], shared),
    (29, smart, collect::Samples<SmartInfo>, &'a [SmartInfo], shared),
    (30, oom_kills, u64, u64, optional),
    (31, routes, collect::Samples<RouteInfo>, &'a [RouteInfo], shared),
    (32, services, collect::Samples<ServiceStatus>, &'a [ServiceStatus], shared),
    (33, unlocks, collect::Samples<UnlockInfo>, &'a [UnlockInfo], shared),
    (34, pve, Option<PveInfo>, &'a PveInfo, reference),
    (35, ssh_failed, u64, u64, positive) with ssh_status: &'static str,
    (36, ups, Option<UpsInfo>, &'a UpsInfo, reference),
    (37, zfs, collect::Samples<ZfsPool>, &'a [ZfsPool], shared),
}

impl StickyEncoder {
    /// Ignore malformed negotiations without discarding the last good cache.
    /// An omitted sticky list in a valid offer clears the negotiation.
    pub fn negotiate(&mut self, params: &serde_json::Value) {
        #[derive(serde::Deserialize)]
        struct Offer<'a> {
            #[serde(default, borrow)]
            sticky: Vec<&'a str>,
        }
        if let Ok(Offer { sticky }) = serde::Deserialize::deserialize(params) {
            *self = Self::from_keys(&sticky);
        }
    }

    pub fn from_keys(keys: &[&str]) -> Self {
        let mask = keys.iter().fold(0, |mask, key| mask | bit_for_key(key));
        Self { mask, ..Self::default() }
    }

    pub fn encode_report(&mut self, m: &Metrics, scratch: &mut Vec<u8>, use_cbor: bool) -> Result<Message> {
        let frame = RpcEnvelope { method: "report", params: self.delta(m) };
        let encoded = try_binary(&frame, use_cbor, |value| {
            scratch.clear();
            cbor_wire::encode_into(value, scratch).ok()
        });
        if let Some(()) = encoded {
            return Ok(Message::Binary(scratch.clone().into()));
        }
        scratch.clear();
        serde_json::to_writer(&mut *scratch, &frame)?;
        let utf8 = std::str::from_utf8(scratch).context("report utf8")?;
        Ok(Message::Text(utf8.into()))
    }
}

scenarios!(@group check {
    full_and_delta_keep_their_distinct_zero_and_order_policies {
        let mut probe = StickyEncoder::from_keys(&["cpu"]);
        let expected = probe.mask;
        probe.negotiate(&serde_json::json!({"sticky":["unknown", "cpu", "cpu"]}));
        assert_eq!(probe.mask, expected);
        probe.negotiate(&serde_json::json!({"sticky":["uptime", null]}));
        assert_eq!(probe.mask, expected);
        probe.negotiate(&serde_json::json!({}));
        assert_eq!(probe.mask, 0);

        let mut sample = Metrics {
            cpu: 12.346,
            ssh_failed: Some(0),
            ssh_status: Some("file"),
            ups: Some(UpsInfo {
                charge_pct: Some(99),
                load_pct: None,
                power_w: None,
                runtime_secs: None,
                status: "online".into(),
            }),
            ..Metrics::default()
        };
        let full = serde_json::to_string(&sample)?;
        let mut encoder = StickyEncoder::from_keys(&["cpu", "ups"]);
        let first = serde_json::to_string(&encoder.delta(&sample))?;
        for raw in [&full, &first] {
            assert!(raw.contains(r#""cpu":12.35"#));
            assert!(raw.contains(r#""ups":{"charge_pct":99,"status":"online"}"#));
        }
        assert!(full.contains(r#""ssh_failed":0,"ssh_status":"file","ups":"#));
        assert!(!first.contains("ssh_failed"));
        assert!(first.ends_with(r#""ssh_status":"file"}"#));
        let later = serde_json::to_value(encoder.delta(&sample))?;
        assert!(later.get("cpu").is_none() && later.get("ups").is_none());
        assert_eq!(later["ssh_status"], "file");

        // Missing optional fields do not invalidate the last delivered value.
        let mut device = sample.ups.take().unwrap();
        assert!(encoder.delta(&sample).ups.is_none());
        device.charge_pct = Some(75);
        sample.ups = Some(device);
        assert_eq!(encoder.delta(&sample).ups.unwrap().charge_pct, Some(75));
        assert!(encoder.delta(&sample).ups.is_none());
    }
});
