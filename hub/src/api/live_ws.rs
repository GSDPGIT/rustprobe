//! Live browser WebSocket streaming (full snapshot and incremental delta protocol).

use crate::api::endpoint::*;
use std::{
    collections::HashMap,
    io::Write,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, OnceLock},
};

use super::{
    guard::{answer, is_foreign_origin, with_public_cors},
    views::{
        gzip_bytes, read_snapshot, scoped_cache_key,
        write_snapshot, NodeView, Presence, SNAPSHOT_TTL_MS,
    },
};
use crate::auth::current_session;
use crate::db::{self, SessionMeta};

const PUBLIC_LIMIT: usize = 1_000;
const AUTH_LIMIT: usize = 128;
const PER_ACCOUNT_LIMIT: usize = 8;
const SEND_LIMIT: Duration = Duration::from_secs(10);

static PUBLIC_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(PUBLIC_LIMIT);
static AUTH_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(AUTH_LIMIT);

input_models! { @query
    pub(crate) Stream {
        gzip: String,
        delta: String,
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Audience {
    Public,
    Operator,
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

impl StreamPermit {
    fn release(&mut self) {
        let Some(uid) = self.user_id.take() else { return };
        let mut counts = db::lock(user_stream_counts());
        if let Some(count) = counts.get_mut(&uid) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&uid);
            }
        }
    }
}

impl Drop for StreamPermit {
    fn drop(&mut self) { self.release(); }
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

// Validate before taking any connection slots. Public readers never
// count against a signed-in user's allowance, even with a stale cookie.
struct Subscription {
    session: Option<String>,
    gzip: bool,
    incremental: bool,
    _slot: StreamPermit,
}

impl Stream {
    fn subscribe(self, app: &App, headers: &HeaderMap) -> Result<Subscription, Response> {
        let credential = current_session(headers).filter(|_| !is_foreign_origin(headers));
        let active = credential.filter(|hash| app.db.session_valid(hash));
        let denied = || answer(StatusCode::UNAUTHORIZED, "需要登录后查看");
        let account = match &active {
            Some(hash) => Some(app.db.session_meta(hash).ok_or_else(denied)?.user_id),
            None if app.public_page() => None,
            None => return Err(with_public_cors(denied())),
        };
        let slot = acquire_stream_slot(account).map_err(|_| {
            with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, "同时在线的访客太多，请稍后再试"))
        })?;
        let incremental = self
            .delta
            .as_deref()
            .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));
        Ok(Subscription { session: active, gzip: self.gzip.is_some(), incremental, _slot: slot })
    }
}

fn resolve_audience(app: &App, session: Option<&str>) -> Option<Audience> {
    let Some(hash) = session else {
        return app.public_page().then_some(Audience::Public);
    };
    let meta = app.db.session_meta(hash)?;
    Some(if meta.role == "admin" { Audience::Operator } else { Audience::Scoped(meta) })
}

pub async fn live_ws(
    ((State(app), headers), Query(options)): (SiteRequest, Query<Stream>),
    ws_upgrade: WebSocketUpgrade,
) -> ApiResult {
    let subscription = options.subscribe(&app, &headers)?;
    let public = subscription.session.is_none();
    let upgraded = bounded_socket(ws_upgrade).on_upgrade(move |socket| run_stream(app, socket, subscription));
    Ok(if public { with_public_cors(upgraded) } else { upgraded })
}

// The per-Hub clock is lazy: a headless instance never allocates a channel.
// A subscriber must join before competing for ownership of the clock.
#[derive(Default, Debug)]
pub(super) struct Pulse {
    ticks: OnceLock<tokio::sync::watch::Sender<u64>>,
    running: AtomicBool,
}

impl Pulse {
    fn ticks(&self) -> &tokio::sync::watch::Sender<u64> {
        self.ticks.get_or_init(|| tokio::sync::watch::channel(0).0)
    }

    // Release an idle driver, then account for a subscriber that may
    // already have observed the old claim. Never start a second clock.
    fn active(&self, ticks: &tokio::sync::watch::Sender<u64>) -> bool {
        if ticks.receiver_count() > 0 {
            return true;
        }
        self.running.store(false, Ordering::Release);
        ticks.receiver_count() > 0 && self.claim()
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
    clock.tick().await;
    while pulse.active(ticks) {
        ticks.send_modify(|seq| *seq = seq.wrapping_add(1));
        clock.tick().await;
    }
}

// Send at most one frame per tick and keep draining the inbound side
// while idle. A closed peer, timeout or stopped clock ends this stream.
async fn exchange(
    rx: &mut tokio::sync::watch::Receiver<u64>, socket: &mut WebSocket, frame: Option<Message>,
) -> Option<()> {
    if let Some(message) = frame {
        tokio::time::timeout(SEND_LIMIT, socket.send(message)).await.ok()?.ok()?;
    }
    // Drain data frames until a tick or a disconnect wins the race.
    while let Some(message) = tokio::select! {
        tick = rx.changed() => return tick.ok(),
        incoming = socket.recv() => incoming,
    } {
        if matches!(message.ok()?, Message::Close(_)) {
            return Option::None;
        }
    }
    Option::None
}

impl Audience {
    fn snapshot(&self, app: &App, gzip: bool) -> Message {
        let slot = match self {
            Self::Scoped(meta) => SnapshotKey::scoped(meta),
            _ => SnapshotKey::Global(matches!(self, Self::Operator)),
        };
        let frame = slot.http(app, gzip);
        match frame.gzip {
            Some(bytes) if gzip => Message::Binary(bytes),
            None if gzip && !matches!(self, Self::Scoped(_)) => Message::Binary(Bytes::new()),
            _ => Message::Text(frame.json),
        }
    }
}

struct Fnv64(u64);

impl Default for Fnv64 {
    fn default() -> Self { Self(0xcbf2_9ce4_8422_2325) }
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
        Result::Ok(())
    }
}

struct Metadata<'a>(&'a NodeView<'a>);

impl Serialize for Metadata<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries = serializer.serialize_map(None)?;
        self.0.write_fields(&mut entries, true)?;
        entries.serialize_entry("slow_metrics", &self.0.metrics.as_ref().map(|metrics| metrics.metadata()))?;
        entries.end()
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

#[derive(Default, Debug)]
pub(crate) struct DeltaState {
    previous: Option<NodeHashes>,
    incidents_hash: u64,
}

struct DeltaNodeEntry {
    presence: Presence,
    meters: db::LiveMeters,
    fast: Option<Box<RawValue>>,
    node_raw: Box<RawValue>,
    hashes: (u64, u64),
}

// Serialize directly from the cache. Only removals must be collected
// for sorting; transmitting live nodes requires no extra per-frame Vec.
struct Changes<'a> {
    nodes: &'a [DeltaNodeEntry],
    prior: &'a NodeHashes,
}

impl Serialize for Changes<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.nodes.iter().filter_map(|entry| entry.change(self.prior)))
    }
}

#[derive(serde::Serialize)]
struct Upsert<'a> {
    #[serde(flatten, default)]
    presence: &'a Presence,
    #[serde(flatten, default)]
    meters: &'a db::LiveMeters,
    #[serde(rename = "fast", skip_serializing_if = "Option::is_none")]
    fast_raw: Option<&'a RawValue>,
    #[serde(rename = "node", skip_serializing_if = "Option::is_none")]
    node_raw: Option<&'a RawValue>,
}

impl DeltaNodeEntry {
    fn from_view(view: &NodeView<'_>) -> serde_json::Result<Self> {
        let presence = view.presence;
        let meters = view.meters;
        let fast = view.metrics.as_ref()
            .map(|m| serde_json::value::to_raw_value(&m.changes()))
            .transpose()?;
        let changing = fingerprint(&(presence.online, presence.last_seen, &meters, &fast));
        let entry = Self {
            presence,
            meters,
            fast,
            node_raw: serde_json::value::to_raw_value(view)?,
            hashes: (fingerprint(&Metadata(view)), changing),
        };
        Ok(entry)
    }

    fn change(&self, previous: &NodeHashes) -> Option<Upsert<'_>> {
        let prior = previous.get(&self.presence.id);
        let full = prior.is_none_or(|p| p.0 != self.hashes.0);
        (prior != Some(&self.hashes)).then(|| Upsert {
            presence: &self.presence,
            meters: &self.meters,
            fast_raw: self.fast.as_deref(),
            node_raw: full.then_some(&self.node_raw),
        })
    }
}

#[derive(Default)]
pub(crate) struct DeltaSnapshot {
    hashes: NodeHashes,
    at_ms: i64,
    ts: i64,
    is_admin: bool,
    inc_hash: u64,
    incidents_raw: Option<Box<RawValue>>,
    snapshot_json: OnceLock<Utf8Bytes>,
    entries: Vec<DeltaNodeEntry>,
}

// Serialize the already encoded nodes in fleet order without allocating a
// second array of references for every new snapshot.
struct RawNodes<'a>(&'a [DeltaNodeEntry]);

impl Serialize for RawNodes<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|row| &row.node_raw))
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum StreamFrame<'a> {
    Snapshot {
        #[serde(rename = "admin")]
        is_admin: bool,
        nodes: RawNodes<'a>,
        incidents: &'a RawValue,
    },
    Delta {
        #[serde(rename = "admin")]
        is_admin: bool,
        ts: i64,
        upserts: Changes<'a>,
        removed: Vec<i64>,
        #[serde(rename = "incidents", skip_serializing_if = "Option::is_none")]
        incident_raw: Option<&'a RawValue>,
    },
}

impl StreamFrame<'_> {
    fn encode(self) -> Utf8Bytes {
        serde_json::to_string(&self).unwrap_or_default().into()
    }
}

impl DeltaSnapshot {
    // Active subscribers only need changes. Share a full frame if a reader joins.
    fn initial(&self, incidents: &RawValue) -> Utf8Bytes {
        let cached = self.snapshot_json.get_or_init(|| {
            StreamFrame::Snapshot {
                is_admin: self.is_admin,
                nodes: RawNodes(&self.entries),
                incidents,
            }
            .encode()
        });
        cached.clone()
    }

    fn fresh(&self, now: i64) -> bool {
        (0..SNAPSHOT_TTL_MS).contains(&now.saturating_sub(self.at_ms))
    }
}

// Ordinary audiences have two fixed slots. Group-scoped caches use their
// own map and sharded build locks, never the public or administrator slot.
pub(super) enum SnapshotKey<'a> {
    Global(bool),
    Scoped { key: String, meta: &'a SessionMeta },
}

impl<'a> SnapshotKey<'a> {
    pub(super) fn scoped(meta: &'a SessionMeta) -> Self {
        Self::Scoped { key: scoped_cache_key(meta), meta }
    }

    fn read<T>(&self, app: &App, project: impl FnOnce(&super::Frame) -> T) -> Option<T> {
        match *self {
            Self::Global(full) => Some(project(&read_snapshot(app)[usize::from(full)])),
            Self::Scoped { ref key, .. } => {
                let slots = app.views.scoped.read().unwrap_or_else(|e| e.into_inner());
                slots.get(key).map(project)
            }
        }
    }

    fn build_lock<'b>(&self, app: &'b App, global: &'b [Mutex<()>; 2]) -> &'b Mutex<()> {
        match *self {
            Self::Global(full) => &global[usize::from(full)],
            Self::Scoped { ref key, .. } => {
                let shards = &app.views.scoped_builders;
                let mut hash = Fnv64::default();
                let _ = hash.write_all(key.as_bytes());
                &shards[hash.0 as usize % shards.len()]
            }
        }
    }

    // A scope's HTTP and stream builds share a shard, not a global map lock.
    // Check the generation under the write guard, before allocating a new slot.
    fn publish(&self, app: &App, generation: u64, at: i64, put: impl FnOnce(&mut super::Frame)) -> bool {
        match *self {
            Self::Global(full) => {
                let mut frames = write_snapshot(app);
                if app.views.generation() != generation {
                    return false;
                }
                put(&mut frames[usize::from(full)]);
            }
            Self::Scoped { ref key, .. } => {
                let mut frames = app.views.scoped.write().unwrap_or_else(|e| e.into_inner());
                if app.views.generation() != generation {
                    return false;
                }
                put(super::Frame::scoped_slot(&mut frames, key.clone(), |frame| {
                    frame.fresh(at) || frame.delta.as_ref().is_some_and(|d| d.fresh(at))
                }));
            }
        }
        true
    }

    fn resolve<T: Default>(
        &self,
        hub: &App,
        builders: &[Mutex<()>; 2],
        lookup: impl Fn(&super::Frame, i64) -> Option<T>,
        mut build: impl FnMut(i64) -> Option<T>,
        store: impl Fn(&mut super::Frame, &T),
    ) -> T {
        let cached = |at| self.read(hub, |frame| lookup(frame, at)).flatten();
        if let Some(hit) = cached(Utc::now().timestamp_millis()) {
            return hit;
        }
        let _writer = db::lock(self.build_lock(hub, builders));
        let mut attempt = || {
            let generation = hub.views.generation();
            let at = Utc::now().timestamp_millis();
            if let Some(hit) = cached(at) {
                return (true, hit);
            }
            // A failed build must neither evict a scope nor replace its last good frame.
            let Some(value) = build(at) else {
                return (hub.views.generation() == generation, T::default());
            };
            let saved = self.publish(hub, generation, at, |slot| store(slot, &value));
            (saved, value)
        };
        // Retry once on invalidation, never publish a stale rebuild.
        match attempt() {
            (true, hit) => hit,
            (false, _) => attempt().1,
        }
    }

    pub(super) fn http(&self, app: &App, gzip: bool) -> super::Frame {
        let mut fallback: Option<super::Frame> = None;
        let frame = self.resolve(app, &app.views.builders,
            |frame, at| frame.ready(at, gzip).then(|| frame.clone()),
            |at| {
                let prior = self.read(app, Clone::clone).unwrap_or_default();
                if prior.ready(at, false) {
                    return Some(prior.render(at, gzip, Default::default));
                }
                match self.encode(app) {
                    Ok(json) => Some(prior.render(at, gzip, || json)),
                    Err(err) => {
                        tracing::warn!("building fleet snapshot failed: {err:#}");
                        let body = match prior.json.is_empty() {
                            false => prior.json.clone(),
                            true => format!("{{\"admin\":{},\"nodes\":[]}}", self.admin()).into(),
                        };
                        let compressed = gzip.then(|| super::gzip_bytes(body.as_bytes())).flatten();
                        fallback = Some(super::Frame { at: 0, json: body, gzip: compressed, delta: None });
                        Option::None
                    }
                }
            },
            |slot, result| {
                // JSON and WS have separate clocks. Adding gzip must refresh neither.
                slot.at = result.at;
                slot.json = result.json.clone();
                slot.gzip = result.gzip.clone();
            },
        );
        match frame.json.is_empty() {
            false => frame,
            true => fallback.unwrap_or(frame),
        }
    }

    fn rebuild(&self, app: &App, now: i64) -> anyhow::Result<Arc<DeltaSnapshot>> {
        let ts = crate::unix_now();
        let incidents = app.db.public_incidents(None, ts).unwrap_or_default();
        let raw = serde_json::value::to_raw_value(&incidents)?;
        // Project each node once. The index only borrows data while it is
        // hot, instead of walking the completed frame a second time.
        let (entries, index) = self.visit(app, |rows| -> serde_json::Result<_> {
            let views = rows.iter();
            let capacity = views.size_hint().0;
            let mut entries = Vec::with_capacity(capacity);
            let mut index = HashMap::with_capacity(capacity);
            for view in views {
                let entry = DeltaNodeEntry::from_view(&view)?;
                index.insert(entry.presence.id, entry.hashes);
                entries.push(entry);
            }
            Ok((entries, index))
        })??;
        Ok(Arc::new(DeltaSnapshot {
            hashes: Arc::new(index),
            at_ms: now,
            ts,
            is_admin: self.admin(),
            inc_hash: fingerprint(&raw),
            incidents_raw: Some(raw),
            snapshot_json: OnceLock::new(),
            entries,
        }))
    }

    fn get(self, app: &App) -> Arc<DeltaSnapshot> {
        self.resolve(app, &app.views.delta_builders,
            |frame, at| frame.delta.as_ref().filter(|d| d.fresh(at)).cloned(),
            |at| self.rebuild(app, at).ok(),
            |slot, result| slot.delta = Some(Arc::clone(result)),
        )
    }
}

fn diff_delta_snapshot(snap: &DeltaSnapshot, state: &mut DeltaState) -> Utf8Bytes {
    let Some(incidents) = snap.incidents_raw.as_deref() else {
        return String::new().into();
    };
    let changed = std::mem::replace(&mut state.incidents_hash, snap.inc_hash) != snap.inc_hash;
    let Some(previous) = state.previous.replace(snap.hashes.clone()) else {
        return snap.initial(incidents);
    };

    let same = Arc::ptr_eq(&previous, &snap.hashes);
    let mut removed = Vec::new();
    if !same {
        removed.extend(previous.keys().filter(|id| !snap.hashes.contains_key(*id)).copied());
        removed.sort_unstable();
    }
    let upserts = Changes {
        nodes: if same { &[] } else { &snap.entries },
        prior: &previous,
    };

    StreamFrame::Delta {
        is_admin: snap.is_admin,
        ts: snap.ts,
        upserts,
        removed,
        incident_raw: changed.then_some(incidents),
    }
    .encode()
}

pub(crate) fn next_delta_frame(app: &App, full: bool, state: &mut DeltaState) -> Utf8Bytes {
    let snap = SnapshotKey::Global(full).get(app);
    diff_delta_snapshot(&snap, state)
}

#[derive(Default, Debug)]
struct StreamCursor {
    state: DeltaState,
    audience: Option<(u8, String)>,
}

impl StreamCursor {
    fn next(&mut self, app: &App, audience: &Audience, gzip: bool) -> Option<Message> {
        let key = match audience {
            Audience::Public => (0, String::new()),
            Audience::Operator => (1, String::new()),
            Audience::Scoped(meta) => (2, format!("{}:{}", meta.role, meta.allowed_groups)),
        };
        if self.audience.as_ref() != Some(&key) {
            self.state = DeltaState::default();
            self.audience = Some(key);
        }
        let text = match audience {
            Audience::Scoped(meta) => {
                let slot = SnapshotKey::scoped(meta);
                diff_delta_snapshot(&slot.get(app), &mut self.state)
            }
            _ => next_delta_frame(app, matches!(audience, Audience::Operator), &mut self.state),
        };
        (!text.is_empty()).then(|| match gzip {
            true => Message::Binary(gzip_bytes(text.as_bytes()).unwrap_or_default()),
            false => Message::Text(text),
        })
    }
}

scenarios!(@group check (app = App::for_test(db::Db::open(":memory:")?)) {
    switching_audience_starts_a_fresh_filtered_snapshot {
        for group in ["north", "south"] {
            let node = db::Node {
                name: group.into(),
                group: group.into(),
                public: group == "north",
                ..db::Node::default()
            };
            app.db.create_node(&node, group)?;
        }
        SnapshotKey::Global(false).visit(&app, |rows| {
            assert!(app.fleet.active.try_write().is_ok(), "projection held the admission lock");
            assert_eq!(rows.iter().count(), 1);
        })?;
        let frame = SnapshotKey::Global(false).get(&app);
        let mut reader = DeltaState::default();
        let first = diff_delta_snapshot(&frame, &mut reader);
        assert!(frame.snapshot_json.get().is_some());
        let tick = SnapshotKey::Global(false).rebuild(&app, Utc::now().timestamp_millis())?;
        let changes = diff_delta_snapshot(&tick, &mut reader);
        assert_eq!(serde_json::from_str::<serde_json::Value>(changes.as_str())?["type"], "delta");
        assert!(tick.snapshot_json.get().is_none());
        assert_eq!(first.as_str(), diff_delta_snapshot(&frame, &mut DeltaState::default()).as_str());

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
        let admin = read(Audience::Operator, false)?;
        assert_eq!(admin["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(admin["admin"], true);

        // invalidate_snapshot must clear cached json & gzip so stale frames cannot be resurrected
        let built = SnapshotKey::Global(true).http(&app, true);
        assert!(!built.json.is_empty());
        assert!(built.gzip.is_some());
        super::invalidate_snapshot(&app);
        let cleared = read_snapshot(&app)[1].clone();
        assert_eq!(cleared.at, 0);
        assert!(cleared.json.is_empty());
        assert!(cleared.gzip.is_none());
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
    }
});

async fn run_stream(app: Shared, mut socket: WebSocket, subscription: Subscription) {
    let Subscription { session, gzip, incremental, _slot } = subscription;
    let mut ticks = subscribe_ticks(&app);
    let mut cursor = incremental.then(StreamCursor::default);
    while let Some(audience) = resolve_audience(&app, session.as_deref()) {
        let message = match &mut cursor {
            Some(delta) => delta.next(&app, &audience, gzip),
            None => Some(audience.snapshot(&app, gzip)),
        };
        if exchange(&mut ticks, &mut socket, message).await.is_none() {
            return;
        }
    }
}
