//! Public & authenticated read views, snapshot caching, history queries, and FX rates.

use crate::api::endpoint::*;
use std::{
    collections::HashMap,
    io::Write,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use chrono::DateTime;

use super::{
    guard::{accepts, answer, can_read_node, fail, with_public_cors, ViewerUser, HISTORY_GATE},
    live_ws::{DeltaSnapshot, SnapshotKey},
};
use crate::agent_ws::{self, Captured};
use crate::db::{self, Node, SessionMeta, Traffic};
use crate::calendar_zone::Zone;

pub(crate) const SNAPSHOT_TTL_MS: i64 = 1_900;
// Cache entries and the generation used to publish them belong to one
// running Hub. An invalidation never forces a rebuild in another instance.
#[derive(core::default::Default)]
pub struct ViewCache {
    pub(super) pulse: super::live_ws::Pulse,
    generation: AtomicU64,
    frames: RwLock<[Frame; 2]>,
    pub(super) scoped: RwLock<HashMap<String, Frame>>,
    pub(super) builders: [Mutex<()>; 2],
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

#[derive(core::default::Default)]
struct Summary<T> {
    latest: RwLock<Option<SummaryRows<T>>>,
    rebuild: Mutex<()>,
}

struct SummaryRows<T> {
    sampled: i64,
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

    pub(super) fn ready(&self, now_ms: i64, gzip: bool) -> bool {
        self.fresh(now_ms) && !self.json.is_empty() && (!gzip || self.gzip.is_some())
    }

    // Compression is a derivative of an existing frame, not a new TTL.
    pub(super) fn render(&self, at: i64, compress: bool, build: impl FnOnce() -> Utf8Bytes) -> Self {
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

#[derive(Clone, Copy)]
pub(super) struct MetricsView<'a> {
    pub(super) report: &'a agent_ws::Report,
    usage: &'a Traffic,
    audience: Audience,
    part: Part,
}

impl<'a> MetricsView<'a> {
    fn snapshot(report: &'a agent_ws::Report, usage: &'a Traffic, audience: Audience) -> Self {
        Self { report, usage, audience, part: Part::Snapshot }
    }

    pub(super) fn changes(self) -> Self { Self { part: Part::Changes, ..self } }
    pub(super) fn metadata(self) -> Self { Self { part: Part::Metadata, ..self } }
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
    Operator,
    Traffic,
}

#[derive(Clone, Copy, PartialEq)]
enum Part { Snapshot, Changes, Metadata }

macro_rules! metric_projection {
    ($($kind:ident: $($key:ident),+;)+) => {
        pub(crate) fn report_contract() -> impl Iterator<Item = (&'static str, bool)> {
            use Source::*;
            const FIELDS: &[(&str, Source)] = &[$($((stringify!($key), $kind),)+)+];
            FIELDS.iter().filter_map(|&(key, group)| match group {
                Operator | Traffic => None,
                _ => Some((key, matches!(group, Fast | Required | Capacity))),
            })
        }

        impl serde::Serialize for MetricsView<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let part = self.part;
                let mut out = serializer.serialize_map(None)?;
                $(metric_projection!(@write self, out, part, $kind: $($key),+);)+
                out.end()
            }
        }
    };
    (@write $v:ident, $out:ident, $part:ident, Traffic: $($key:ident),+) => {
        if $part == Part::Snapshot {
            $($out.serialize_entry(stringify!($key), &$v.usage.$key)?;)+
        }
    };
    (@write $v:ident, $out:ident, $part:ident, $kind:ident: $($key:ident),+) => {{
        let group = Source::$kind;
        let fast = matches!(group, Source::Fast | Source::FastOptional);
        let allowed = match group {
            Source::Operator => $v.audience == Audience::Operator,
            Source::Hardware => $v.audience != Audience::Compact,
            _other => true,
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
    Hardware: disks, disk_mount_count, gpus;
    Operator: iface;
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
    Operator: ssh_status;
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
    Operator,
    Public,
    Compact,
}

// Keep the age on the wire but out of the change fingerprint.
#[derive(Clone, Copy, Serialize)]
pub(super) struct Presence {
    pub(super) id: i64,
    pub(super) online: bool,
    pub(super) last_seen: i64,
    #[serde(rename = "last_seen_ago")]
    seen_age: Option<i64>,
}

impl Presence {
    fn at(sample: &Captured<'_>, timestamp: i64) -> Self {
        let seen = sample.seen;
        Presence {
            id: sample.node.id,
            online: sample.online,
            last_seen: seen,
            seen_age: (seen > 0).then(|| (timestamp - seen).max(0)),
        }
    }
}

// Borrow the records instead of copying every scalar and string slice into
// a second model for the whole fleet. Keep only the computed values here.
pub(crate) struct NodeView<'a> {
    sample: &'a Captured<'a>,
    audience: Audience,
    addresses: Vec<Address<'a>>,
    ipv4_auto: &'a str,
    ipv6_auto: &'a str,
    days_left: Option<i64>,
    net_diag: &'a str,
    rbl_hits: Vec<String>,
    uptime_bars: Option<&'a [u8; 30]>,
    pub(super) sla_30d: Option<f64>,
    pub(super) presence: Presence,
    pub(super) metrics: Option<MetricsView<'a>>,
    cycle_start: &'a str,
    pub(super) meters: db::LiveMeters,
}

impl<'a> NodeView<'a> {
    // Metadata and complete rows must agree on key order. For a metadata
    // fingerprint, absent admin fields are null and empty sparse fields stay
    // present. Live values are transmitted separately in the delta stream.
    pub(super) fn write_fields<M: SerializeMap>(
        &self,
        out: &mut M,
        metadata: bool,
    ) -> Result<(), M::Error> {
        let node = self.sample.node;
        let usage = &self.meters;
        let compact = self.audience == Audience::Compact;
        let detail = |text: &'a str| if compact { "" } else { text };
        let [mem, swap, disk] = self.sample.capacities();
        macro_rules! field {
            ($src:ident => $($key:ident),+) => {
                $(field!($key, $src.$key);)+
            };
            (live $src:expr => $($key:ident),+) => {
                $(field!(live $key, $src.$key);)+
            };
            (admin $key:ident, $value:expr) => {
                if self.audience == Audience::Operator {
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
        field!(node => agent_version, arch);
        field!(billing_cycle, detail(&node.billing_cycle));
        field!(admin billing_timezone, node.billing_timezone);
        field!(country, node.region());
        field!(admin country_auto, node.country);
        field!(admin country_pin, node.country_pin);
        field!(cpu_cores, node.cpu_cores);
        field!(cpu_name, detail(&node.cpu_name));
        field!(currency, detail(&node.currency));
        field!(live usage => day_rx, day_tx);
        field!(disk_total, disk);
        field!(expires_at, node.expires_at.as_deref().filter(|_| !compact));
        field!(expires_in, self.days_left);
        field!(group, node.group);
        field!(admin hostname, node.hostname);
        field!(id, node.id);
        field!(admin interval, self.sample.interval);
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
        field!(live last_seen_ago, self.presence.seen_age);
        field!(mem_total, mem);
        field!(live metrics, self.metrics);
        field!(live month_rx, usage.month_rx);
        field!(month_start, self.cycle_start);
        field!(live usage => month_tx, month_used);
        field!(mute_until, usage.mute_until);
        field!(name, node.name);
        field!(sparse net_diag, self.net_diag);
        field!(admin notify, node.notify);
        field!(online, self.presence.online);
        field!(os, detail(&node.os));
        field!(price, if compact { 0.0 } else { node.price });
        field!(admin probe_extra, node.probe_extra);
        field!(node => public, public_remark);
        field!(sparse rbl_hits, self.rbl_hits);
        field!(admin remark, node.remark);
        field!(sla_30d, self.sla_30d);
        field!(sort, node.sort);
        field!(swap_total, swap);
        field!(live usage => total_rx, total_tx);
        field!(node => traffic_base, traffic_limit, traffic_mode, traffic_reset_day);
        field!(admin traffic_reset_time, node.traffic_reset_time);
        field!(uptime_bars, self.uptime_bars);
        field!(virt, detail(&node.virt));
        field!(admin watch_targets, node.watch_targets);
        Result::Ok(())
    }
}

impl Serialize for NodeView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries = serializer.serialize_map(None)?;
        self.write_fields(&mut entries, false)?;
        entries.end()
    }
}

// Resolve each family once. The preview for one family ignores only its own
// pin: a valid choice for the other family still suppresses private fallbacks.
fn node_addresses<'a>(node: &'a Node) -> (Vec<Address<'a>>, &'a str, &'a str) {
    let exits = [&node.ip, &node.ip_other].map(String::as_str);
    let family = |raw: &str| {
        raw.parse::<IpAddr>().ok().filter(|&ip| agent_ws::public(ip)).map(|ip| ip.is_ipv6())
    };
    // Only resolve the exit candidates when an interface is private.
    let fallback = std::cell::OnceCell::new();
    let candidate = |address: &'a str, source: &'static str| {
        (!address.is_empty()).then_some(Address { address, source })
    };
    let automatic = |iface: &'a str, v6| {
        if iface.is_empty() || family(iface) == Some(v6) {
            return candidate(iface, "interface");
        }
        let available = fallback.get_or_init(|| exits.map(family));
        let index = available.iter().position(|&kind| kind == Some(v6))?;
        candidate(exits[index], "exit")
    };
    let auto4 = automatic(node.ipv4.as_str(), false);
    let auto6 = automatic(node.ipv6.as_str(), true);
    let v4 = candidate(&node.ipv4_pin, "manual").or(auto4);
    let v6 = candidate(&node.ipv6_pin, "manual").or(auto6);
    let choose = |preferred: [Option<Address<'a>>; 2]| {
        let chosen = match preferred {
            [None, None] if node.ipv4.is_empty() && node.ipv6.is_empty() => [candidate(exits[0], "connection"), None],
            [None, None] => [candidate(&node.ipv4, "interface"), candidate(&node.ipv6, "interface")],
            addresses => addresses,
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
pub(super) struct FleetRows<'a> {
    samples: Vec<(Captured<'a>, &'a Traffic)>,
    audience: Audience,
    clock: DateTime<Utc>,
    zone: Zone,
    uptime: Arc<HashMap<i64, db::NodeSla>>,
    diagnostics: Option<Arc<HashMap<i64, db::ProbeDiagSummary>>>,
}

impl<'a> FleetRows<'a> {
    fn load(hub: &App, nodes: &'a [(Node, Traffic)], clock: DateTime<Utc>, audience: Audience, live: bool) -> Self {
        let zone = hub.db.hub_zone();
        let rows = Self {
            clock,
            uptime: cached_sla(hub, clock, &zone),
            diagnostics: live.then(|| cached_diag(hub, clock.timestamp())),
            samples: Captured::metered(hub, nodes),
            audience,
            zone,
        };
        rows
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = NodeView<'_>> {
        self.samples.iter().map(|(sample, usage)| self.project(sample, usage))
    }

    fn project<'s>(&'s self, sample: &'s Captured<'a>, traffic: &'s Traffic) -> NodeView<'s> {
        let node = sample.node;
        let audience = self.audience;
        let full = audience == Audience::Operator;
        let sla = self.uptime.get(&node.id);
        let diag = self.diagnostics.as_ref().and_then(|map| map.get(&node.id)).copied();
        let timestamp = self.clock.timestamp();
        let presence = Presence::at(sample, timestamp);
        let net_diag = crate::netdiag::diagnose_node(
            sample.online, sample.seen, node.down_since, node.mute_until, timestamp, diag,
        );
        let (addresses, ipv4_auto, ipv6_auto) = if full { node_addresses(node) } else { Default::default() };
        let days_left = match audience {
            Audience::Compact => Option::None,
            _ => node.expiry_dates(self.clock, &self.zone).map(|(end, today)| (end - today).num_days()),
        };

        let row = NodeView {
            sample,
            audience,
            addresses,
            ipv4_auto,
            ipv6_auto,
            days_left,
            net_diag,
            rbl_hits: crate::netdiag::parse_rbl_hits(&node.rbl_hits),
            uptime_bars: sla.and_then(|(_, bars)| bars.as_ref()),
            sla_30d: sla.and_then(|(percent, _)| *percent),
            presence,
            metrics: sample.report.as_deref().map(|report| MetricsView::snapshot(report, traffic, audience)),
            cycle_start: &traffic.month_start,
            meters: traffic.live(node),
        };
        row
    }
}

pub(super) struct FleetExport {
    pub nodes: Vec<Box<RawValue>>,
    pub totals: db::FleetTotals,
}

// Release the agent lock before any matrix query or network write. Keep
// serialized rows instead of building and cloning a JSON tree per node.
pub(super) fn export_fleet(hub: &App, clock: DateTime<Utc>, selected: &[(Node, Traffic)], show_hardware: bool) -> FleetExport {
    let mut export = FleetExport { nodes: Vec::with_capacity(selected.len()), totals: db::FleetTotals::default() };
    if selected.is_empty() {
        return export;
    }
    let audience = if show_hardware { Audience::Public } else { Audience::Compact };
    let rows = FleetRows::load(hub, selected, clock, audience, false);
    for view in rows.iter() {
        export.totals.include(view.presence.online, view.sla_30d);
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
            let cached = self.latest.read().ok()?;
            let rows = cached.as_ref()?;
            (rows.sampled != 0 && (0..ttl).contains(&(now - rows.sampled))).then(|| rows.values.clone())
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
            *slot = Some(SummaryRows { sampled: now, values: values.clone() });
        }
        values
    }

    fn expire(&self) {
        if let Ok(mut entry) = self.latest.write() {
            *entry = None;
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

impl Serialize for FleetRows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl SnapshotKey<'_> {
    pub(super) fn admin(&self) -> bool {
        matches!(self, Self::Global(true))
    }

    pub(super) fn visit<T>(&self, app: &App, render: impl FnOnce(FleetRows<'_>) -> T) -> anyhow::Result<T> {
        let nodes = match self {
            Self::Global(true) => app.db.fleet_usage(true)?,
            Self::Global(false) => app.db.page_nodes(&[], "")?,
            Self::Scoped { meta, .. } => {
                let mut scoped = app.db.fleet_usage(false)?;
                scoped.retain(|(node, _)| meta.allows_group(&node.group));
                scoped
            }
        };
        let audience = if self.admin() { Audience::Operator } else { Audience::Public };
        Ok(render(FleetRows::load(app, &nodes, Utc::now(), audience, true)))
    }

    pub(super) fn encode(&self, app: &App) -> anyhow::Result<Utf8Bytes> {
        #[derive(Debug, serde::Serialize)]
        struct Envelope<T> {
            #[serde(rename = "admin")]
            is_admin: bool,
            nodes: T,
        }
        let is_admin = self.admin();
        let json = self.visit(app, |nodes| serde_json::to_string(&Envelope { is_admin, nodes }))??;
        Ok(json.into())
    }
}

pub(crate) fn read_snapshot(app: &App) -> RwLockReadGuard<'_, [Frame; 2]> {
    db::acquire(app.views.frames.try_read(), || app.views.frames.read())
}

pub(crate) fn write_snapshot(app: &App) -> RwLockWriteGuard<'_, [Frame; 2]> {
    db::acquire(app.views.frames.try_write(), || app.views.frames.write())
}

pub(crate) fn invalidate_snapshot(app: &App) {
    let mut frames = write_snapshot(app);
    let mut scoped = app.views.scoped.write().unwrap_or_else(|e| e.into_inner());
    for slot in frames.iter_mut() {
        slot.at = 0;
        slot.json = Utf8Bytes::default();
        slot.gzip = None;
        slot.delta = None;
    }
    scoped.clear();
    // Bump generation while both write locks are held so any reader observing
    // the new generation can only read the cleared slots.
    app.views.generation.fetch_add(1, Ordering::AcqRel);
    drop(scoped);
    drop(frames);
    app.views.availability.expire();
    app.views.diagnostics.expire();
}

pub(crate) fn scoped_cache_key(meta: &SessionMeta) -> String {
    let groups = meta.groups().map(str::to_ascii_lowercase);
    crate::sorted_selection(groups.collect()).join(",")
}

pub(crate) fn gzip_bytes(raw: &[u8]) -> Option<Bytes> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(raw).ok()?;
    enc.finish().ok().map(Into::into)
}

// Keep the site's public configuration and the viewer-specific fields in
// one typed envelope. Borrow the identity and the site until serialization.
#[derive(Debug, serde::Serialize)]
struct PanelInfo<'a> {
    authed: bool,
    role: &'a str,
    username: &'a str,
    allowed_groups: Vec<String>,
    github: bool,
    github_enabled: bool,
    totp_enabled: bool,
    passkey_enabled: bool,
    oidc_enabled: bool,
    oidc_name: String,
    site_name: String,
    public_page: bool,
    history_days: i64,
    site: &'a str,
}

pub async fn me((State(app), headers): SiteRequest) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    let authed_now = viewer.is_some();
    let (role, username, allowed_groups) = match &viewer {
        Some(ViewerUser(meta)) => (meta.role.as_str(), meta.username.as_str(), meta.allowed_groups_list()),
        None => ("", "", Vec::new()),
    };
    use crate::auth;
    let github = auth::github_enabled(&app);
    let site_name = app.db.get("site_name").unwrap_or_else(|| "RustProbe".to_owned());
    let payload = Json(PanelInfo {
        authed: authed_now,
        role,
        username,
        allowed_groups,
        github,
        github_enabled: github,
        totp_enabled: auth::totp_enabled(&app),
        passkey_enabled: app.db.has_passkeys(),
        oidc_enabled: auth::oidc_enabled(&app),
        oidc_name: auth::oidc_name(&app),
        site_name,
        public_page: app.public_page(),
        history_days: app.db.retention_days(),
        site: &app.web.site,
    });
    match authed_now {
        true => payload.into_response(),
        false => with_public_cors(payload),
    }
}

pub async fn nodes((State(app), headers): SiteRequest) -> Response {
    let json_type = (header::CONTENT_TYPE, "application/json");
    if let Some(ViewerUser(meta)) = ViewerUser::from_headers(&app, &headers) {
        let slot = match meta.role.as_str() {
            "admin" => SnapshotKey::Global(true),
            _ => SnapshotKey::scoped(&meta),
        };
        let body = slot.http(&app, false).json;
        let private = (header::CACHE_CONTROL, "no-store, no-transform");
        return ([json_type, private], Bytes::from(body)).into_response();
    }
    if !app.public_page() {
        return login_required();
    }
    let gzip = accepts(&headers, "gzip");
    let frame = SnapshotKey::Global(false).http(&app, gzip);
    if !gzip {
        return with_public_cors(([json_type], Bytes::from(frame.json)));
    }
    let encoding = (header::CONTENT_ENCODING, "gzip");
    let vary = (header::VARY, "accept-encoding");
    with_public_cors(([json_type, encoding, vary], frame.gzip.unwrap_or_default()))
}

input_models! { @query
    pub(crate) Window {
        #[serde(rename = "hours")]
        span_hours: i64,
        points: i64,
        series: String,
    }
    pub(crate) HistoryHours {
        #[serde(rename = "hours")]
        span_hours: i64,
    }
    pub(crate) FocusProbesQuery {
        limit: usize,
    }
}

impl Window {
    fn history(&self, db: &db::Db, node: i64, now: i64) -> anyhow::Result<db::NodeHistory> {
        let span = self.span_hours.unwrap_or(6).clamp(1, db.retention_days() * 24);
        db.node_history(node, db::Span::chart(now, span, self.points), self.series.as_deref())
    }
}

type NodeChart = (Path<i64>, Query<Window>);

pub async fn metrics(request: SiteRequest, (Path(id), Query(window)): NodeChart) -> Response {
    HistoryRead::Chart(id, window).run(request).await
}

impl HistoryHours {
    pub(super) fn requested(&self) -> i64 {
        self.span_hours.unwrap_or(24)
    }
}

pub async fn latency_matrix(request: SiteRequest, Query(window): Query<HistoryHours>) -> Response {
    HistoryRead::Matrix(window.requested()).run(request).await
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
            Err(_full) => {
                let msg = match self {
                    Self::Checks => "查询状态的请求太多，稍后再试",
                    _ => "查询历史的请求太多，稍后再试",
                };
                return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, msg));
            }
        };
        let at = crate::unix_now();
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
        let probe_scope = || match scope {
            None => Ok(db::ProbeScope::Public),
            Some(meta) if meta.role == "admin" => Ok(db::ProbeScope::All),
            Some(meta) => db.visible_node_ids(meta).map(db::ProbeScope::Selected),
        };
        let response = match self {
            Self::Chart(node, window) => reply::json(window.history(db, node, at)),
            Self::Checks => reply::field("checks", db.public_push_checks(at, scope.is_some(), scope)),
            Self::Heartbeat(id, hours) => match db.push_check_history(id, hours, at, scope)? {
                Some(payload) => Json(payload).into_response(),
                None => answer(StatusCode::NOT_FOUND, "被动心跳监控不存在"),
            },
            Self::Matrix(hours) => {
                let audience = probe_scope()?;
                let duration = hours.clamp(1, db.retention_days() * 24);
                reply::json(db.latency_matrix(duration, audience, at))
            }
            Self::Focus(limit) => reply::field("probes", db.focus_probes(probe_scope()?, limit)),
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
    let mut parsed = HashMap::with_capacity(FX_PAIRS.len());
    for &(currency, _) in &FX_PAIRS {
        let amount = published.get(currency)?.as_f64()?;
        if !amount.is_finite() || amount <= 0.0 {
            return Option::None;
        }
        parsed.insert(currency.to_owned(), amount);
    }
    Some(parsed)
}

// Store the encoded response, not a map to clone and serialize on every request.
#[derive(Clone, Default)]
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
        let now = crate::unix_now();
        if let Some(saved) = Self::restore(&app.db, now) {
            return saved;
        }
        let (ttl, payload) = match fetch_upstream_fx(app).await {
            Some(rates) => {
                let text = Self::encode(now, "live", rates);
                let _ = app.db.set("fx_rates_json", &text);
                (FX_LIVE_TTL_SECS, text)
            }
            Option::None => {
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
        return Option::None;
    }
    const MAX_BODY: usize = 64 * 1024;
    let endpoint = "https://open.er-api.com/v6/latest/USD";
    let request = app.http.get(endpoint).timeout(Duration::from_secs(4));
    let resp = request.send().await.ok()?;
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

scenarios! {
    @task(app = App::isolated()) {
        fx_snapshot_expires_on_schedule_and_never_persists_fallback {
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
        }
    }

    @check {
        metrics_preserve_admin_order_and_public_hardware_filter {
            // Pin exact wire order independently of the projection declaration.
            let required = report_contract().filter_map(|(name, required)| required.then_some(name));
            let expected = "cpu disk_total disk_used load mem_total mem_used net_rx net_tx \
                        procs swap_total swap_used tcp udp uptime";
            assert_eq!(required.collect::<Vec<_>>(), expected.split_ascii_whitespace().collect::<Vec<_>>());
            let report = serde_json::from_value(json!({
                "iface": "eth1", "containers_running": 2, "ssh_status": "file"
            })).unwrap();
            let traffic = Traffic { total_rx: 1, total_tx: 2, month_rx: 3, month_tx: 4, ..Traffic::default() };
            for (audience, expected) in [
                (Audience::Operator, r#"{"containers_running":2,"iface":"eth1","month_rx":3,"month_tx":4,"ssh_status":"file","total_rx":1,"total_tx":2}"#),
                (Audience::Public, r#"{"containers_running":2,"month_rx":3,"month_tx":4,"total_rx":1,"total_tx":2}"#),
                (Audience::Compact, r#"{"month_rx":3,"month_tx":4,"total_rx":1,"total_tx":2}"#),
            ] {
                let snapshot = MetricsView::snapshot(&report, &traffic, audience);
                assert_eq!(serde_json::to_string(&snapshot)?, expected);
            }
        }

        deltas_separate_live_counters_from_private_metadata {
            let report = serde_json::from_value(json!({
                "load": [0, 1, 2], "cpu": 42, "disk_total": 200, "swap_used": 3,
                "temp": 61, "iface": "eth0", "ssh_status": "file", "containers_running": 9, "disk_mount_count": 500
            }))?;
            let traffic = Traffic::default();
            for (audience, full, strip_hardware) in [
                (Audience::Operator, true, false), (Audience::Public, false, false), (Audience::Compact, false, true)
            ] {
                let view = MetricsView::snapshot(&report, &traffic, audience);
                let delta = serde_json::to_value(view.changes())?;
                assert_eq!(delta, json!({"cpu":42, "swap_used":3, "temp":61}));
                let meta = serde_json::to_value(view.metadata())?;
                assert_eq!(meta["load"], json!([0, 1, 2]));
                assert_eq!(meta["ssh_status"].as_str(), full.then_some("file"));
                assert_eq!(meta["iface"].as_str(), full.then_some("eth0"));
                assert_eq!(meta["containers_running"].as_i64(), (!strip_hardware).then_some(9));
                assert_eq!(meta["disk_mount_count"].as_u64(), (!strip_hardware).then_some(500));
                assert_eq!(serde_json::to_value(view)?["disk_mount_count"].as_u64(), (!strip_hardware).then_some(500));
                for key in ["cpu", "swap_used", "temp", "disk_total", "total_tx"] {
                    assert!(meta.get(key).is_none(), "{key}");
                }
            }
        }

        address_preview_ignores_only_the_current_family_pin {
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
    }

    @check(app = App::isolated()) {
        summary_hits_share_maps_until_their_independent_deadlines {
            let base_time = Utc::now();
            let zone = app.db.hub_zone();
            let sla = |seconds| cached_sla(&app, base_time + chrono::Duration::seconds(seconds), &zone);
            let diag = |seconds| cached_diag(&app, base_time.timestamp() + seconds);
            let (first_sla, first_diag) = (sla(0), diag(0));
            assert!(Arc::ptr_eq(&first_diag, &diag(14)));
            assert!(!Arc::ptr_eq(&first_diag, &diag(15)));
            assert!(Arc::ptr_eq(&first_sla, &sla(59)));
            assert!(!Arc::ptr_eq(&first_sla, &sla(60)));
            let (uptime, probes) = (sla(61), diag(61));
            crate::api::views::invalidate_snapshot(&app);
            assert!(!Arc::ptr_eq(&uptime, &sla(61)));
            assert!(!Arc::ptr_eq(&probes, &diag(61)));
        }
    }
}
