//! One-shot telemetry for explicitly configured path-capable agents.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_json::value::RawValue;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::api::{answer, fail, Admin, BodyResult};
use crate::db::lock;
use crate::App;

const MAX_HOPS: usize = 4;
const MAX_TARGETS: usize = 14;
const MAX_ACTIVE: usize = 2;
const START_COOLDOWN: Duration = Duration::from_secs(2);
const DOWNLOAD_COOLDOWN: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(30);
const MAX_RESULT_US: u64 = 29_000_000;
const MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024;

type Peer = (i64, u64);

fn identifier(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: String,
    download: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capability {
    alias: String,
    targets: Vec<Target>,
}

impl Capability {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        identifier(&self.alias)
            && self.targets.len() <= MAX_TARGETS
            && self.targets.iter().all(|t| identifier(&t.id) && ids.insert(&t.id))
    }
}

/// Kept only by the current Agent entry, with a weak link back to the request
/// registry. Replacing, deleting or revoking the agent immediately ends every
/// request that depended on that connection, including requests using it as a
/// middle hop.
#[derive(Debug)]
pub(crate) struct Participant {
    capability: Capability,
    peer: Peer,
    probes: Weak<Probes>,
}

impl Drop for Participant {
    fn drop(&mut self) {
        if let Some(probes) = self.probes.upgrade() {
            probes.disconnect(self.peer);
        }
    }
}

pub(crate) fn advertise(app: &App, peer: Peer, capability: Capability) {
    if !capability.valid() {
        return;
    }
    let mut agents = app.agents.write().unwrap_or_else(|e| e.into_inner());
    if !agents.get(&peer.0).is_some_and(|a| a.session == peer.1 && a.path.is_none()) {
        return;
    }
    for other in agents.values().filter_map(available) {
        if other.capability.alias == capability.alias {
            app.path_probes.disconnect(other.peer);
        }
    }
    if let Some(agent) = agents.get_mut(&peer.0) {
        agent.path = Some(Participant { capability, peer, probes: Arc::downgrade(&app.path_probes) });
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Latency,
    Download,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    nodes: Vec<i64>,
    target: String,
    mode: Mode,
}

impl RunRequest {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        (1..=MAX_HOPS).contains(&self.nodes.len())
            && self.nodes.iter().all(|&id| id > 0 && ids.insert(id))
            && identifier(&self.target)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProbeError {
    Busy,
    RouteUnconfigured,
    PeerUnreachable,
    PeerAuth,
    ExitFailed,
    Incomplete,
    Timeout,
    BadRequest,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Measurement {
    end_to_end_us: Option<u64>,
    exit_rtt_us: Option<u64>,
    bytes: Option<u64>,
    elapsed_us: Option<u64>,
    error: Option<ProbeError>,
}

impl Measurement {
    fn verified(mut self, mode: Mode) -> Option<Self> {
        if self.error.is_some() {
            return Some(Self {
                end_to_end_us: None,
                exit_rtt_us: None,
                bytes: None,
                elapsed_us: None,
                error: self.error,
            });
        }
        match mode {
            Mode::Latency => {
                let elapsed = self.end_to_end_us?;
                if elapsed > MAX_RESULT_US
                    || self.exit_rtt_us.is_some_and(|exit| exit > elapsed)
                    || self.bytes.is_some_and(|bytes| bytes != 0)
                    || self.elapsed_us.is_some_and(|elapsed| elapsed != 0)
                {
                    return None;
                }
                self.bytes = None;
                self.elapsed_us = None;
            }
            Mode::Download => {
                if !(1..=MAX_DOWNLOAD_BYTES).contains(&self.bytes?)
                    || !(1..=MAX_RESULT_US).contains(&self.elapsed_us?)
                    || self.end_to_end_us.is_some_and(|elapsed| elapsed != 0)
                    || self.exit_rtt_us.is_some_and(|elapsed| elapsed != 0)
                {
                    return None;
                }
                self.end_to_end_us = None;
                self.exit_rtt_us = None;
            }
        }
        Some(self)
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Reply<'a> {
    id: &'a str,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

#[derive(Default, Debug)]
pub struct Probes {
    inner: Mutex<Runtime>,
}

#[derive(Default, Debug)]
struct Runtime {
    waiters: HashMap<String, Pending>,
    last_started: Option<Instant>,
    last_download: Option<Instant>,
}

#[derive(Debug)]
struct Pending {
    route: Vec<Peer>,
    mode: Mode,
    deadline: Instant,
    outbound: Option<String>,
    sender: Option<oneshot::Sender<Outcome>>,
}

#[derive(Debug)]
enum Outcome {
    Measured(Measurement),
    Malformed,
}

struct Request {
    probes: Arc<Probes>,
    id: String,
    deadline: Instant,
    reply: oneshot::Receiver<Outcome>,
    route: Vec<Peer>,
}

impl Drop for Request {
    fn drop(&mut self) {
        let mut state = lock(&self.probes.inner);
        state.waiters.retain(|id, pending| id != &self.id || pending.abandon());
    }
}

impl Pending {
    /// Retain a dispatched request until it finishes or its deadline expires.
    /// Losing the HTTP caller does not stop a measurement on a remote node.
    fn abandon(&mut self) -> bool {
        self.sender.take();
        self.outbound.is_none()
    }
}

#[derive(Debug)]
enum StartError {
    Busy,
    Unavailable,
}

/// Marker used only on the Hub's local command channel; the actual wire
/// payload is taken once from the waiter after verifying it is still active.
const QUEUED: &str = "\0path-probe:";

impl Probes {
    fn start(
        self: &Arc<Self>,
        req: &RunRequest,
        route: Vec<Peer>,
        aliases: &[&str],
        connection: &mpsc::Sender<String>,
        now: Instant,
    ) -> Result<Request, StartError> {
        let mut state = lock(&self.inner);
        state.waiters.retain(|_, pending| now < pending.deadline);
        if state.waiters.len() >= MAX_ACTIVE
            || state.last_started.is_some_and(|time| now.duration_since(time) < START_COOLDOWN)
            || (matches!(req.mode, Mode::Download)
                && state.last_download.is_some_and(|time| now.duration_since(time) < DOWNLOAD_COOLDOWN))
            || state
                .waiters
                .values()
                .any(|pending| pending.route.iter().any(|p| route.iter().any(|next| next.0 == p.0)))
        {
            return Err(StartError::Busy);
        }
        let id = loop {
            let id = hex::encode(rand::random::<[u8; 16]>());
            if !state.waiters.contains_key(&id) {
                break id;
            }
        };
        let deadline = now + DEADLINE;
        let (sender, reply) = oneshot::channel();
        let outbound = json!({"method":"path_probe", "params": {
            "id": id, "route": aliases, "target": req.target, "mode": req.mode,
        }})
        .to_string();
        // The consumer also takes the mutex before fetching the frame, so it
        // cannot dispatch before the request is installed in this registry.
        connection.try_send(format!("{QUEUED}{id}")).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => StartError::Busy,
            mpsc::error::TrySendError::Closed(_) => StartError::Unavailable,
        })?;
        state.waiters.insert(
            id.clone(),
            Pending {
                route: route.clone(),
                mode: req.mode,
                deadline,
                outbound: Some(outbound),
                sender: Some(sender),
            },
        );
        state.last_started = Some(now);
        if matches!(req.mode, Mode::Download) {
            state.last_download = Some(now);
        }
        Ok(Request { probes: self.clone(), id, deadline, reply, route })
    }

    pub(crate) fn disconnect(&self, peer: Peer) {
        lock(&self.inner).waiters.retain(|_, pending| !pending.route.contains(&peer) || pending.abandon());
    }

    /// Ordinary Agent commands pass through unchanged. Queued measurements
    /// are skipped if the caller or a route participant left before dispatch.
    pub(crate) fn outbound(&self, peer: Peer, frame: String) -> Option<String> {
        let Some(id) = frame.strip_prefix(QUEUED) else { return Some(frame) };
        let mut state = lock(&self.inner);
        let pending = state.waiters.get_mut(id)?;
        if pending.route.first() != Some(&peer) || Instant::now() >= pending.deadline {
            return None;
        }
        pending.outbound.take()
    }

    pub(crate) fn complete(&self, peer: Peer, reply: Reply<'_>) {
        if reply.id.len() != 32 || !reply.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return;
        }
        let pending = {
            let mut state = lock(&self.inner);
            if !state.waiters.get(reply.id).is_some_and(|p| {
                p.route.first() == Some(&peer) && p.outbound.is_none() && Instant::now() < p.deadline
            }) {
                return;
            }
            state.waiters.remove(reply.id)
        };
        if let Some(Pending { mode, sender: Some(sender), .. }) = pending {
            let outcome = reply
                .result
                .and_then(|raw| serde_json::from_str::<Measurement>(raw.get()).ok())
                .and_then(|result| result.verified(mode))
                .map_or(Outcome::Malformed, Outcome::Measured);
            let _ = sender.send(outcome);
        }
    }
}

fn available(agent: &crate::agent_ws::Agent) -> Option<&Participant> {
    if agent.cmd_tx.as_ref().is_none_or(|tx| tx.is_closed()) {
        return None;
    }
    agent.path.as_ref()
}

fn aliases(agents: &HashMap<i64, crate::agent_ws::Agent>) -> HashMap<&str, usize> {
    let mut aliases = HashMap::new();
    for participant in agents.values().filter_map(available) {
        *aliases.entry(participant.capability.alias.as_str()).or_default() += 1;
    }
    aliases
}

pub async fn list(Admin(app): Admin) -> Response {
    let nodes = match app.db.nodes() {
        Ok(nodes) => nodes,
        Err(err) => return fail(err),
    };
    let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
    let counts = aliases(&agents);
    let nodes: Vec<_> = nodes
        .into_iter()
        .filter_map(|node| {
            let cap = &available(agents.get(&node.id)?)?.capability;
            (counts.get(cap.alias.as_str()) == Some(&1)).then(|| {
                json!({
                    "id": node.id, "name": node.name, "alias": cap.alias, "targets": cap.targets,
                })
            })
        })
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({"nodes": nodes}))).into_response()
}

fn unavailable() -> Response {
    answer(StatusCode::CONFLICT, "线路节点离线、能力未就绪、别名冲突或会话已变化")
}

pub async fn run(
    Admin(app): Admin,
    headers: HeaderMap,
    body: BodyResult<RunRequest>,
) -> Response {
    let Ok(Json(req)) = body else { return answer(StatusCode::BAD_REQUEST, "线路探测参数无效") };
    if !req.valid() {
        return answer(StatusCode::BAD_REQUEST, "请选择 1 到 4 个不同的节点和有效目标");
    }
    let mut request = {
        let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
        let counts = aliases(&agents);
        let mut route = Vec::with_capacity(req.nodes.len());
        let mut caps = Vec::with_capacity(req.nodes.len());
        for &id in &req.nodes {
            let Some(agent) = agents.get(&id) else { return unavailable() };
            let Some(participant) = available(agent) else { return unavailable() };
            let cap = &participant.capability;
            if counts.get(cap.alias.as_str()) != Some(&1) {
                return unavailable();
            }
            route.push(participant.peer);
            caps.push(cap);
        }
        let offered = caps.last().and_then(|cap| cap.targets.iter().find(|t| t.id == req.target));
        if !offered.is_some_and(|t| matches!(req.mode, Mode::Latency) || t.download) {
            return answer(StatusCode::BAD_REQUEST, "末跳不支持此目标或探测方式");
        }
        let Some(entry) =
            req.nodes.first().and_then(|id| agents.get(id)).and_then(|agent| agent.cmd_tx.as_ref())
        else {
            return unavailable();
        };
        let route_aliases: Vec<_> = caps.iter().map(|cap| cap.alias.as_str()).collect();
        match app.path_probes.start(&req, route, &route_aliases, entry, Instant::now()) {
            Ok(request) => request,
            Err(StartError::Busy) => {
                return answer(StatusCode::TOO_MANY_REQUESTS, "线路探测繁忙或处于冷却期")
            }
            Err(StartError::Unavailable) => return unavailable(),
        }
    };
    match tokio::time::timeout_at(request.deadline, &mut request.reply).await {
        Ok(Ok(Outcome::Measured(result))) => {
            if !crate::auth::authed(&app, &headers) {
                return answer(StatusCode::UNAUTHORIZED, "探测完成前管理员会话已失效");
            }
            let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
            let counts = aliases(&agents);
            if !request.route.iter().all(|&(id, session)| {
                agents
                    .get(&id)
                    .filter(|agent| agent.session == session)
                    .and_then(available)
                    .is_some_and(|p| counts.get(p.capability.alias.as_str()) == Some(&1))
            }) {
                return unavailable();
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response()
        }
        Ok(Ok(Outcome::Malformed)) => answer(StatusCode::BAD_GATEWAY, "探测节点返回了无效结果"),
        Ok(Err(_)) if Instant::now() < request.deadline => unavailable(),
        Ok(Err(_)) | Err(_) => answer(StatusCode::GATEWAY_TIMEOUT, "线路探测超时"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request as HttpRequest;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::agent_ws::Agent;
    use crate::db::{Db, Node};
    use crate::Shared;

    fn app() -> Shared {
        Arc::new(App::for_test(Db::open(":memory:").unwrap()))
    }

    fn attach(app: &App, alias: &str, session: u64, download: bool) -> (Peer, mpsc::Receiver<String>) {
        let id = app
            .db
            .create_node(&Node { name: alias.to_owned(), ..Node::default() }, &format!("token-{session}"))
            .unwrap();
        let (tx, _) = mpsc::channel(1);
        let (cmd_tx, rx) = mpsc::channel(2);
        app.agents.write().unwrap().insert(id, Agent::with_cmd(session, tx, cmd_tx));
        let capability =
            Capability { alias: alias.to_owned(), targets: vec![Target { id: "public".into(), download }] };
        let peer = (id, session);
        advertise(app, peer, capability);
        (peer, rx)
    }

    fn http(method: &str, session: &str, body: Value) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri("/api/path-probes")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, format!("{}={session}", crate::auth::COOKIE))
            .header("sec-fetch-site", "same-origin")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn response_json(response: Response) -> Value {
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn next_command(rx: &mut mpsc::Receiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn path_probe_routes_require_admin_and_correlate_replies_to_the_current_entry() {
        let app = app();
        app.db.create_session(&crate::auth::sha256("admin"), i64::MAX).unwrap();
        app.db
            .create_user_session(&crate::auth::sha256("viewer"), i64::MAX, 1, "view", "viewer", "")
            .unwrap();
        let routes = crate::router(app.clone());
        let (entry, mut rx) = attach(&app, "entry", 11, false);
        let (exit, _exit_rx) = attach(&app, "exit", 12, true);
        let payload = json!({"nodes":[entry.0, exit.0], "target":"public", "mode":"latency"});
        for (session, expected) in [("", StatusCode::UNAUTHORIZED), ("viewer", StatusCode::FORBIDDEN)] {
            let response = routes.clone().oneshot(http("GET", session, Value::Null)).await.unwrap();
            assert_eq!(response.status(), expected);
            let response = routes.clone().oneshot(http("POST", session, payload.clone())).await.unwrap();
            assert_eq!(response.status(), expected);
        }
        let response = routes.clone().oneshot(http("GET", "admin", Value::Null)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = response_json(response).await;
        let nodes = body["nodes"].as_array().unwrap();
        assert!(nodes.contains(&json!({
            "id": exit.0, "name":"exit", "alias":"exit", "targets":[{"id":"public","download":true}]
        })));
        assert_eq!(nodes.len(), 2);
        for invalid in [
            json!({"nodes":[entry.0, entry.0], "target":"public", "mode":"latency"}),
            json!({"nodes":[entry.0], "target":"public", "mode":"download"}),
            json!({"nodes":[exit.0], "target":"https://example.test", "mode":"download"}),
        ] {
            let response = routes.clone().oneshot(http("POST", "admin", invalid)).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }

        let serve = routes.oneshot(http("POST", "admin", payload));
        let reply = async {
            let queued = next_command(&mut rx).await;
            let outbound = app.path_probes.outbound(entry, queued).unwrap();
            let command: Value = serde_json::from_str(&outbound).unwrap();
            let id = command["params"]["id"].as_str().unwrap();
            assert_eq!(id.len(), 32);
            assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            assert_eq!(
                command,
                json!({"method":"path_probe", "params":{
                    "id":id, "route":["entry", "exit"], "target":"public", "mode":"latency"
                }})
            );
            let raw = json!({"id":id, "result":{"end_to_end_us":100, "exit_rtt_us":30}}).to_string();
            app.path_probes.complete(exit, serde_json::from_str(&raw).unwrap());
            app.path_probes.complete((entry.0, entry.1 + 1), serde_json::from_str(&raw).unwrap());
            assert_eq!(lock(&app.path_probes.inner).waiters.len(), 1);
            app.path_probes.complete(entry, serde_json::from_str(&raw).unwrap());
        };
        let (response, ()) = tokio::join!(serve, reply);
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response_json(response).await,
            json!({
                "end_to_end_us":100, "exit_rtt_us":30, "bytes":null, "elapsed_us":null, "error":null
            })
        );
        assert!(lock(&app.path_probes.inner).waiters.is_empty());
    }

    #[tokio::test]
    async fn path_probe_alias_collisions_hide_nodes_and_cancel_pending_routes() {
        let app = app();
        app.db.create_session(&crate::auth::sha256("admin"), i64::MAX).unwrap();
        let routes = crate::router(app.clone());
        let (entry, mut rx) = attach(&app, "entry", 21, false);
        let (exit, _exit_rx) = attach(&app, "exit", 22, true);
        let payload = json!({"nodes":[entry.0, exit.0], "target":"public", "mode":"latency"});
        let serve = routes.clone().oneshot(http("POST", "admin", payload.clone()));
        let advertise_duplicate = async {
            let marker = next_command(&mut rx).await;
            let (_duplicate, duplicate_rx) = attach(&app, "exit", 23, false);
            assert!(app.path_probes.outbound(entry, marker).is_none());
            duplicate_rx
        };
        let (response, _duplicate_rx) = tokio::join!(serve, advertise_duplicate);
        assert_eq!(response.unwrap().status(), StatusCode::CONFLICT);
        let response = routes.clone().oneshot(http("GET", "admin", Value::Null)).await.unwrap();
        assert_eq!(response_json(response).await["nodes"].as_array().unwrap().len(), 1);
        let response = routes.oneshot(http("POST", "admin", payload)).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[tokio::test(start_paused = true)]
    async fn path_probe_expiry_returns_gateway_timeout_and_skips_queued_work() {
        let app = app();
        app.db.create_session(&crate::auth::sha256("admin"), i64::MAX).unwrap();
        let (entry, mut rx) = attach(&app, "entry", 31, false);
        let payload = json!({"nodes":[entry.0], "target":"public", "mode":"latency"});
        let serve = crate::router(app.clone()).oneshot(http("POST", "admin", payload));
        let expire = async {
            let marker = next_command(&mut rx).await;
            tokio::time::advance(DEADLINE).await;
            assert!(app.path_probes.outbound(entry, marker).is_none());
        };
        let (response, ()) = tokio::join!(serve, expire);
        assert_eq!(response.unwrap().status(), StatusCode::GATEWAY_TIMEOUT);
        assert!(lock(&app.path_probes.inner).waiters.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn path_probe_capacity_survives_cancellation_after_dispatch() {
        let probes = Arc::new(Probes::default());
        let (tx, mut rx) = mpsc::channel(4);
        let latency = RunRequest { nodes: vec![1, 2], target: "public".into(), mode: Mode::Latency };
        let reserve = |peer, exit| probes.start(&latency, vec![peer, exit], &["a", "b"], &tx, Instant::now());
        let peer = (1, 10);
        let exit = (2, 20);
        let mut first = reserve(peer, exit).unwrap();
        let dispatched = rx.recv().await.unwrap();
        assert!(probes.outbound(peer, dispatched).is_some());
        probes.disconnect(exit);
        assert!(first.reply.try_recv().is_err());
        drop(first);
        assert!(matches!(reserve((3, 30), (4, 40)), Err(StartError::Busy)));
        tokio::time::advance(START_COOLDOWN).await;
        assert!(matches!(reserve((1, 11), (4, 40)), Err(StartError::Busy)));
        let second = reserve((3, 30), (4, 40)).unwrap();
        let queued = rx.recv().await.unwrap();
        assert!(probes.outbound((3, 30), queued).is_some());
        drop(second);
        tokio::time::advance(START_COOLDOWN).await;
        assert!(matches!(reserve((5, 50), (6, 60)), Err(StartError::Busy)));
        tokio::time::advance(DEADLINE).await;
        let third = reserve((5, 50), (6, 60)).unwrap();
        drop(third);
        assert!(probes.outbound((5, 50), rx.recv().await.unwrap()).is_none());
        assert!(lock(&probes.inner).waiters.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn path_probe_download_cooldown_and_result_bounds() {
        let probes = Arc::new(Probes::default());
        let (tx, mut rx) = mpsc::channel(2);
        let download = RunRequest { nodes: vec![1], target: "public".into(), mode: Mode::Download };
        let peer = (1, 10);
        let reserve = || probes.start(&download, vec![peer], &["a"], &tx, Instant::now());
        let mut first = reserve().unwrap();
        probes.outbound(peer, rx.recv().await.unwrap()).unwrap();
        let malformed =
            json!({"id":first.id, "result":{"bytes":MAX_DOWNLOAD_BYTES + 1, "elapsed_us":1}}).to_string();
        probes.complete(peer, serde_json::from_str(&malformed).unwrap());
        assert!(matches!((&mut first.reply).await.unwrap(), Outcome::Malformed));
        tokio::time::advance(DOWNLOAD_COOLDOWN - START_COOLDOWN).await;
        assert!(matches!(reserve(), Err(StartError::Busy)));
        tokio::time::advance(START_COOLDOWN).await;
        let mut second = reserve().unwrap();
        probes.outbound(peer, rx.recv().await.unwrap()).unwrap();
        let measured =
            json!({"id":second.id, "result":{"bytes":MAX_DOWNLOAD_BYTES, "elapsed_us":1}}).to_string();
        probes.complete(peer, serde_json::from_str(&measured).unwrap());
        assert!(matches!(
            (&mut second.reply).await.unwrap(),
            Outcome::Measured(Measurement { bytes: Some(MAX_DOWNLOAD_BYTES), elapsed_us: Some(1), .. })
        ));
    }
}
