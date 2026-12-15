//! Public & authenticated read views, snapshot caching, history queries, and FX rates.

use crate::api::endpoint::*;
use std::{
    collections::HashMap,
    io::Write,
    net::IpAddr,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use axum::body::Bytes;
use axum::extract::ws::Utf8Bytes;
use chrono::DateTime;
use serde_json::value::RawValue;

use super::{
    guard::{accepts, answer, can_read_node, fail, with_public_cors, ViewerUser, HISTORY_GATE},
    live_ws::DeltaSnapshot,
};
use crate::agent_ws::{self, Agent};
use crate::db::{self, Node, SessionMeta, Traffic};
use crate::calendar_zone::Zone;

pub(crate) const SNAPSHOT_TTL_MS: i64 = 1_900;
// Cache entries and the generation used to publish them belong to one
// running Hub. An invalidation never forces a rebuild in another instance.
#[derive(Default)]
pub struct ViewCache {
    pub(super) pulse: super::live_ws::Pulse,
    generation: AtomicU64,
    frames: RwLock<[Frame; 2]>,
    pub(super) scoped: RwLock<HashMap<String, Frame>>,
    builders: [Mutex<()>; 2],
    pub(super) delta_builders: [Mutex<()>; 2],
    pub(super) scoped_builders: [Mutex<()>; 16],
    availability: Summary<db::NodeSla>,
    diagnostics: Summary<db::ProbeDiagSummary>,
}

impl ViewCache {
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct Summary<T> {
    latest: RwLock<TimedMap<T>>,
    rebuild: Mutex<()>,
}

#[derive(Default)]
struct TimedMap<T> {
    at: i64,
    values: Arc<HashMap<i64, T>>,
}

#[derive(Clone, Default)]
pub struct Frame {
    pub(crate) at: i64,
    pub(crate) json: Utf8Bytes,
    pub(crate) gzip: Option<Bytes>,
    pub(crate) delta: Option<Arc<DeltaSnapshot>>,
}

impl Frame {
    pub(super) fn scoped_slot(
        map: &mut HashMap<String, Frame>,
        key: String,
        keep: impl Fn(&Frame) -> bool,
    ) -> &mut Frame {
        const CAPACITY: usize = 64;
        if map.len() >= CAPACITY && !map.contains_key(&key) {
            map.retain(|_, entry| keep(entry));
            if map.len() >= CAPACITY {
                map.clear();
            }
        }
        map.entry(key).or_default()
    }

    pub(super) fn fresh(&self, now_ms: i64) -> bool {
        (0..SNAPSHOT_TTL_MS).contains(&now_ms.saturating_sub(self.at))
    }

    fn ready(&self, now_ms: i64, gzip: bool) -> bool {
        self.fresh(now_ms) && !self.json.is_empty() && (!gzip || self.gzip.is_some())
    }

    // Compression is a derivative of an existing frame, not a new TTL.
    fn render(&self, at: i64, compress: bool, build: impl FnOnce() -> Utf8Bytes) -> Self {
        let (at, json) = if self.ready(at, false) {
            (self.at, self.json.clone())
        } else {
            (at, build())
        };
        let gzip = compress.then(|| gzip_bytes(json.as_bytes())).flatten();
        Self { at, json, gzip, delta: None }
    }
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Address<'a> {
    pub(crate) address: &'a str,
    pub(crate) source: &'a str,
}

pub(crate) struct MetricsView<'a> {
    pub(crate) report: &'a agent_ws::Report,
    pub(crate) traffic: &'a Traffic,
    pub(crate) full: bool,
    pub(crate) strip_hardware: bool,
}

// Single ordered contract for the full wire payload, fast deltas and
// metadata hashes. Capacity fields already live in the node metadata.
#[derive(Clone, Copy)]
enum Source {
    Fast,
    FastOptional,
    Capacity,
    Required,
    Optional,
    Hardware,
    Admin,
    Traffic,
}

#[derive(Clone, Copy, PartialEq)]
enum Part { Snapshot, Changes, Metadata }

pub(super) struct MetricPart<'a>(&'a MetricsView<'a>, Part);

impl MetricsView<'_> {
    pub(super) fn changes(&self) -> MetricPart<'_> { MetricPart(self, Part::Changes) }
    pub(super) fn metadata(&self) -> MetricPart<'_> { MetricPart(self, Part::Metadata) }
}

impl Serialize for MetricsView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        MetricPart(self, Part::Snapshot).serialize(serializer)
    }
}

macro_rules! metric_projection {
    ($($kind:ident: $($key:ident),+;)+) => {
        pub(crate) fn report_contract() -> impl Iterator<Item = (&'static str, bool)> {
            use Source::*;
            const FIELDS: &[(&str, Source)] = &[$($((stringify!($key), $kind),)+)+];
            FIELDS.iter().filter_map(|&(key, group)| match group {
                Admin | Traffic => None,
                _ => Some((key, matches!(group, Fast | Required | Capacity))),
            })
        }

        impl Serialize for MetricPart<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let Self(view, part) = *self;
                let mut out = serializer.serialize_map(None)?;
                $(metric_projection!(@write view, out, part, $kind: $($key),+);)+
                out.end()
            }
        }
    };
    (@write $v:ident, $out:ident, $part:ident, Traffic: $($key:ident),+) => {
        if $part == Part::Snapshot {
            $($out.serialize_entry(stringify!($key), &$v.traffic.$key)?;)+
        }
    };
    (@write $v:ident, $out:ident, $part:ident, $kind:ident: $($key:ident),+) => {{
        let group = Source::$kind;
        let fast = matches!(group, Source::Fast | Source::FastOptional);
        let allowed = match group {
            Source::Admin => $v.full,
            Source::Hardware => !$v.strip_hardware,
            _ => true,
        };
        if $part == Part::Metadata && !fast && !matches!(group, Source::Capacity) {
            $($out.serialize_entry(stringify!($key), &$v.report.$key().filter(|_| allowed))?;)+
        } else if allowed && ($part == Part::Snapshot || ($part == Part::Changes && fast)) {
            $(if let Some(value) = $v.report.$key() {
                $out.serialize_entry(stringify!($key), value)?;
            })+
        }
    }};
}

metric_projection! {
    Hardware: containers, containers_running, containers_total;
    Fast: cpu;
    Optional: cpu_iowait, cpu_steal, disk_read;
    Capacity: disk_total;
    Fast: disk_used;
    Optional: disk_write;
    Hardware: disks, gpus;
    Admin: iface;
    Required: load;
    Optional: mem_cached;
    Capacity: mem_total;
    Fast: mem_used;
    Traffic: month_rx, month_tx;
    Fast: net_rx, net_tx;
    Optional: oom_kills;
    Fast: procs;
    Hardware: pve;
    Optional: routes, services;
    Hardware: smart;
    Optional: ssh_failed;
    Admin: ssh_status;
    Capacity: swap_total;
    Fast: swap_used, tcp;
    FastOptional: temp;
    Traffic: total_rx, total_tx;
    Fast: udp;
    Optional: unlocks;
    Hardware: ups;
    Fast: uptime;
    Hardware: zfs;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Audience {
    Admin,
    Public,
    Compact,
}

// Keep the age on the wire but out of the change fingerprint.
#[derive(Clone, Copy, Serialize)]
pub(super) struct Presence {
    pub id: i64,
    pub online: bool,
    pub last_seen: i64,
    last_seen_ago: Option<i64>,
}

impl Presence {
    fn at(node: &Node, live: Option<&Agent>, timestamp: i64) -> Self {
        let reported = live.map(|a| a.last_seen).filter(|ts| *ts > 0);
        let seen = reported.unwrap_or(node.last_seen);
        Self {
            id: node.id,
            online: live.is_some(),
            last_seen: seen,
            last_seen_ago: (seen > 0).then(|| (timestamp - seen).max(0)),
        }
    }
}

// Borrow the records instead of copying every scalar and string slice into
// a second model for the whole fleet. Keep only the computed values here.
pub(crate) struct NodeView<'a> {
    node: &'a Node,
    audience: Audience,
    addresses: Vec<Address<'a>>,
    ipv4_auto: &'a str,
    ipv6_auto: &'a str,
    interval: Option<u64>,
    expires_in: Option<i64>,
    net_diag: &'a str,
    rbl_hits: Vec<String>,
    uptime_bars: Option<&'a [u8; 30]>,
    pub(super) sla_30d: Option<f64>,
    pub(super) presence: Presence,
    pub(super) metrics: Option<MetricsView<'a>>,
    pub(super) traffic: &'a Traffic,
    pub(super) month_used: i64,
}

impl<'a> NodeView<'a> {
    pub(super) fn mute_until(&self) -> i64 {
        self.node.mute_until
    }

    // Metadata and complete rows must agree on key order. For a metadata
    // fingerprint, absent admin fields are null and empty sparse fields stay
    // present. Live values are transmitted separately in the delta stream.
    pub(super) fn write_fields<M: serde::ser::SerializeMap>(
        &self,
        out: &mut M,
        metadata: bool,
    ) -> Result<(), M::Error> {
        let node = self.node;
        let usage = self.traffic;
        let compact = self.audience == Audience::Compact;
        let detail = |text: &'a str| if compact { "" } else { text };
        let capacity = |key: &str, fallback| {
            self.metrics.as_ref()
                .and_then(|metrics| metrics.report.figure(key)?.as_i64())
                .unwrap_or(fallback)
        };
        macro_rules! field {
            (admin $key:ident, $value:expr) => {
                if self.audience == Audience::Admin {
                    field!($key, $value);
                } else if metadata {
                    field!($key, ());
                }
            };
            (live $key:ident, $value:expr) => {
                if !metadata {
                    field!($key, $value);
                }
            };
            (sparse $key:ident, $value:expr) => {
                if metadata || !$value.is_empty() {
                    field!($key, $value);
                }
            };
            ($key:ident, $value:expr) => {
                out.serialize_entry(stringify!($key), &$value)?
            };
        }

        field!(admin addresses, self.addresses);
        field!(agent_version, node.agent_version);
        field!(arch, node.arch);
        field!(billing_cycle, detail(&node.billing_cycle));
        field!(admin billing_timezone, node.billing_timezone);
        field!(country, node.region());
        field!(admin country_auto, node.country);
        field!(admin country_pin, node.country_pin);
        field!(cpu_cores, node.cpu_cores);
        field!(cpu_name, detail(&node.cpu_name));
        field!(currency, detail(&node.currency));
        field!(live day_rx, usage.day_rx);
        field!(live day_tx, usage.day_tx);
        field!(disk_total, capacity("disk_total", node.disk_total));
        field!(expires_at, node.expires_at.as_deref().filter(|_| !compact));
        field!(expires_in, self.expires_in);
        field!(group, node.group);
        field!(admin hostname, node.hostname);
        field!(id, node.id);
        field!(admin interval, self.interval);
        field!(admin ip, node.ip);
        field!(sparse ip_rir_country, node.ip_rir_country);
        field!(admin ipv4, node.ipv4);
        field!(admin ipv4_auto, self.ipv4_auto);
        field!(admin ipv4_pin, node.ipv4_pin);
        field!(admin ipv6, node.ipv6);
        field!(admin ipv6_auto, self.ipv6_auto);
        field!(admin ipv6_pin, node.ipv6_pin);
        field!(kernel, detail(&node.kernel));
        field!(live last_seen, self.presence.last_seen);
        field!(live last_seen_ago, self.presence.last_seen_ago);
        field!(mem_total, capacity("mem_total", node.mem_total));
        field!(live metrics, self.metrics);
        field!(live month_rx, usage.month_rx);
        field!(month_start, usage.month_start);
        field!(live month_tx, usage.month_tx);
        field!(live month_used, self.month_used);
        field!(mute_until, node.mute_until);
        field!(name, node.name);
        field!(sparse net_diag, self.net_diag);
        field!(admin notify, node.notify);
        field!(online, self.presence.online);
        field!(os, detail(&node.os));
        field!(price, if compact { 0.0 } else { node.price });
        field!(admin probe_extra, node.probe_extra);
        field!(public, node.public);
        field!(public_remark, node.public_remark);
        field!(sparse rbl_hits, self.rbl_hits);
        field!(admin remark, node.remark);
        field!(sla_30d, self.sla_30d);
        field!(sort, node.sort);
        field!(swap_total, capacity("swap_total", node.swap_total));
        field!(live total_rx, usage.total_rx);
        field!(live total_tx, usage.total_tx);
        field!(traffic_base, node.traffic_base);
        field!(traffic_limit, node.traffic_limit);
        field!(traffic_mode, node.traffic_mode);
        field!(traffic_reset_day, node.traffic_reset_day);
        field!(admin traffic_reset_time, node.traffic_reset_time);
        field!(uptime_bars, self.uptime_bars);
        field!(virt, detail(&node.virt));
        field!(admin watch_targets, node.watch_targets);
        Ok(())
    }
}

impl Serialize for NodeView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        self.write_fields(&mut map, false)?;
        serde::ser::SerializeMap::end(map)
    }
}

// Resolve each family once. The preview for one family ignores only its own
// pin: a valid choice for the other family still suppresses private fallbacks.
fn node_addresses<'a>(node: &'a Node) -> (Vec<Address<'a>>, &'a str, &'a str) {
    let exits = [node.ip.as_str(), node.ip_other.as_str()];
    let public = |raw: &str, v6: bool| {
        raw.parse::<IpAddr>()
            .is_ok_and(|addr| addr.is_ipv6() == v6 && agent_ws::public(addr))
    };
    let candidate = |address: &'a str, source: &'static str| {
        (!address.is_empty()).then_some(Address { address, source })
    };
    let automatic = |iface: &'a str, v6| {
        if iface.is_empty() || public(iface, v6) {
            candidate(iface, "interface")
        } else {
            exits.into_iter().find(|ip| public(ip, v6)).map(|address| Address { address, source: "exit" })
        }
    };
    let auto4 = automatic(node.ipv4.as_str(), false);
    let auto6 = automatic(node.ipv6.as_str(), true);
    let v4 = candidate(&node.ipv4_pin, "manual").or(auto4);
    let v6 = candidate(&node.ipv6_pin, "manual").or(auto6);
    let choose = |preferred: [Option<Address<'a>>; 2]| {
        let chosen = if preferred.iter().any(Option::is_some) {
            preferred
        } else if !node.ipv4.is_empty() || !node.ipv6.is_empty() {
            [candidate(&node.ipv4, "interface"), candidate(&node.ipv6, "interface")]
        } else {
            [candidate(exits[0], "connection"), None]
        };
        chosen.into_iter().flatten()
    };
    let ipv4 = choose([auto4, v6]).find(|a| !a.address.contains(':'));
    let ipv6 = choose([v4, auto6]).find(|a| a.address.contains(':'));
    (
        choose([v4, v6]).collect(),
        ipv4.map_or("", |a| a.address),
        ipv6.map_or("", |a| a.address),
    )
}

// One set of lookups and one clock for every row in a response. Only live
// snapshots need probe diagnostics; published exports leave them absent.
struct FleetReadings {
    now: DateTime<Utc>,
    zone: Zone,
    usage: HashMap<i64, Traffic>,
    empty: Traffic,
    uptime: Arc<HashMap<i64, db::NodeSla>>,
    diagnostics: Option<Arc<HashMap<i64, db::ProbeDiagSummary>>>,
}

impl FleetReadings {
    fn load(app: &App, now: DateTime<Utc>, live: bool) -> Self {
        let zone = app.db.hub_zone();
        Self {
            now,
            usage: app.db.all_traffic(),
            empty: Traffic::default(),
            uptime: cached_sla(app, now, &zone),
            diagnostics: live.then(|| cached_diag(app, now.timestamp())),
            zone,
        }
    }

    fn project<'a>(&'a self, node: &'a Node, agent: Option<&'a Agent>, audience: Audience) -> NodeView<'a> {
        let full = audience == Audience::Admin;
        let strip_hardware = audience == Audience::Compact;
        let traffic = self.usage.get(&node.id).unwrap_or(&self.empty);
        let sla = self.uptime.get(&node.id);
        let diag = self.diagnostics.as_ref().and_then(|map| map.get(&node.id)).copied();
        let now = self.now;
        let hub_zone = &self.zone;
        let report = agent.and_then(|a| a.metrics.as_deref());
        let presence = Presence::at(node, agent, now.timestamp());
        let net_diag = crate::netdiag::diagnose_node(
            presence.online,
            presence.last_seen,
            node.down_since,
            node.mute_until,
            now.timestamp(),
            diag,
        );
        let (addresses, ipv4_auto, ipv6_auto) = if full { node_addresses(node) } else { Default::default() };
        let expires_in = if strip_hardware {
            None
        } else {
            node.expiry_dates(now, hub_zone).map(|(end, today)| (end - today).num_days())
        };

        NodeView {
            node,
            audience,
            addresses,
            ipv4_auto,
            ipv6_auto,
            interval: if full { agent.and_then(Agent::interval) } else { None },
            expires_in,
            net_diag,
            rbl_hits: crate::netdiag::parse_rbl_hits(&node.rbl_hits),
            uptime_bars: sla.and_then(|(_, bars)| bars.as_ref()),
            sla_30d: sla.and_then(|(percent, _)| *percent),
            presence,
            metrics: report.map(|report| MetricsView { report, traffic, full, strip_hardware }),
            traffic,
            month_used: traffic.monthly_meter(&node.traffic_mode).0,
        }
    }
}

#[derive(Default)]
pub(super) struct FleetTotals {
    pub total: usize,
    pub online: usize,
    sum: f64,
    samples: usize,
}

impl FleetTotals {
    pub fn include(&mut self, node: &NodeView<'_>) {
        self.total += 1;
        self.online += usize::from(node.presence.online);
        if let Some(percent) = node.sla_30d {
            self.sum += percent;
            self.samples += 1;
        }
    }

    pub fn mean(&self) -> Option<f64> {
        (self.samples != 0).then(|| self.sum / self.samples as f64)
    }
}

pub(super) struct FleetExport {
    pub nodes: Vec<Box<RawValue>>,
    pub totals: FleetTotals,
}

impl FleetExport {
    pub fn sla(&self) -> Option<f64> {
        let stats = &self.totals;
        (stats.samples > 0).then(|| (stats.sum * 100.0 / stats.samples as f64).round() / 100.0)
    }
}

// Release the agent lock before any matrix query or network write. Keep
// serialized rows instead of building and cloning a JSON tree per node.
pub(super) fn export_fleet(app: &App, now: DateTime<Utc>, selected: &[Node], show_hardware: bool) -> FleetExport {
    let mut export = FleetExport { nodes: Vec::with_capacity(selected.len()), totals: FleetTotals::default() };
    if selected.is_empty() {
        return export;
    }
    let readings = FleetReadings::load(app, now, false);
    let audience = if show_hardware { Audience::Public } else { Audience::Compact };
    let agents = app.agents();
    for node in selected {
        let view = readings.project(node, agents.get(&node.id), audience);
        export.totals.include(&view);
        if let Ok(row) = serde_json::value::to_raw_value(&view) {
            export.nodes.push(row);
        }
    }
    export
}

// Readers keep an immutable map across serialization without holding the
// cache lock or copying the entire fleet for each audience.
impl<T> Summary<T> {
    fn get(&self, now: i64, ttl: i64, load: impl FnOnce() -> HashMap<i64, T>) -> Arc<HashMap<i64, T>> {
        let lookup = || {
            let entry = self.latest.read().ok()?;
            (entry.at != 0 && (0..ttl).contains(&(now - entry.at))).then(|| entry.values.clone())
        };
        if let Some(hit) = lookup() {
            return hit;
        }
        let _guard = db::lock(&self.rebuild);
        if let Some(hit) = lookup() {
            return hit;
        }
        let values = Arc::new(load());
        if let Ok(mut slot) = self.latest.write() {
            *slot = TimedMap { at: now, values: values.clone() };
        }
        values
    }

    fn expire(&self) {
        if let Ok(mut entry) = self.latest.write() {
            entry.at = 0;
        }
    }
}

pub(crate) fn cached_sla(app: &App, now: DateTime<Utc>, hub_zone: &Zone) -> Arc<HashMap<i64, db::NodeSla>> {
    app.views.availability.get(now.timestamp(), 60, || {
        app.db.sla_summary(now, hub_zone).unwrap_or_default()
    })
}

fn cached_diag(app: &App, now: i64) -> Arc<HashMap<i64, db::ProbeDiagSummary>> {
    app.views.diagnostics.get(now, 15, || app.db.probe_diag_summary(now).unwrap_or_default())
}

// Project one row at a time. The borrowed snapshot cannot outlive its
// agent read guard, and the wire order is still the database order.
pub(super) struct FleetRows<'a> {
    source: &'a [Node],
    agents: &'a HashMap<i64, Agent>,
    readings: &'a FleetReadings,
    audience: Audience,
    keep: &'a dyn Fn(&Node) -> bool,
}

impl FleetRows<'_> {
    pub(super) fn iter(&self) -> impl Iterator<Item = NodeView<'_>> {
        self.source.iter().filter(|node| (self.keep)(node)).map(|node| {
            self.readings.project(node, self.agents.get(&node.id), self.audience)
        })
    }
}

impl Serialize for FleetRows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

pub(super) fn with_visible_nodes<T>(
    app: &App,
    full: bool,
    scope: Option<&SessionMeta>,
    visit: impl FnOnce(FleetRows<'_>) -> T,
) -> anyhow::Result<T> {
    let nodes = match (full, scope) {
        (true, _) => app.db.nodes()?,
        (false, Some(_)) => app.db.watch_nodes()?,
        (false, None) => app.db.page_nodes(&[], "")?,
    };
    let readings = FleetReadings::load(app, Utc::now(), true);
    let keep = |node: &Node| scope.map_or(full || node.public, |meta| meta.allows_group(&node.group));
    Ok(visit(FleetRows {
        source: &nodes,
        agents: &app.agents(),
        readings: &readings,
        audience: if full { Audience::Admin } else { Audience::Public },
        keep: &keep,
    }))
}

pub(crate) fn read_snapshot(app: &App) -> RwLockReadGuard<'_, [Frame; 2]> {
    db::acquire(app.views.frames.try_read(), || app.views.frames.read())
}

pub(crate) fn write_snapshot(app: &App) -> RwLockWriteGuard<'_, [Frame; 2]> {
    db::acquire(app.views.frames.try_write(), || app.views.frames.write())
}

pub(crate) fn invalidate_snapshot(app: &App) {
    app.views.generation.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut scoped) = app.views.scoped.write() {
        scoped.clear();
    }
    for slot in write_snapshot(app).iter_mut() {
        slot.at = 0;
        slot.delta = None;
    }
    app.views.availability.expire();
    app.views.diagnostics.expire();
}

pub(crate) fn scoped_cache_key(meta: &SessionMeta) -> String {
    let mut parts: Vec<String> = meta
        .allowed_groups
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    parts.sort_unstable();
    parts.dedup();
    parts.join(",")
}

pub(crate) fn gzip_bytes(raw: &[u8]) -> Option<Bytes> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(raw).ok()?;
    enc.finish().ok().map(Into::into)
}

fn encode_snapshot(app: &App, admin: bool, scope: Option<&SessionMeta>) -> Utf8Bytes {
    #[derive(Serialize)]
    struct Envelope<T> {
        admin: bool,
        nodes: T,
    }
    with_visible_nodes(app, admin, scope, |nodes| serde_json::to_string(&Envelope { admin, nodes }))
        .unwrap_or_else(|_| serde_json::to_string(&Envelope { admin, nodes: [(); 0] }))
        .unwrap_or_default()
        .into()
}

pub(crate) fn scoped_snapshot(app: &App, meta: &SessionMeta, want_gzip: bool) -> Frame {
    let cache_key = scoped_cache_key(meta);
    let now_ms = Utc::now().timestamp_millis();

    {
        let map = app.views.scoped.read().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = map.get(&cache_key).filter(|f| f.ready(now_ms, want_gzip)) {
            return hit.clone();
        }
    }

    let mut map = app.views.scoped.write().unwrap_or_else(|e| e.into_inner());
    let slot = Frame::scoped_slot(&mut map, cache_key, |frame| frame.fresh(now_ms));
    if !slot.ready(now_ms, want_gzip) {
        let mut next = slot.render(now_ms, want_gzip, || encode_snapshot(app, false, Some(meta)));
        if slot.ready(now_ms, false) {
            next.delta = slot.delta.take();
        }
        *slot = next;
    }
    slot.clone()
}

fn ensure_fresh_frame<T>(app: &App, full: bool, want_gzip: bool, project: impl FnOnce(&Frame) -> T) -> T {
    let idx = usize::from(full);
    {
        let slot = &read_snapshot(app)[idx];
        if slot.ready(Utc::now().timestamp_millis(), want_gzip) {
            return project(slot);
        }
    }
    let _writer = db::lock(&app.views.builders[idx]);
    let mut retry = true;
    loop {
        let generation = app.views.generation();
        let at = Utc::now().timestamp_millis();
        let frame = read_snapshot(app)[idx].clone();
        if frame.ready(at, want_gzip) {
            return project(&frame);
        }
        // Render and compress without a snapshot lock. A concurrent WS
        // update owns the delta slot even while we are rebuilding JSON.
        let mut next = frame.render(at, want_gzip, || encode_snapshot(app, full, None));
        {
            let mut slots = write_snapshot(app);
            if app.views.generation() == generation {
                next.delta = slots[idx].delta.take();
                slots[idx] = next;
                return project(&slots[idx]);
            }
        }
        if !retry {
            return project(&next);
        }
        retry = false;
    }
}

pub(crate) fn live_snapshot(app: &App, full: bool) -> Utf8Bytes {
    ensure_fresh_frame(app, full, false, |f| f.json.clone())
}

pub(crate) fn live_gzip_for(app: &App, full: bool) -> Bytes {
    ensure_fresh_frame(app, full, true, |f| f.gzip.clone().unwrap_or_default())
}

pub async fn me((State(app), headers): SiteRequest) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    let authed_now = viewer.is_some();
    let (role, username, allowed_groups) = match &viewer {
        Some(ViewerUser(meta)) => (meta.role.as_str(), meta.username.as_str(), meta.allowed_groups_list()),
        None => ("", "", Vec::new()),
    };
    let github = crate::auth::github_enabled(&app);
    let payload = Json(json!({
        "authed": authed_now,
        "role": role,
        "username": username,
        "allowed_groups": allowed_groups,
        "github": github,
        "github_enabled": github,
        "totp_enabled": crate::auth::totp_enabled(&app),
        "passkey_enabled": app.db.has_passkeys(),
        "oidc_enabled": crate::auth::oidc_enabled(&app),
        "oidc_name": crate::auth::oidc_name(&app),
        "site_name": app.db.get("site_name").unwrap_or_else(|| "RustProbe".to_owned()),
        "public_page": app.public_page(),
        "history_days": app.db.retention_days(),
        "site": app.site,
    }));
    if authed_now { payload.into_response() } else { with_public_cors(payload) }
}

pub async fn nodes((State(app), headers): SiteRequest) -> Response {
    let json_type = (header::CONTENT_TYPE, "application/json");
    if let Some(ViewerUser(meta)) = ViewerUser::from_headers(&app, &headers) {
        let body = match meta.role.as_str() {
            "admin" => live_snapshot(&app, true),
            _ => scoped_snapshot(&app, &meta, false).json,
        };
        let private = (header::CACHE_CONTROL, "no-store, no-transform");
        return ([json_type, private], Bytes::from(body)).into_response();
    }
    if !app.public_page() {
        return login_required();
    }
    if accepts(&headers, "gzip") {
        let encoding = (header::CONTENT_ENCODING, "gzip");
        let vary = (header::VARY, "accept-encoding");
        with_public_cors(([json_type, encoding, vary], live_gzip_for(&app, false)))
    } else {
        with_public_cors(([json_type], Bytes::from(live_snapshot(&app, false))))
    }
}

#[derive(Deserialize)]
pub struct Window {
    hours: Option<i64>,
    points: Option<i64>,
    series: Option<String>,
}

impl Window {
    fn history(&self, db: &db::Db, node: i64, now: i64) -> anyhow::Result<History> {
        let hours = self.hours.unwrap_or(6).clamp(1, db.retention_days() * 24);
        let span = db::Span::chart(now, hours, self.points);
        let mut output = History { step: span.step, loss: json!({}), ..History::default() };
        let series = self.series.as_deref();
        let with_probes = matches!(series, None | Some("ping"));
        if with_probes {
            (output.probes, output.probe_meta) = db.ping_labels(node).unwrap_or_default();
        }
        if matches!(series, None | Some("metrics")) {
            output.metrics = db.metrics(node, span)?;
        }
        if with_probes {
            (output.ping, output.loss) = db.ping_records(node, span)?;
        }
        Ok(output)
    }
}

// Serialize directly in the existing wire order without an intermediate JSON map.
#[derive(Serialize, Default)]
struct History {
    loss: Value,
    metrics: Vec<Value>,
    ping: Vec<db::ProbePoint>,
    probe_meta: serde_json::Map<String, Value>,
    probes: serde_json::Map<String, Value>,
    step: i64,
}

type NodeChart = (Path<i64>, Query<Window>);

pub async fn metrics(request: SiteRequest, (Path(id), Query(window)): NodeChart) -> Response {
    HistoryRead::Chart(id, window).run(request).await
}

#[derive(Deserialize)]
pub struct HistoryHours {
    hours: Option<i64>,
}

impl HistoryHours {
    pub(super) fn requested(&self) -> i64 {
        self.hours.unwrap_or(24)
    }
}

pub async fn latency_matrix(request: SiteRequest, Query(window): Query<HistoryHours>) -> Response {
    HistoryRead::Matrix(window.requested()).run(request).await
}

#[derive(Deserialize)]
pub struct FocusProbesQuery {
    limit: Option<usize>,
}

pub async fn focus_probes(request: SiteRequest, Query(query): Query<FocusProbesQuery>) -> Response {
    HistoryRead::Focus(query.limit.unwrap_or(24)).run(request).await
}

pub(super) enum HistoryRead {
    Chart(i64, Window),
    Matrix(i64),
    Focus(usize),
    Checks,
    Heartbeat(i64, i64),
}

impl HistoryRead {
    // The same permit covers the DB read and serialization for all five
    // endpoints. Keep the matrix CORS exception for authenticated reads.
    pub(super) async fn run(self, (State(app), headers): SiteRequest) -> Response {
        let viewer = ViewerUser::from_headers(&app, &headers);
        let permitted = match &self {
            Self::Chart(id, _) => can_read_node(&app, viewer.as_ref(), *id),
            _ => viewer.is_some() || app.public_page(),
        };
        if !permitted {
            return login_required();
        }
        let cors = viewer.is_none() || matches!(self, Self::Matrix(_));
        let _permit = match HISTORY_GATE.try_acquire() {
            Ok(permit) => permit,
            Err(_) => {
                let msg = match self {
                    Self::Checks => "查询状态的请求太多，稍后再试",
                    _ => "查询历史的请求太多，稍后再试",
                };
                return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, msg));
            }
        };
        let at = Utc::now().timestamp();
        let result = app.db_task(move |db| self.read(db, at, viewer.as_ref().map(|v| &v.0))).await;
        let response = result.unwrap_or_else(fail);
        match cors {
            true => with_public_cors(response),
            false => response,
        }
    }

    fn read(self, db: &db::Db, at: i64, scope: Option<&SessionMeta>) -> anyhow::Result<Response> {
        use super::reply;
        // An empty allowlist is not the same as public access.
        let probe_scope = || -> anyhow::Result<_> {
            let full = scope.is_some_and(|meta| meta.role == "admin");
            let ids = scope.filter(|_| !full).map(|meta| db.visible_node_ids(meta)).transpose()?;
            Ok((full, ids))
        };
        let response = match self {
            Self::Chart(node, window) => reply::json(window.history(db, node, at)),
            Self::Checks => reply::field("checks", db.public_push_checks(at, scope.is_some(), scope)),
            Self::Heartbeat(id, hours) => match db.push_check_history(id, hours, at, scope)? {
                Some(payload) => Json(payload).into_response(),
                None => answer(StatusCode::NOT_FOUND, "被动心跳监控不存在"),
            },
            Self::Matrix(hours) => {
                let (full, ids) = probe_scope()?;
                let duration = hours.clamp(1, db.retention_days() * 24);
                reply::json(db.latency_matrix_filtered(duration, full, at, ids.as_ref()))
            }
            Self::Focus(limit) => {
                let (full, ids) = probe_scope()?;
                reply::json(db.focus_probes(full, limit, ids.as_ref()))
            }
        };
        Ok(response)
    }
}

fn login_required() -> Response {
    with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"))
}

const FX_LIVE_TTL_SECS: i64 = 12 * 3_600;
const FX_FALLBACK_TTL_SECS: i64 = 600;
const FX_PAIRS: [(&str, f64); 6] = [
    ("USD", 1.0),
    ("CNY", 7.25),
    ("EUR", 0.92),
    ("HKD", 7.78),
    ("JPY", 154.0),
    ("GBP", 0.79),
];

type ExchangeRates = HashMap<String, f64>;

fn parse_fx_rates(node: Option<&Value>) -> Option<ExchangeRates> {
    let published = node?.as_object()?;
    FX_PAIRS.iter().map(|&(currency, _)| {
        let amount = published.get(currency)?.as_f64()?;
        (amount.is_finite() && amount > 0.0).then(|| (currency.to_owned(), amount))
    }).collect()
}

// Store the encoded response, not a map to clone and serialize on every request.
#[derive(Default, Clone)]
pub struct RateBook {
    deadline: i64,
    body: Bytes,
}

impl RateBook {
    fn fresh(&self, now: i64) -> bool {
        now < self.deadline
    }

    fn restore(db: &db::Db, now: i64) -> Option<Self> {
        let saved: Value = serde_json::from_str(&db.get("fx_rates_json")?).ok()?;
        let at = saved["updated_at"].as_i64().unwrap_or(0);
        let expires = at.saturating_add(FX_LIVE_TTL_SECS);
        (now < expires).then_some(())?;
        let source = saved["source"].as_str().unwrap_or("live");
        let rates = parse_fx_rates(saved.get("rates"))?;
        Some(Self { deadline: expires, body: Self::encode(at, source, rates).into() })
    }

    fn encode(at: i64, source: &str, rates: ExchangeRates) -> String {
        json!({ "base": "USD", "updated_at": at, "source": source, "rates": rates }).to_string()
    }

    async fn load(app: &App) -> Self {
        let now = Utc::now().timestamp();
        if let Some(saved) = Self::restore(&app.db, now) {
            return saved;
        }
        let (ttl, payload) = match fetch_upstream_fx(app).await {
            Some(rates) => {
                let text = Self::encode(now, "live", rates);
                let _ = app.db.set("fx_rates_json", &text);
                (FX_LIVE_TTL_SECS, text)
            }
            None => {
                let defaults = FX_PAIRS.into_iter().map(|(code, value)| (code.to_owned(), value)).collect();
                (FX_FALLBACK_TTL_SECS, Self::encode(now, "fallback", defaults))
            }
        };
        Self { deadline: now.saturating_add(ttl), body: payload.into() }
    }

    async fn snapshot(app: &App) -> Bytes {
        app.cache.rates.current(Self::fresh, Self::load(app)).await.body
    }
}

async fn fetch_upstream_fx(app: &App) -> Option<HashMap<String, f64>> {
    if cfg!(test) {
        return None;
    }
    const MAX_BODY: usize = 64 * 1024;
    let resp = app
        .http
        .get("https://open.er-api.com/v6/latest/USD")
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    let advertised = resp.content_length().unwrap_or_default();
    (resp.status().is_success() && advertised <= MAX_BODY as u64).then_some(())?;
    let parsed: Value = crate::egress::bounded_json(resp, MAX_BODY, "FX response too large").await.ok()?;
    parse_fx_rates(parsed.get("rates"))
}

pub async fn fx_rates((State(app), headers): SiteRequest) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return login_required();
    }
    let body = RateBook::snapshot(&app).await;
    with_public_cors(([(header::CONTENT_TYPE, "application/json")], body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fx_snapshot_expires_on_schedule_and_never_persists_fallback() -> anyhow::Result<()> {
        let app = App::for_test(db::Db::memory());
        let first = RateBook::snapshot(&app).await;
        let fallback: Value = serde_json::from_slice(&first)?;
        assert_eq!(fallback["source"], "fallback");
        assert_eq!(first.as_ptr(), RateBook::snapshot(&app).await.as_ptr());
        assert!(app.db.get("fx_rates_json").is_none());
        let at = Utc::now().timestamp();
        let saved = json!({"updated_at": at, "source": "live", "rates": fallback["rates"]});
        app.db.set("fx_rates_json", &saved.to_string())?;
        assert!(RateBook::restore(&app.db, at + FX_LIVE_TTL_SECS).is_none());
        app.cache.rates.0.lock().await.deadline = 0;
        let restored: Value = serde_json::from_slice(&RateBook::snapshot(&app).await)?;
        assert_eq!(restored["base"], "USD");
        assert_eq!(restored["source"], "live");
        assert_eq!(restored["rates"], saved["rates"]);
        Ok(())
    }

    #[test]
    fn metrics_preserve_admin_order_and_public_hardware_filter() {
        let required: Vec<_> = report_contract()
            .filter_map(|(name, required)| required.then_some(name))
            .collect();
        assert_eq!(required, [
            "cpu", "disk_total", "disk_used", "load", "mem_total", "mem_used", "net_rx",
            "net_tx", "procs", "swap_total", "swap_used", "tcp", "udp", "uptime",
        ]);
        let report = serde_json::from_value(json!({
            "iface": "eth1", "containers_running": 2, "ssh_status": "file"
        })).unwrap();
        let traffic = Traffic { total_rx: 1, total_tx: 2, month_rx: 3, month_tx: 4, ..Traffic::default() };
        let render = |full, strip_hardware| {
            serde_json::to_string(&MetricsView { report: &report, traffic: &traffic, full, strip_hardware }).unwrap()
        };
        assert_eq!(render(true, false),
            r#"{"containers_running":2,"iface":"eth1","month_rx":3,"month_tx":4,"ssh_status":"file","total_rx":1,"total_tx":2}"#);
        assert_eq!(render(false, false),
            r#"{"containers_running":2,"month_rx":3,"month_tx":4,"total_rx":1,"total_tx":2}"#);
        assert_eq!(render(false, true), r#"{"month_rx":3,"month_tx":4,"total_rx":1,"total_tx":2}"#);
    }

    #[test]
    fn deltas_separate_live_counters_from_private_metadata() -> anyhow::Result<()> {
        let report = serde_json::from_value(json!({
            "load": [0, 1, 2], "cpu": 42, "disk_total": 200, "swap_used": 3,
            "temp": 61, "iface": "eth0", "ssh_status": "file", "containers_running": 9
        }))?;
        let traffic = Traffic::default();
        for (full, strip_hardware) in [(true, false), (false, false), (false, true)] {
            let view = MetricsView { report: &report, traffic: &traffic, full, strip_hardware };
            let delta = serde_json::to_value(view.changes())?;
            assert_eq!(delta, json!({"cpu":42, "swap_used":3, "temp":61}));
            let meta = serde_json::to_value(view.metadata())?;
            assert_eq!(meta["load"], json!([0, 1, 2]));
            assert_eq!(meta["ssh_status"].as_str(), full.then_some("file"));
            assert_eq!(meta["iface"].as_str(), full.then_some("eth0"));
            assert_eq!(meta["containers_running"].as_i64(), (!strip_hardware).then_some(9));
            for key in ["cpu", "swap_used", "temp", "disk_total", "total_tx"] {
                assert!(meta.get(key).is_none(), "{key}");
            }
        }
        Ok(())
    }

    #[test]
    fn address_preview_ignores_only_the_current_family_pin() {
        let mut node = Node {
            ipv4: "10.0.0.1".into(), ipv6: "fd00::1".into(),
            ipv4_pin: "192.0.2.1".into(), ipv6_pin: "2001:db8::1".into(),
            ..Node::default()
        };
        let (selected, v4, v6) = node_addresses(&node);
        assert_eq!((selected[0].address, selected[1].address), ("192.0.2.1", "2001:db8::1"));
        assert_eq!((v4, v6), ("", ""));
        node.ipv6_pin.clear();
        assert_eq!(node_addresses(&node).1, "10.0.0.1");
        node.ip_other = "192.0.2.2".into();
        assert_eq!(node_addresses(&node).1, "192.0.2.2");
        node.ipv4.clear();
        assert_eq!(node_addresses(&node).1, "");
    }

    #[test]
    fn summary_hits_share_maps_until_their_independent_deadlines() {
        let app = App::for_test(db::Db::memory());
        let now = Utc::now();
        let zone = app.db.hub_zone();
        let sla = |seconds| cached_sla(&app, now + chrono::Duration::seconds(seconds), &zone);
        let diag = |seconds| cached_diag(&app, now.timestamp() + seconds);
        let (first_sla, first_diag) = (sla(0), diag(0));
        assert!(Arc::ptr_eq(&first_diag, &diag(14)));
        assert!(!Arc::ptr_eq(&first_diag, &diag(15)));
        assert!(Arc::ptr_eq(&first_sla, &sla(59)));
        assert!(!Arc::ptr_eq(&first_sla, &sla(60)));
        let (uptime, probes) = (sla(61), diag(61));
        invalidate_snapshot(&app);
        assert!(!Arc::ptr_eq(&uptime, &sla(61)));
        assert!(!Arc::ptr_eq(&probes, &diag(61)));
    }
}
