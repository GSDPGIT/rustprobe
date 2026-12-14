//! Public & authenticated read views, snapshot caching, history queries, and FX rates.

use std::{
    collections::{HashMap, HashSet},
    io::Write,
    net::IpAddr,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, RwLockReadGuard, RwLockWriteGuard, TryLockError},
};

use axum::{
    body::Bytes,
    extract::{ws::Utf8Bytes, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Value};

use super::{
    guard::{accepts, answer, can_read_node, fail, lock_sync, with_public_cors, ViewerUser, HISTORY_GATE},
    live_ws::DeltaSnapshot,
};
use crate::{
    agent_ws::{self, Agent},
    db::{self, Node, SessionMeta, Traffic},
    calendar_zone::Zone,
    App, Shared,
};

// Keep the injected names shared with the agent contract while dispatching
// their values directly in the same pass as the report fields.
const TOTAL_RX: &str = agent_ws::INJECTED[0];
const TOTAL_TX: &str = agent_ws::INJECTED[1];
const MONTH_RX: &str = agent_ws::INJECTED[2];
const MONTH_TX: &str = agent_ws::INJECTED[3];

pub(crate) const PUBLIC_METRICS: [&str; 38] = [
    "containers", "containers_running", "containers_total", "cpu", "cpu_iowait", "cpu_steal",
    "disk_read", "disk_total", "disk_used", "disk_write", "disks", "gpus", "load", "mem_cached",
    "mem_total", "mem_used", MONTH_RX, MONTH_TX, "net_rx", "net_tx", "oom_kills", "procs",
    "pve", "routes", "services", "smart", "ssh_failed", "swap_total", "swap_used", "tcp", "temp",
    TOTAL_RX, TOTAL_TX, "udp", "unlocks", "ups", "uptime", "zfs",
];

pub(crate) const SNAPSHOT_TTL_MS: i64 = 1_900;
pub(crate) static SNAPSHOT_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub struct SlaCache {
    pub(crate) at_sec: i64,
    pub(crate) by_node: Arc<HashMap<i64, db::NodeSla>>,
    pub(crate) diag_at_sec: i64,
    pub(crate) diag_by_node: Arc<HashMap<i64, db::ProbeDiagSummary>>,
}

#[derive(Clone, Default)]
pub struct Frame {
    pub(crate) at: i64,
    pub(crate) json: Utf8Bytes,
    pub(crate) gzip: Option<Bytes>,
    pub(crate) delta: Option<Arc<DeltaSnapshot>>,
}

impl Frame {
    pub(super) fn fresh(&self, now_ms: i64) -> bool {
        (0..SNAPSHOT_TTL_MS).contains(&now_ms.saturating_sub(self.at))
    }

    fn ready(&self, now_ms: i64, gzip: bool) -> bool {
        self.fresh(now_ms) && (!gzip || self.gzip.is_some())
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

impl Serialize for MetricsView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        macro_rules! emit_opt {
            ($m:expr, $k:expr, $v:expr) => {
                if let Some(val) = $v { $m.serialize_entry($k, val)?; }
            };
        }

        let mut map = serializer.serialize_map(None)?;
        for &key in &PUBLIC_METRICS {
            match key {
                "containers" | "containers_running" | "containers_total" | "disks" |
                "gpus" | "pve" | "smart" | "ups" | "zfs" if self.strip_hardware => continue,
                TOTAL_RX => map.serialize_entry(key, &self.traffic.total_rx)?,
                TOTAL_TX => map.serialize_entry(key, &self.traffic.total_tx)?,
                MONTH_RX => map.serialize_entry(key, &self.traffic.month_rx)?,
                MONTH_TX => map.serialize_entry(key, &self.traffic.month_tx)?,
                // Preserve the wire order of the admin-only fields, including
                // reports where the adjacent public field is absent.
                "load" => {
                    if self.full { emit_opt!(map, "iface", self.report.iface()); }
                    emit_opt!(map, key, self.report.load());
                }
                "disks" => emit_opt!(map, key, self.report.disks()),
                "containers" => emit_opt!(map, key, self.report.containers()),
                "gpus" => emit_opt!(map, key, self.report.gpus()),
                "pve" => emit_opt!(map, key, self.report.pve()),
                "routes" => emit_opt!(map, key, self.report.routes()),
                "services" => emit_opt!(map, key, self.report.services()),
                "smart" => emit_opt!(map, key, self.report.smart()),
                "unlocks" => emit_opt!(map, key, self.report.unlocks()),
                "ups" => emit_opt!(map, key, self.report.ups()),
                "zfs" => emit_opt!(map, key, self.report.zfs()),
                "ssh_failed" => {
                    emit_opt!(map, key, self.report.figure(key));
                    if self.full { emit_opt!(map, "ssh_status", self.report.ssh_status()); }
                }
                _ => emit_opt!(map, key, self.report.figure(key)),
            }
        }
        map.end()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Audience {
    Admin,
    Public,
    Compact,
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
    pub(super) online: bool,
    pub(super) last_seen: i64,
    pub(super) last_seen_ago: Option<i64>,
    pub(super) metrics: Option<MetricsView<'a>>,
    pub(super) traffic: &'a Traffic,
    pub(super) month_used: i64,
}

impl<'a> NodeView<'a> {
    pub(super) fn id(&self) -> i64 {
        self.node.id
    }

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
        field!(country, if node.country_pin.is_empty() { &node.country } else { &node.country_pin });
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
        field!(live last_seen, self.last_seen);
        field!(live last_seen_ago, self.last_seen_ago);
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
        field!(online, self.online);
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
        let last_seen = agent.map(|a| a.last_seen).filter(|ts| *ts > 0).unwrap_or(node.last_seen);
        let online = agent.is_some();
        let net_diag = crate::netdiag::diagnose_node(
            online,
            last_seen,
            node.down_since,
            node.mute_until,
            now.timestamp(),
            diag,
        );
        let (addresses, ipv4_auto, ipv6_auto) = if full { node_addresses(node) } else { Default::default() };
        let expires_in = node
            .expires_at
            .as_deref()
            .filter(|_| !strip_hardware)
            .and_then(|raw| raw.parse::<NaiveDate>().ok())
            .map(|exp| (exp - Zone::billing(&node.billing_timezone, hub_zone).date(now)).num_days());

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
            online,
            last_seen,
            last_seen_ago: (last_seen > 0).then(|| (now.timestamp() - last_seen).max(0)),
            metrics: report.map(|report| MetricsView { report, traffic, full, strip_hardware }),
            traffic,
            month_used: traffic.month_used(&node.traffic_mode),
        }
    }
}

pub(super) struct FleetExport {
    pub nodes: Vec<Box<RawValue>>,
    pub online: usize,
    pub sla: Option<f64>,
}

// Release the agent lock before any matrix query or network write. Keep
// serialized rows instead of building and cloning a JSON tree per node.
pub(super) fn export_fleet<'a>(
    app: &App,
    now: DateTime<Utc>,
    selected: impl Iterator<Item = &'a Node>,
    show_hardware: bool,
) -> FleetExport {
    let audience = if show_hardware { Audience::Public } else { Audience::Compact };
    let readings = FleetReadings::load(app, now, false);
    let agents = app.agents();
    let mut nodes = Vec::with_capacity(selected.size_hint().0);
    let mut online = 0;
    let mut total = 0.0;
    let mut samples = 0_usize;
    for node in selected {
        let view = readings.project(node, agents.get(&node.id), audience);
        online += usize::from(view.online);
        if let Some(value) = view.sla_30d {
            total += value;
            samples += 1;
        }
        if let Ok(row) = serde_json::value::to_raw_value(&view) {
            nodes.push(row);
        }
    }
    let sla = (samples > 0).then(|| (total * 100.0 / samples as f64).round() / 100.0);
    FleetExport { nodes, online, sla }
}

// Readers keep an immutable map across serialization without holding the
// cache lock or copying the entire fleet for each audience.
fn cached_summary<T>(
    app: &App,
    rebuild: &Mutex<()>,
    hit: impl Fn(&SlaCache) -> Option<Arc<T>>,
    load: impl FnOnce() -> T,
    publish: impl FnOnce(&mut SlaCache, Arc<T>),
) -> Arc<T> {
    let lookup = || app.sla_cache.read().ok().and_then(|cache| hit(&cache));
    if let Some(data) = lookup() {
        return data;
    }
    let _guard = lock_sync(rebuild);
    if let Some(data) = lookup() {
        return data;
    }
    let fresh = Arc::new(load());
    if let Ok(mut cache) = app.sla_cache.write() {
        publish(&mut cache, fresh.clone());
    }
    fresh
}

pub(crate) fn cached_sla(app: &App, now: DateTime<Utc>, hub_zone: &Zone) -> Arc<HashMap<i64, db::NodeSla>> {
    static REBUILD_LOCK: Mutex<()> = Mutex::new(());
    let now_sec = now.timestamp();
    cached_summary(
        app,
        &REBUILD_LOCK,
        |cache| (cache.at_sec != 0 && (0..60).contains(&(now_sec - cache.at_sec))).then(|| cache.by_node.clone()),
        || app.db.sla_summary(now, hub_zone).unwrap_or_default(),
        |cache, data| {
            cache.at_sec = now_sec;
            cache.by_node = data;
        },
    )
}

fn cached_diag(app: &App, now_sec: i64) -> Arc<HashMap<i64, db::ProbeDiagSummary>> {
    static DIAG_LOCK: Mutex<()> = Mutex::new(());
    cached_summary(
        app,
        &DIAG_LOCK,
        |cache| (cache.diag_at_sec != 0 && (0..15).contains(&(now_sec - cache.diag_at_sec))).then(|| cache.diag_by_node.clone()),
        || app.db.probe_diag_summary(now_sec).unwrap_or_default(),
        |cache, data| {
            cache.diag_at_sec = now_sec;
            cache.diag_by_node = data;
        },
    )
}

fn render_filtered_views<T>(
    app: &App,
    full: bool,
    keep: impl Fn(&Node) -> bool,
    visit: impl FnOnce(&[NodeView<'_>]) -> T,
) -> anyhow::Result<T> {
    let nodes = app.db.nodes()?;
    let audience = if full { Audience::Admin } else { Audience::Public };
    let readings = FleetReadings::load(app, Utc::now(), true);
    let agents = app.agents();
    let views: Vec<_> = nodes
        .iter()
        .filter(|node| keep(node))
        .map(|node| readings.project(node, agents.get(&node.id), audience))
        .collect();
    Ok(visit(&views))
}

pub(crate) fn with_visible_nodes<T>(
    app: &App,
    full: bool,
    visit: impl FnOnce(&[NodeView<'_>]) -> T,
) -> anyhow::Result<T> {
    render_filtered_views(app, full, |n| full || n.public, visit)
}

pub(crate) fn with_scoped_nodes<T>(
    app: &App,
    meta: &SessionMeta,
    visit: impl FnOnce(&[NodeView<'_>]) -> T,
) -> anyhow::Result<T> {
    render_filtered_views(app, false, |n| meta.allows_group(&n.group), visit)
}

fn snapshot_lock<G>(
    attempt: std::sync::TryLockResult<G>,
    acquire: impl FnOnce() -> std::sync::LockResult<G>,
) -> G {
    match attempt {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(err)) => err.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let wait = || acquire().unwrap_or_else(|e| e.into_inner());
            match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(wait),
                _ => wait(),
            }
        }
    }
}

pub(crate) fn read_snapshot(app: &App) -> RwLockReadGuard<'_, [Frame; 2]> {
    snapshot_lock(app.snapshot.try_read(), || app.snapshot.read())
}

pub(crate) fn write_snapshot(app: &App) -> RwLockWriteGuard<'_, [Frame; 2]> {
    snapshot_lock(app.snapshot.try_write(), || app.snapshot.write())
}

pub(crate) fn invalidate_snapshot(app: &App) {
    SNAPSHOT_GEN.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut scoped) = app.scoped_frames.write() {
        scoped.clear();
    }
    for slot in write_snapshot(app).iter_mut() {
        slot.at = 0;
        slot.delta = None;
    }
    if let Ok(mut sla) = app.sla_cache.write() {
        sla.at_sec = 0;
        sla.diag_at_sec = 0;
    }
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

pub(super) fn gzip_bytes(raw: &[u8]) -> Option<Bytes> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(raw).ok()?;
    enc.finish().ok().map(Into::into)
}

fn encode_snapshot(admin: bool, nodes: &[NodeView<'_>]) -> Utf8Bytes {
    #[derive(Serialize)]
    struct Envelope<'a, 'b> {
        admin: bool,
        nodes: &'a [NodeView<'b>],
    }
    serde_json::to_string(&Envelope { admin, nodes }).unwrap_or_default().into()
}

pub(crate) fn scoped_snapshot(app: &App, meta: &SessionMeta, want_gzip: bool) -> Frame {
    let cache_key = scoped_cache_key(meta);
    let now_ms = Utc::now().timestamp_millis();

    {
        let map = app.scoped_frames.read().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = map.get(&cache_key).filter(|f| f.ready(now_ms, want_gzip)) {
            return hit.clone();
        }
    }

    let mut map = app.scoped_frames.write().unwrap_or_else(|e| e.into_inner());
    if map.len() >= 64 && !map.contains_key(&cache_key) {
        map.retain(|_, f| f.fresh(now_ms));
        if map.len() >= 64 {
            map.clear();
        }
    }
    let slot = map.entry(cache_key).or_default();
    if !slot.fresh(now_ms) || slot.json.is_empty() {
        let json = with_scoped_nodes(app, meta, |views| encode_snapshot(false, views))
            .unwrap_or_else(|_| encode_snapshot(false, &[]));
        *slot = Frame { at: now_ms, json, ..Frame::default() };
    }
    if want_gzip && slot.gzip.is_none() {
        slot.gzip = gzip_bytes(slot.json.as_bytes());
    }
    slot.clone()
}

fn ensure_fresh_frame<T>(app: &App, full: bool, want_gzip: bool, project: impl FnOnce(&Frame) -> T) -> T {
    static BUILD_LOCKS: [Mutex<()>; 2] = [Mutex::new(()), Mutex::new(())];
    let idx = usize::from(full);
    let now_ms = Utc::now().timestamp_millis();
    {
        let cache = read_snapshot(app);
        let frame = &cache[idx];
        if frame.ready(now_ms, want_gzip) {
            return project(frame);
        }
    }
    let _build_guard = lock_sync(&BUILD_LOCKS[idx]);
    let mut retried = false;
    loop {
        let gen_mark = SNAPSHOT_GEN.load(Ordering::Acquire);
        let now_ms = Utc::now().timestamp_millis();
        let reuse_json = {
            let cache = read_snapshot(app);
            let frame = &cache[idx];
            if frame.ready(now_ms, want_gzip) {
                return project(frame);
            }
            frame.fresh(now_ms).then(|| frame.json.clone())
        };
        let rebuilt = reuse_json.is_none();
        let json = reuse_json.unwrap_or_else(|| {
            with_visible_nodes(app, full, |views| encode_snapshot(full, views))
                .unwrap_or_else(|_| encode_snapshot(full, &[]))
        });
        let gzip = if want_gzip { gzip_bytes(json.as_bytes()) } else { None };
        let mut cache = write_snapshot(app);
        if SNAPSHOT_GEN.load(Ordering::Acquire) == gen_mark {
            let slot = &mut cache[idx];
            if rebuilt {
                slot.at = now_ms;
                slot.json = json;
                slot.gzip = gzip;
            } else if gzip.is_some() {
                slot.gzip = gzip;
            }
            return project(slot);
        }
        // Retry once after invalidation. A second race can serve the caller
        // directly but must not publish the superseded frame.
        drop(cache);
        if retried {
            return project(&Frame { json, gzip, ..Frame::default() });
        }
        retried = true;
    }
}

pub(crate) fn live_snapshot(app: &App, full: bool) -> Utf8Bytes {
    ensure_fresh_frame(app, full, false, |f| f.json.clone())
}

pub(crate) fn live_gzip_for(app: &App, full: bool) -> Bytes {
    ensure_fresh_frame(app, full, true, |f| f.gzip.clone().unwrap_or_default())
}

pub async fn me(State(app): State<Shared>, headers: HeaderMap) -> Response {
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

pub async fn nodes(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(ViewerUser(meta)) = ViewerUser::from_headers(&app, &headers) {
        let json = if meta.role == "admin" {
            live_snapshot(&app, true)
        } else {
            scoped_snapshot(&app, &meta, false).json
        };
        return (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store, no-transform"),
            ],
            Bytes::from(json),
        )
            .into_response();
    }
    if !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    if accepts(&headers, "gzip") {
        return with_public_cors((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CONTENT_ENCODING, "gzip"),
                (header::VARY, "accept-encoding"),
            ],
            live_gzip_for(&app, false),
        ));
    }
    with_public_cors((
        [(header::CONTENT_TYPE, "application/json")],
        Bytes::from(live_snapshot(&app, false)),
    ))
}

#[derive(Deserialize)]
pub struct Window {
    #[serde(default = "default_history_hours")]
    hours: i64,
    points: Option<i64>,
    series: Option<String>,
}

fn default_history_hours() -> i64 {
    6
}

fn compute_span(hours: i64, points: Option<i64>, now: i64) -> db::Span {
    const MAX_SAMPLES: i64 = 1_440;
    let budget = points.unwrap_or(MAX_SAMPLES).clamp(60, MAX_SAMPLES);
    let hourly = hours > db::DETAIL_DAYS * 24;
    let unit = if hourly { 3_600 } else { 60 };
    let total_units = hours * 3_600 / unit;
    let step = unit * ((total_units + budget - 1) / budget).max(1);
    db::Span {
        since: (now - hours * 3_600).div_euclid(step) * step,
        step,
        hourly,
    }
}

// Keep the permit through serialization. Large histories should neither block
// the async worker nor be converted into a second tree of JSON values.
async fn history_query(
    public_cors: bool,
    query: impl FnOnce(i64) -> anyhow::Result<Value> + Send + 'static,
) -> Response {
    let Ok(_permit) = HISTORY_GATE.try_acquire() else {
        return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, "查询历史的请求太多，稍后再试"));
    };
    let now = Utc::now().timestamp();
    let task = tokio::task::spawn_blocking(move || query(now).map(|data| Json(data).into_response()));
    let resp = match task.await {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => fail(err),
        Err(err) => fail(err),
    };
    if public_cors { with_public_cors(resp) } else { resp }
}

pub async fn metrics(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(window): Query<Window>,
) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if !can_read_node(&app, viewer.as_ref(), id) {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    history_query(viewer.is_none(), move |now| {
        let hours = window.hours.clamp(1, app.db.retention_days() * 24);
        let span = compute_span(hours, window.points, now);
        let include_metrics = window.series.as_deref().is_none_or(|s| s == "metrics");
        let include_ping = window.series.as_deref().is_none_or(|s| s == "ping");
        let (probes, probe_meta) = if include_ping {
            (
                app.db.ping_task_names(id).unwrap_or_else(|_| json!({})),
                app.db.ping_task_meta(id).unwrap_or_else(|_| json!({})),
            )
        } else {
            (json!({}), json!({}))
        };
        let metrics = if include_metrics { app.db.metrics(id, span)? } else { Vec::new() };
        let (ping, loss) = if include_ping {
            app.db.ping_records(id, span)?
        } else {
            (Vec::new(), json!({}))
        };
        Ok(Value::Object([
            ("metrics".into(), Value::Array(metrics)),
            ("ping".into(), Value::Array(ping)),
            ("probes".into(), probes),
            ("probe_meta".into(), probe_meta),
            ("loss".into(), loss),
            ("step".into(), span.step.into()),
        ].into_iter().collect()))
    })
    .await
}

#[derive(Deserialize)]
pub struct MatrixWindow {
    #[serde(default = "default_matrix_hours")]
    hours: i64,
}

fn default_matrix_hours() -> i64 {
    24
}

pub async fn latency_matrix(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(window): Query<MatrixWindow>,
) -> Response {
    probe_response(app, headers, ProbeQuery::Matrix(window.hours)).await
}

#[derive(Deserialize)]
pub struct FocusProbesQuery {
    #[serde(default = "default_focus_limit")]
    limit: usize,
}

fn default_focus_limit() -> usize {
    24
}

pub async fn focus_probes(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<FocusProbesQuery>,
) -> Response {
    probe_response(app, headers, ProbeQuery::Focus(query.limit)).await
}

enum ProbeQuery {
    Matrix(i64),
    Focus(usize),
}

async fn probe_response(app: Shared, headers: HeaderMap, query: ProbeQuery) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    // The matrix has always sent CORS headers, including authenticated reads.
    let public_cors = viewer.is_none() || matches!(query, ProbeQuery::Matrix(_));
    history_query(public_cors, move |now| {
        // Some(empty) must stay distinct from None (public-only).
        let (full, allowed): (bool, Option<HashSet<i64>>) = match viewer {
            Some(ViewerUser(meta)) if meta.role == "admin" => (true, None),
            Some(ViewerUser(meta)) => {
                let ids = app.db.nodes()?.into_iter()
                    .filter(|node| meta.allows_group(&node.group))
                    .map(|node| node.id)
                    .collect();
                (false, Some(ids))
            }
            None => (false, None),
        };
        match query {
            ProbeQuery::Matrix(hours) => {
                let hours = hours.clamp(1, app.db.retention_days() * 24);
                app.db.latency_matrix_filtered(hours, full, now, allowed.as_ref())
            }
            ProbeQuery::Focus(limit) => app.db.focus_probes(full, limit.clamp(12, 60), allowed.as_ref()),
        }
    })
    .await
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

impl crate::FxRatesCache {
    fn payload(&self) -> Value {
        json!({
            "base": "USD",
            "updated_at": self.fetched_at,
            "source": self.source,
            "rates": self.rates,
        })
    }

    fn recent(&self, now: i64) -> bool {
        let fresh = match self.source.as_str() {
            "live" => now.saturating_sub(self.fetched_at) < FX_LIVE_TTL_SECS,
            _ => now < self.next_retry_at,
        };
        fresh && !self.rates.is_empty()
    }

    fn load(app: &App, now: i64) -> Option<Self> {
        let saved: Value = serde_json::from_str(&app.db.get("fx_rates_json")?).ok()?;
        let fetched_at = saved["updated_at"].as_i64().unwrap_or(0);
        if now.saturating_sub(fetched_at) >= FX_LIVE_TTL_SECS {
            return None;
        }
        Some(Self {
            fetched_at,
            next_retry_at: fetched_at.saturating_add(FX_LIVE_TTL_SECS),
            source: saved["source"].as_str().unwrap_or("live").to_owned(),
            rates: parse_fx_rates(saved.get("rates"))?,
        })
    }

    fn publish(self, app: &App, persist: bool) -> Response {
        let data = self.payload();
        if persist {
            let _ = app.db.set("fx_rates_json", &data.to_string());
        }
        *db::lock(&app.fx_rates) = self;
        with_public_cors(Json(data))
    }
}

async fn fetch_upstream_fx(app: &App) -> Option<HashMap<String, f64>> {
    if cfg!(test) {
        return None;
    }
    const MAX_BODY: usize = 64 * 1024;
    let mut resp = app
        .http
        .get("https://open.er-api.com/v6/latest/USD")
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp.content_length().is_some_and(|n| n as usize > MAX_BODY) {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > MAX_BODY {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    let parsed: Value = serde_json::from_slice(&buf).ok()?;
    parse_fx_rates(parsed.get("rates"))
}

pub async fn fx_rates(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let cached = || {
        let cache = db::lock(&app.fx_rates);
        cache.recent(Utc::now().timestamp()).then(|| with_public_cors(Json(cache.payload())))
    };
    if let Some(response) = cached() {
        return response;
    }
    let _singleflight = app.fx_fetch_lock.lock().await;
    if let Some(response) = cached() {
        return response;
    }
    let now = Utc::now().timestamp();
    if let Some(saved) = crate::FxRatesCache::load(&app, now) {
        return saved.publish(&app, false);
    }
    let (source, rates, ttl) = match fetch_upstream_fx(&app).await {
        Some(values) => ("live", values, FX_LIVE_TTL_SECS),
        None => {
            let fallback = FX_PAIRS.into_iter().map(|(name, rate)| (name.to_owned(), rate)).collect();
            ("fallback", fallback, FX_FALLBACK_TTL_SECS)
        }
    };
    crate::FxRatesCache {
        fetched_at: now,
        next_retry_at: now.saturating_add(ttl),
        source: source.into(),
        rates,
    }.publish(&app, source == "live")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_preserve_admin_order_and_public_hardware_filter() {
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
        let app = App::for_test(db::Db::open(":memory:").unwrap());
        let now = Utc::now();
        let zone = app.db.hub_zone();
        let sla = |seconds| cached_sla(&app, now + chrono::Duration::seconds(seconds), &zone);
        let diag = |seconds| cached_diag(&app, now.timestamp() + seconds);
        let (first_sla, first_diag) = (sla(0), diag(0));
        assert!(Arc::ptr_eq(&first_diag, &diag(14)));
        assert!(!Arc::ptr_eq(&first_diag, &diag(15)));
        assert!(Arc::ptr_eq(&first_sla, &sla(59)));
        assert!(!Arc::ptr_eq(&first_sla, &sla(60)));
    }
}
