//! Live browser WebSocket streaming (full snapshot and incremental delta protocol).

use std::{
    collections::HashMap,
    io::Write,
    sync::{atomic::Ordering, Arc, Mutex, OnceLock},
    time::Duration,
};

use axum::{
    extract::{ws::{Message, WebSocket, WebSocketUpgrade}, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::Utc;
use serde::{ser::SerializeMap, Deserialize, Serialize};
use serde_json::value::RawValue;

use super::{
    guard::{answer, is_foreign_origin, lock_sync, with_public_cors},
    views::{
        gzip_bytes, live_gzip_for, live_snapshot, read_snapshot, scoped_cache_key, scoped_snapshot,
        with_scoped_nodes, with_visible_nodes, write_snapshot, NodeView, SNAPSHOT_GEN, SNAPSHOT_TTL_MS,
    },
};
use crate::{agent_ws, auth::current_session, db::{self, IncidentRow, SessionMeta}, App, Shared};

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
    State(app): State<Shared>,
    headers: HeaderMap,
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

fn subscribe_ticks(app: &Shared) -> tokio::sync::watch::Receiver<u64> {
    let rx = app.live_tick.subscribe();
    if app
        .live_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let hub = app.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if hub.live_tick.receiver_count() == 0 {
                    hub.live_running.store(false, Ordering::Release);
                    if hub.live_tick.receiver_count() == 0 {
                        break;
                    }
                    if hub
                        .live_running
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        break;
                    }
                }
                hub.live_tick.send_modify(|seq| *seq = seq.wrapping_add(1));
            }
        });
    }
    rx
}

async fn wait_next_tick(
    rx: &mut tokio::sync::watch::Receiver<u64>,
    socket: &mut WebSocket,
) -> bool {
    loop {
        tokio::select! {
            changed = rx.changed() => return changed.is_ok(),
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return false,
                Some(Ok(_)) => continue,
            },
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
        for key in [
            "cpu", "disk_used", "mem_used", "net_rx", "net_tx", "procs",
            "swap_used", "tcp", "temp", "udp", "uptime",
        ] {
            if let Some(number) = self.0.figure(key) {
                map.serialize_entry(key, number)?;
            }
        }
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
        out.serialize_entry("load", &r.load())?;
        out.serialize_entry("disks", &r.disks())?;
        out.serialize_entry("containers", &r.containers())?;
        out.serialize_entry("containers_running", &r.figure("containers_running"))?;
        out.serialize_entry("containers_total", &r.figure("containers_total"))?;
        out.serialize_entry("cpu_iowait", &r.figure("cpu_iowait"))?;
        out.serialize_entry("cpu_steal", &r.figure("cpu_steal"))?;
        out.serialize_entry("disk_read", &r.figure("disk_read"))?;
        out.serialize_entry("disk_write", &r.figure("disk_write"))?;
        out.serialize_entry("gpus", &r.gpus())?;
        out.serialize_entry("mem_cached", &r.figure("mem_cached"))?;
        out.serialize_entry("oom_kills", &r.figure("oom_kills"))?;
        out.serialize_entry("pve", &r.pve())?;
        out.serialize_entry("routes", &r.routes())?;
        out.serialize_entry("services", &r.services())?;
        out.serialize_entry("smart", &r.smart())?;
        out.serialize_entry("ssh_failed", &r.figure("ssh_failed"))?;
        out.serialize_entry("ssh_status", &if mv.full { r.ssh_status() } else { None })?;
        out.serialize_entry("unlocks", &r.unlocks())?;
        out.serialize_entry("ups", &r.ups())?;
        out.serialize_entry("zfs", &r.zfs())?;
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

#[derive(Default)]
pub(crate) struct DeltaState {
    initialized: bool,
    nodes: HashMap<i64, (u64, u64)>,
    incidents_hash: u64,
}

#[derive(Serialize)]
struct Counters {
    online: bool,
    last_seen: i64,
    mute_until: i64,
    day_rx: i64,
    day_tx: i64,
    month_rx: i64,
    month_tx: i64,
    month_used: i64,
    total_rx: i64,
    total_tx: i64,
    fast: Option<Box<RawValue>>,
}

struct DeltaNodeEntry {
    id: i64,
    slow_h: u64,
    fast_h: u64,
    last_seen_ago: Option<i64>,
    counters: Counters,
    node_raw: Option<Box<RawValue>>,
}

impl DeltaNodeEntry {
    fn from_view(view: &NodeView<'_>) -> Self {
        let counters = Counters {
            online: view.online,
            last_seen: view.last_seen,
            mute_until: view.mute_until(),
            day_rx: view.traffic.day_rx,
            day_tx: view.traffic.day_tx,
            month_rx: view.traffic.month_rx,
            month_tx: view.traffic.month_tx,
            month_used: view.month_used,
            total_rx: view.traffic.total_rx,
            total_tx: view.traffic.total_tx,
            fast: view.metrics.as_ref()
                .and_then(|mv| serde_json::value::to_raw_value(&FastMetrics(mv.report)).ok()),
        };
        Self {
            id: view.id(),
            slow_h: fingerprint(&Metadata(view)),
            fast_h: fingerprint(&counters),
            last_seen_ago: view.last_seen_ago,
            counters,
            node_raw: serde_json::value::to_raw_value(view).ok(),
        }
    }
}

pub(crate) struct DeltaSnapshot {
    at_ms: i64,
    ts: i64,
    admin: bool,
    inc_hash: u64,
    incidents_raw: Option<Box<RawValue>>,
    snapshot_json: String,
    nodes: Vec<DeltaNodeEntry>,
}

fn compile_delta_snapshot(
    views: &[NodeView<'_>],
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
    let entries: Vec<_> = views.iter().map(DeltaNodeEntry::from_view).collect();
    let snapshot_json = entries.iter()
        .map(|entry| entry.node_raw.as_deref())
        .collect::<Option<Vec<_>>>()
        .and_then(|nodes| serde_json::to_string(&SnapshotEnvelope {
            kind: "snapshot",
            admin,
            nodes: &nodes,
            incidents,
        }).ok())
        .unwrap_or_default();

    Arc::new(DeltaSnapshot {
        at_ms: now_ms,
        ts: now_ts,
        admin,
        inc_hash,
        incidents_raw,
        snapshot_json,
        nodes: entries,
    })
}

fn empty_delta(now_ms: i64, now_ts: i64, admin: bool, inc_hash: u64) -> Arc<DeltaSnapshot> {
    Arc::new(DeltaSnapshot {
        at_ms: now_ms,
        ts: now_ts,
        admin,
        inc_hash,
        incidents_raw: None,
        snapshot_json: String::new(),
        nodes: Vec::new(),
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
                let by_scope = app.scoped_frames.read().unwrap_or_else(|e| e.into_inner());
                by_scope.get(key).and_then(fresh)
            }
        }
    }

    fn build_lock(&self) -> &'static Mutex<()> {
        static GLOBAL: [Mutex<()>; 2] = [const { Mutex::new(()) }; 2];
        static SHARDS: [Mutex<()>; 16] = [const { Mutex::new(()) }; 16];
        match self {
            Self::Global(full) => &GLOBAL[usize::from(*full)],
            Self::Scoped { key, .. } => {
                let mut hash = Fnv64::default();
                let _ = hash.write_all(key.as_bytes());
                &SHARDS[hash.0 as usize % SHARDS.len()]
            }
        }
    }

    fn rebuild(&self, app: &App, now: i64) -> Arc<DeltaSnapshot> {
        let admin = matches!(self, Self::Global(true));
        let ts = Utc::now().timestamp();
        let incidents = app.db.public_incidents(None, ts).unwrap_or_default();
        let (hash, raw) = hash_incidents(&incidents);
        let encode = |rows: &[NodeView<'_>]| compile_delta_snapshot(rows, &incidents, hash, raw, now, ts, admin);
        let result = match self {
            Self::Global(_) => with_visible_nodes(app, admin, encode),
            Self::Scoped { meta, .. } => with_scoped_nodes(app, meta, encode),
        };
        result.unwrap_or_else(|_| empty_delta(now, ts, admin, hash))
    }

    // Check the generation under the same write lock used to publish.
    fn publish(&self, app: &App, generation: u64, snapshot: &Arc<DeltaSnapshot>) -> bool {
        let current = || SNAPSHOT_GEN.load(Ordering::Acquire) == generation;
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
                let mut cache = app.scoped_frames.write().unwrap_or_else(|e| e.into_inner());
                if !current() {
                    return false;
                }
                if !valid {
                    return true;
                }
                if cache.len() >= 64 && !cache.contains_key(key) {
                    let at = snapshot.at_ms;
                    cache.retain(|_, f| f.fresh(at) || f.delta.as_ref().is_some_and(|d| d.fresh(at)));
                    if cache.len() >= 64 {
                        cache.clear();
                    }
                }
                cache.entry(key.clone()).or_default().delta = Some(snapshot.clone());
            }
        }
        true
    }

    fn get(self, app: &App) -> Arc<DeltaSnapshot> {
        if let Some(hit) = self.cached(app, Utc::now().timestamp_millis()) {
            return hit;
        }
        let _guard = lock_sync(self.build_lock());
        let build = || {
            let generation = SNAPSHOT_GEN.load(Ordering::Acquire);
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
    if !state.initialized {
        state.initialized = true;
        state.nodes.clear();
        for entry in &snap.nodes {
            state.nodes.insert(entry.id, (entry.slow_h, entry.fast_h));
        }
        state.incidents_hash = snap.inc_hash;
        return snap.snapshot_json.clone();
    }

    #[derive(Serialize)]
    struct Upsert<'a> {
        id: i64,
        online: bool,
        last_seen: i64,
        last_seen_ago: Option<i64>,
        mute_until: i64,
        day_rx: i64,
        day_tx: i64,
        month_rx: i64,
        month_tx: i64,
        month_used: i64,
        total_rx: i64,
        total_tx: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        fast: Option<&'a RawValue>,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<&'a RawValue>,
    }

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

    let mut next_state = HashMap::with_capacity(snap.nodes.len());
    let mut upserts = Vec::new();
    for entry in &snap.nodes {
        next_state.insert(entry.id, (entry.slow_h, entry.fast_h));
        let prev = state.nodes.get(&entry.id).copied();
        if prev == Some((entry.slow_h, entry.fast_h)) {
            continue;
        }
        let send_full = prev.is_none_or(|(prev_slow, _)| prev_slow != entry.slow_h);
        upserts.push(Upsert {
            id: entry.id,
            online: entry.counters.online,
            last_seen: entry.counters.last_seen,
            last_seen_ago: entry.last_seen_ago,
            mute_until: entry.counters.mute_until,
            day_rx: entry.counters.day_rx,
            day_tx: entry.counters.day_tx,
            month_rx: entry.counters.month_rx,
            month_tx: entry.counters.month_tx,
            month_used: entry.counters.month_used,
            total_rx: entry.counters.total_rx,
            total_tx: entry.counters.total_tx,
            fast: entry.counters.fast.as_deref(),
            node: if send_full { entry.node_raw.as_deref() } else { None },
        });
    }

    let mut removed: Vec<i64> = state
        .nodes
        .keys()
        .copied()
        .filter(|id| !next_state.contains_key(id))
        .collect();
    removed.sort_unstable();
    state.nodes = next_state;

    let inc_changed = state.incidents_hash != snap.inc_hash;
    state.incidents_hash = snap.inc_hash;

    serde_json::to_string(&DeltaEnvelope {
        kind: "delta",
        admin: snap.admin,
        ts: snap.ts,
        upserts,
        removed,
        incidents: if inc_changed { snap.incidents_raw.as_deref() } else { None },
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
