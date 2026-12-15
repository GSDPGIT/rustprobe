//! Live browser WebSocket streaming (full snapshot and incremental delta protocol).

use crate::api::endpoint::*;
use std::{
    collections::HashMap,
    io::Write,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, OnceLock},
    time::Duration,
};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use serde::ser::SerializeMap;
use serde_json::value::RawValue;

use super::{
    guard::{answer, is_foreign_origin, with_public_cors},
    views::{
        gzip_bytes, live_gzip_for, live_snapshot, read_snapshot, scoped_cache_key, scoped_snapshot,
        with_visible_nodes, write_snapshot, FleetRows, NodeView, SNAPSHOT_TTL_MS,
    },
};
use crate::agent_ws;
use crate::auth::current_session;
use crate::db::{self, IncidentRow, SessionMeta};

pub const SOCKET_BUFFER: usize = 4 * 1024;
pub const MAX_FRAME: usize = 64 * 1024;

const PUBLIC_LIMIT: usize = 1_000;
const AUTH_LIMIT: usize = 128;
const PER_ACCOUNT_LIMIT: usize = 8;
const SEND_LIMIT: Duration = Duration::from_secs(10);

static PUBLIC_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(PUBLIC_LIMIT);
static AUTH_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(AUTH_LIMIT);

#[derive(Deserialize, Default)]
pub struct Stream {
    gzip: Option<String>,
    delta: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
enum Audience {
    Public,
    Admin,
    Scoped(SessionMeta),
}

fn user_stream_counts() -> &'static Mutex<HashMap<i64, usize>> {
    static MAP: OnceLock<Mutex<HashMap<i64, usize>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

struct StreamPermit {
    _permit: tokio::sync::SemaphorePermit<'static>,
    user_id: Option<i64>,
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        if let Some(uid) = self.user_id {
            let mut counts = db::lock(user_stream_counts());
            if let Some(n) = counts.get_mut(&uid) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    counts.remove(&uid);
                }
            }
        }
    }
}

fn acquire_stream_slot(user_id: Option<i64>) -> Result<StreamPermit, ()> {
    let gate = if user_id.is_some() { &AUTH_GATE } else { &PUBLIC_GATE };
    let permit = gate.try_acquire().map_err(|_| ())?;
    if let Some(uid) = user_id {
        let mut counts = db::lock(user_stream_counts());
        let entry = counts.entry(uid).or_default();
        if *entry >= PER_ACCOUNT_LIMIT {
            return Err(());
        }
        *entry += 1;
    }
    Ok(StreamPermit { _permit: permit, user_id })
}

fn resolve_stream_session(app: &App, headers: &HeaderMap) -> Option<Option<String>> {
    let session = current_session(headers)
        .filter(|_| !is_foreign_origin(headers))
        .filter(|hash| app.db.session_valid(hash));
    if session.is_some() || app.public_page() {
        Some(session)
    } else {
        None
    }
}

fn resolve_audience(app: &App, session: Option<&str>) -> Option<Audience> {
    let Some(hash) = session else {
        return app.public_page().then_some(Audience::Public);
    };
    let meta = app.db.session_meta(hash)?;
    Some(if meta.role == "admin" { Audience::Admin } else { Audience::Scoped(meta) })
}

pub async fn live_ws(
    (State(app), headers): SiteRequest,
    Query(query): Query<Stream>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(session) = resolve_stream_session(&app, &headers) else {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    };
    let user_id = match session.as_deref() {
        Some(hash) => match app.db.session_meta(hash) {
            Some(meta) => Some(meta.user_id),
            None => return answer(StatusCode::UNAUTHORIZED, "需要登录后查看"),
        },
        None => None,
    };
    let Ok(slot) = acquire_stream_slot(user_id) else {
        return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, "同时在线的访客太多，请稍后再试"));
    };
    let is_public = session.is_none();
    let want_gzip = query.gzip.is_some();
    let want_delta = query
        .delta
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));

    let resp = upgrade
        .read_buffer_size(SOCKET_BUFFER)
        .max_message_size(MAX_FRAME)
        .on_upgrade(move |socket| async move {
            let _hold = slot;
            run_stream(app, socket, session, want_gzip, want_delta).await;
        });
    if is_public { with_public_cors(resp) } else { resp }
}

// The per-Hub clock is lazy: a headless instance never allocates a channel.
// A subscriber must join before competing for ownership of the clock.
#[derive(Default)]
pub(super) struct Pulse {
    ticks: OnceLock<tokio::sync::watch::Sender<u64>>,
    running: AtomicBool,
}

impl Pulse {
    fn ticks(&self) -> &tokio::sync::watch::Sender<u64> {
        self.ticks.get_or_init(|| tokio::sync::watch::channel(0).0)
    }

    fn claim(&self) -> bool {
        self.running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

fn subscribe_ticks(app: &Shared) -> tokio::sync::watch::Receiver<u64> {
    let pulse = &app.views.pulse;
    let receiver = pulse.ticks().subscribe();
    if pulse.claim() {
        tokio::spawn(drive_clock(app.clone()));
    }
    receiver
}

async fn drive_clock(hub: Shared) {
    let mut clock = tokio::time::interval(Duration::from_secs(2));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    clock.tick().await;
    let pulse = &hub.views.pulse;
    let ticks = pulse.ticks();
    let idle = || ticks.receiver_count() == 0;
    loop {
        clock.tick().await;
        if idle() {
            // A concurrent subscriber either claimed a new clock or saw ours.
            pulse.running.store(false, Ordering::Release);
            if idle() || !pulse.claim() {
                return;
            }
        }
        ticks.send_modify(|seq| *seq = seq.wrapping_add(1));
    }
}

async fn wait_next_tick(rx: &mut tokio::sync::watch::Receiver<u64>, socket: &mut WebSocket) -> bool {
    loop {
        tokio::select! {
            result = rx.changed() => return result.is_ok(),
            incoming = socket.recv() => {
                if matches!(incoming, None | Some(Err(_) | Ok(Message::Close(_)))) {
                    return false;
                }
            }
        }
    }
}

fn snapshot_message(app: &App, audience: &Audience, gzip: bool) -> Message {
    if let Audience::Scoped(meta) = audience {
        let frame = scoped_snapshot(app, meta, gzip);
        return match frame.gzip {
            Some(bytes) if gzip => Message::Binary(bytes),
            _ => Message::Text(frame.json),
        };
    }
    let full = matches!(audience, Audience::Admin);
    if gzip {
        Message::Binary(live_gzip_for(app, full))
    } else {
        Message::Text(live_snapshot(app, full))
    }
}

struct Fnv64(u64);

impl Default for Fnv64 {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Write for Fnv64 {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        for &byte in data {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// These are the only metrics sent without a complete node replacement.
struct FastMetrics<'a>(&'a agent_ws::Report);

impl Serialize for FastMetrics<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        macro_rules! send_numbers {
            ($($field:ident),+) => {
                $(if let Some(number) = self.0.$field() {
                    map.serialize_entry(stringify!($field), number)?;
                })+
            };
        }
        send_numbers!(cpu, disk_used, mem_used, net_rx, net_tx, procs, swap_used, tcp, temp, udp, uptime);
        map.end()
    }
}

struct SlowMetrics<'a>(&'a super::views::MetricsView<'a>);

impl Serialize for SlowMetrics<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(None)?;
        let mv = self.0;
        let r = mv.report;
        out.serialize_entry("iface", &if mv.full { r.iface() } else { None })?;
        macro_rules! send_fields {
            ($($field:ident),+) => {
                $(out.serialize_entry(stringify!($field), &r.$field())?;)+
            };
        }
        send_fields!(
            load, disks, containers, containers_running, containers_total, cpu_iowait,
            cpu_steal, disk_read, disk_write, gpus, mem_cached, oom_kills, pve,
            routes, services, smart, ssh_failed
        );
        out.serialize_entry("ssh_status", &if mv.full { r.ssh_status() } else { None })?;
        send_fields!(unlocks, ups, zfs);
        out.end()
    }
}

struct Metadata<'a>(&'a NodeView<'a>);

impl Serialize for Metadata<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        self.0.write_fields(&mut map, true)?;
        map.serialize_entry("slow_metrics", &self.0.metrics.as_ref().map(SlowMetrics))?;
        map.end()
    }
}

fn fingerprint(value: &impl Serialize) -> u64 {
    let mut hash = Fnv64::default();
    let _ = serde_json::to_writer(&mut hash, value);
    hash.0
}

// Every subscriber to a frame shares its immutable index. Slow clients
// retain only the hashes, never a previous frame's full JSON and counters.
type NodeHashes = Arc<HashMap<i64, (u64, u64)>>;

#[derive(Default)]
pub(crate) struct DeltaState {
    previous: Option<NodeHashes>,
    incidents_hash: u64,
}

// One projection feeds the per-frame fingerprint and every subscriber.
// Age is wire-only: it advances even without an incoming measurement.
#[derive(Serialize)]
struct Meters {
    mute_until: i64,
    day_rx: i64,
    day_tx: i64,
    month_rx: i64,
    month_tx: i64,
    month_used: i64,
    total_rx: i64,
    total_tx: i64,
}

struct DeltaNodeEntry {
    id: i64,
    online: bool,
    last_seen: i64,
    last_seen_ago: Option<i64>,
    meters: Meters,
    fast: Option<Box<RawValue>>,
    node_raw: Box<RawValue>,
    hashes: (u64, u64),
}

#[derive(Serialize)]
struct Upsert<'a> {
    id: i64,
    online: bool,
    last_seen: i64,
    last_seen_ago: Option<i64>,
    #[serde(flatten)]
    meters: &'a Meters,
    #[serde(skip_serializing_if = "Option::is_none")]
    fast: Option<&'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<&'a RawValue>,
}

impl DeltaNodeEntry {
    fn from_view(view: &NodeView<'_>) -> serde_json::Result<Self> {
        let usage = view.traffic;
        let meters = Meters {
            mute_until: view.mute_until(),
            day_rx: usage.day_rx,
            day_tx: usage.day_tx,
            month_rx: usage.month_rx,
            month_tx: usage.month_tx,
            month_used: view.month_used,
            total_rx: usage.total_rx,
            total_tx: usage.total_tx,
        };
        let fast = view.metrics.as_ref()
            .map(|m| serde_json::value::to_raw_value(&FastMetrics(m.report)))
            .transpose()?;
        let changing = fingerprint(&(view.online, view.last_seen, &meters, &fast));
        Ok(Self {
            id: view.id(),
            online: view.online,
            last_seen: view.last_seen,
            last_seen_ago: view.last_seen_ago,
            meters,
            fast,
            node_raw: serde_json::value::to_raw_value(view)?,
            hashes: (fingerprint(&Metadata(view)), changing),
        })
    }

    fn change(&self, previous: &NodeHashes) -> Option<Upsert<'_>> {
        let prior = previous.get(&self.id);
        let full = prior.is_none_or(|p| p.0 != self.hashes.0);
        (prior != Some(&self.hashes)).then(|| Upsert {
            id: self.id,
            online: self.online,
            last_seen: self.last_seen,
            last_seen_ago: self.last_seen_ago,
            meters: &self.meters,
            fast: self.fast.as_deref(),
            node: full.then_some(self.node_raw.as_ref()),
        })
    }
}

#[derive(Default)]
pub(crate) struct DeltaSnapshot {
    hashes: NodeHashes,
    at_ms: i64,
    ts: i64,
    admin: bool,
    inc_hash: u64,
    incidents_raw: Option<Box<RawValue>>,
    snapshot_json: String,
    nodes: Vec<DeltaNodeEntry>,
}

fn compile_delta_snapshot(
    views: FleetRows<'_>,
    incidents: &[IncidentRow],
    inc_hash: u64,
    incidents_raw: Option<Box<RawValue>>,
    now_ms: i64,
    now_ts: i64,
    admin: bool,
) -> Arc<DeltaSnapshot> {
    #[derive(Serialize)]
    struct SnapshotEnvelope<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        admin: bool,
        nodes: &'a [&'a RawValue],
        incidents: &'a [IncidentRow],
    }

    // Encode each node once. The first snapshot and subsequent full upserts
    // refer to exactly the same bytes. Never publish a partial fleet.
    let Ok(entries) = views.iter().map(|view| DeltaNodeEntry::from_view(&view))
        .collect::<serde_json::Result<Vec<_>>>() else {
        return Arc::default();
    };
    let nodes: Vec<_> = entries.iter().map(|e| e.node_raw.as_ref()).collect();
    let body = SnapshotEnvelope { kind: "snapshot", admin, nodes: &nodes, incidents };
    let snapshot_json = serde_json::to_string(&body).unwrap_or_default();
    let index = entries.iter().map(|e| (e.id, e.hashes)).collect();
    Arc::new(DeltaSnapshot {
        hashes: Arc::new(index),
        at_ms: now_ms,
        ts: now_ts,
        admin,
        inc_hash,
        incidents_raw,
        snapshot_json,
        nodes: entries,
    })
}

fn hash_incidents(incidents: &[IncidentRow]) -> (u64, Option<Box<RawValue>>) {
    let raw = serde_json::value::to_raw_value(incidents).ok();
    let mut digest = Fnv64::default();
    if let Some(json) = &raw {
        let _ = digest.write_all(json.get().as_bytes());
    }
    (digest.0, raw)
}

impl DeltaSnapshot {
    fn fresh(&self, now: i64) -> bool {
        (0..SNAPSHOT_TTL_MS).contains(&now.saturating_sub(self.at_ms))
    }
}

// Ordinary audiences have two fixed slots. Group-scoped caches use their
// own map and sharded build locks, never the public or administrator slot.
enum DeltaSlot<'a> {
    Global(bool),
    Scoped { key: String, meta: &'a SessionMeta },
}

impl DeltaSlot<'_> {
    fn cached(&self, app: &App, now: i64) -> Option<Arc<DeltaSnapshot>> {
        let fresh = |frame: &super::Frame| frame.delta.as_ref().filter(|d| d.fresh(now)).cloned();
        match self {
            Self::Global(full) => fresh(&read_snapshot(app)[usize::from(*full)]),
            Self::Scoped { key, .. } => {
                let by_scope = app.views.scoped.read().unwrap_or_else(|e| e.into_inner());
                by_scope.get(key).and_then(fresh)
            }
        }
    }

    fn build_lock<'a>(&self, app: &'a App) -> &'a Mutex<()> {
        match self {
            Self::Global(full) => &app.views.delta_builders[usize::from(*full)],
            Self::Scoped { key, .. } => {
                let shards = &app.views.scoped_builders;
                let mut hash = Fnv64::default();
                let _ = hash.write_all(key.as_bytes());
                &shards[hash.0 as usize % shards.len()]
            }
        }
    }

    fn rebuild(&self, app: &App, now: i64) -> Arc<DeltaSnapshot> {
        let admin = matches!(self, Self::Global(true));
        let ts = Utc::now().timestamp();
        let incidents = app.db.public_incidents(None, ts).unwrap_or_default();
        let (hash, raw) = hash_incidents(&incidents);
        let scope = match self {
            Self::Global(_) => None,
            Self::Scoped { meta, .. } => Some(*meta),
        };
        let result = with_visible_nodes(app, admin, scope, |rows| {
            compile_delta_snapshot(rows, &incidents, hash, raw, now, ts, admin)
        });
        result.unwrap_or_default()
    }

    // Check the generation under the same write lock used to publish.
    fn publish(&self, app: &App, generation: u64, snapshot: &Arc<DeltaSnapshot>) -> bool {
        let current = || app.views.generation() == generation;
        let valid = !snapshot.snapshot_json.is_empty();
        match self {
            Self::Global(full) => {
                let mut cache = write_snapshot(app);
                if !current() {
                    return false;
                }
                if valid {
                    cache[usize::from(*full)].delta = Some(snapshot.clone());
                }
            }
            Self::Scoped { key, .. } => {
                let mut cache = app.views.scoped.write().unwrap_or_else(|e| e.into_inner());
                if !current() {
                    return false;
                }
                if valid {
                    let at = snapshot.at_ms;
                    let slot = super::Frame::scoped_slot(&mut cache, key.clone(), |f| {
                        f.fresh(at) || f.delta.as_ref().is_some_and(|d| d.fresh(at))
                    });
                    slot.delta = Some(snapshot.clone());
                }
            }
        }
        true
    }

    fn get(self, app: &App) -> Arc<DeltaSnapshot> {
        if let Some(hit) = self.cached(app, Utc::now().timestamp_millis()) {
            return hit;
        }
        let _guard = crate::db::lock(self.build_lock(app));
        let build = || {
            let generation = app.views.generation();
            let at = Utc::now().timestamp_millis();
            if let Some(hit) = self.cached(app, at) {
                return (true, hit);
            }
            let built = self.rebuild(app, at);
            (self.publish(app, generation, &built), built)
        };
        match build() {
            (true, ready) => ready,
            (false, _) => build().1,
        }
    }
}

fn diff_delta_snapshot(snap: &DeltaSnapshot, state: &mut DeltaState) -> String {
    if snap.snapshot_json.is_empty() {
        return String::new();
    }
    let changed = std::mem::replace(&mut state.incidents_hash, snap.inc_hash) != snap.inc_hash;
    let Some(previous) = state.previous.replace(snap.hashes.clone()) else {
        return snap.snapshot_json.clone();
    };

    #[derive(Serialize)]
    struct DeltaEnvelope<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        admin: bool,
        ts: i64,
        upserts: Vec<Upsert<'a>>,
        removed: Vec<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        incidents: Option<&'a RawValue>,
    }

    let mut upserts = Vec::new();
    let mut removed = Vec::new();
    if !Arc::ptr_eq(&previous, &snap.hashes) {
        upserts.extend(snap.nodes.iter().filter_map(|entry| entry.change(&previous)));
        removed.extend(previous.keys().filter(|id| !snap.hashes.contains_key(*id)).copied());
        removed.sort_unstable();
    }

    serde_json::to_string(&DeltaEnvelope {
        kind: "delta",
        admin: snap.admin,
        ts: snap.ts,
        upserts,
        removed,
        incidents: if changed { snap.incidents_raw.as_deref() } else { None },
    })
    .unwrap_or_default()
}

pub(crate) fn next_delta_frame(app: &App, full: bool, state: &mut DeltaState) -> String {
    let snap = DeltaSlot::Global(full).get(app);
    diff_delta_snapshot(&snap, state)
}

#[derive(Default)]
struct StreamCursor {
    state: DeltaState,
    audience: Option<(u8, String)>,
}

impl StreamCursor {
    fn next(&mut self, app: &App, audience: &Audience, gzip: bool) -> Option<Message> {
        let key = match audience {
            Audience::Public => (0, String::new()),
            Audience::Admin => (1, String::new()),
            Audience::Scoped(meta) => (2, format!("{}:{}", meta.role, meta.allowed_groups)),
        };
        if self.audience.as_ref() != Some(&key) {
            self.state = DeltaState::default();
            self.audience = Some(key);
        }
        let text = match audience {
            Audience::Scoped(meta) => {
                let slot = DeltaSlot::Scoped { key: scoped_cache_key(meta), meta };
                diff_delta_snapshot(&slot.get(app), &mut self.state)
            }
            _ => next_delta_frame(app, matches!(audience, Audience::Admin), &mut self.state),
        };
        if text.is_empty() {
            return None;
        }
        Some(if gzip {
            Message::Binary(gzip_bytes(text.as_bytes()).unwrap_or_default())
        } else {
            Message::Text(text.into())
        })
    }
}

#[test]
fn switching_audience_starts_a_fresh_filtered_snapshot() -> anyhow::Result<()> {
    let app = App::for_test(db::Db::open(":memory:")?);
    for group in ["north", "south"] {
        let node = db::Node {
            name: group.into(),
            group: group.into(),
            public: group == "north",
            ..Default::default()
        };
        app.db.create_node(&node, group)?;
    }
    let viewer = |group: &str| Audience::Scoped(SessionMeta {
        expires_at: i64::MAX,
        user_id: 1,
        username: "reader".into(),
        role: "viewer".into(),
        allowed_groups: group.into(),
    });
    let mut cursor = StreamCursor::default();
    let mut read = |audience, gzip| -> anyhow::Result<serde_json::Value> {
        Ok(match cursor.next(&app, &audience, gzip).unwrap() {
            Message::Text(text) if !gzip => serde_json::from_str(text.as_str())?,
            Message::Binary(blob) if gzip => {
                serde_json::from_reader(flate2::read::GzDecoder::new(blob.as_ref()))?
            }
            other => panic!("unexpected frame: {other:?}"),
        })
    };
    let admin = read(Audience::Admin, false)?;
    assert_eq!(admin["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(admin["admin"], true);
    for (audience, group) in [
        (viewer("north"), "north"),
        (viewer("south"), "south"),
        (Audience::Public, "north"),
    ] {
        let frame = read(audience.clone(), true)?;
        assert_eq!(frame["type"], "snapshot");
        assert_eq!(frame["admin"], false);
        assert_eq!(frame["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(frame["nodes"][0]["name"], group);
        assert_eq!(read(audience, false)?["type"], "delta");
    }
    Ok(())
}

async fn run_stream(
    app: Shared,
    mut socket: WebSocket,
    session: Option<String>,
    gzip: bool,
    incremental: bool,
) {
    let mut ticks = subscribe_ticks(&app);
    let mut cursor = incremental.then(StreamCursor::default);
    while let Some(audience) = resolve_audience(&app, session.as_deref()) {
        let message = match &mut cursor {
            Some(delta) => delta.next(&app, &audience, gzip),
            None => Some(snapshot_message(&app, &audience, gzip)),
        };
        if let Some(frame) = message {
            if !matches!(tokio::time::timeout(SEND_LIMIT, socket.send(frame)).await, Ok(Ok(()))) {
                break;
            }
        }
        if !wait_next_tick(&mut ticks, &mut socket).await {
            break;
        }
    }
}
