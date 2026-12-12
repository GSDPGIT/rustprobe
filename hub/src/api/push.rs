//! Passive heartbeat push monitors CRUD, public summaries, history, and check-in endpoint.

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use super::guard::{answer, bad, fail, with_public_cors, Admin, ViewerUser, HISTORY_GATE};
use crate::db::PushMonitorInput;
use crate::Shared;

#[derive(Deserialize)]
pub struct PushMonitorBody {
    name: String,
    #[serde(default)]
    group_name: String,
    #[serde(default = "default_interval")]
    interval_secs: i64,
    #[serde(default = "default_grace")]
    grace_secs: i64,
    #[serde(default = "default_enabled")]
    notify: bool,
    #[serde(default)]
    public: bool,
    #[serde(default)]
    node_id: Option<i64>,
    #[serde(default)]
    chain: String,
    #[serde(default = "default_alert_streak")]
    alert_after: i64,
}

fn default_interval() -> i64 {
    300
}
fn default_grace() -> i64 {
    60
}
fn default_enabled() -> bool {
    true
}
fn default_alert_streak() -> i64 {
    3
}

fn validate_push_monitor(raw: PushMonitorBody) -> Result<PushMonitorInput, Response> {
    let name = raw.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(bad("监控名称不能为空，最多 80 个字，不能含控制字符"));
    }
    let group_name = raw.group_name.trim().to_owned();
    if group_name.chars().count() > 64 || group_name.chars().any(char::is_control) {
        return Err(bad("分组名称过长或包含控制字符"));
    }
    let chain = raw.chain.trim().to_owned();
    if chain.chars().count() > 200 || chain.chars().any(char::is_control) {
        return Err(bad("链路说明最多 200 个字，不能含控制字符"));
    }
    let node_id = match raw.node_id {
        None => None,
        Some(id) if id > 0 => Some(id),
        Some(_) => return Err(bad("关联节点 ID 无效")),
    };
    Ok(PushMonitorInput {
        name,
        group_name,
        interval_secs: raw.interval_secs.clamp(15, 30 * 86_400),
        grace_secs: raw.grace_secs.clamp(5, 86_400),
        notify: raw.notify,
        public: raw.public,
        node_id,
        chain,
        alert_after: raw.alert_after.clamp(1, 20),
    })
}

#[derive(Deserialize)]
pub struct PushPingQuery {
    #[serde(default)]
    status: String,
    #[serde(default)]
    ping: Option<i64>,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    node: String,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
pub struct PushHistoryQuery {
    #[serde(default = "default_history_hours")]
    hours: i64,
}

fn default_history_hours() -> i64 {
    24
}

pub async fn list_push_monitors(viewer: ViewerUser, State(app): State<Shared>) -> Response {
    let reveal_tokens = viewer.0.role == "admin";
    match app.db.push_monitors(reveal_tokens) {
        Ok(mut rows) => {
            rows.retain(|row| viewer.0.allows_group(&row.group_name));
            Json(json!({ "monitors": rows })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn create_push_monitor(
    _: Admin,
    State(app): State<Shared>,
    body: Result<Json<PushMonitorBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("被动心跳监控参数格式不对");
    };
    let input = match validate_push_monitor(raw) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(nid) = input.node_id {
        match app.db.node(nid) {
            Ok(Some(_)) => {}
            Ok(None) => return bad("关联节点不存在"),
            Err(err) => return fail(err),
        }
    }
    match app.db.create_push_monitor(&input) {
        Ok((id, token)) => Json(json!({
            "ok": true,
            "id": id,
            "token": token,
            "push_url": format!("/api/push/{token}"),
        }))
        .into_response(),
        Err(err) => fail(err),
    }
}

pub async fn update_push_monitor(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: Result<Json<PushMonitorBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("被动心跳监控参数格式不对");
    };
    let input = match validate_push_monitor(raw) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(nid) = input.node_id {
        match app.db.node(nid) {
            Ok(Some(_)) => {}
            Ok(None) => return bad("关联节点不存在"),
            Err(err) => return fail(err),
        }
    }
    match app.db.update_push_monitor(id, &input) {
        Ok(true) => Json(json!({ "ok": true, "id": id })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "被动心跳监控不存在"),
        Err(err) => fail(err),
    }
}

pub async fn delete_push_monitor(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    match app.db.delete_push_monitor(id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "被动心跳监控不存在"),
        Err(err) => fail(err),
    }
}

pub async fn public_push_monitors(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let authed = viewer.is_some();
    let Ok(_permit) = HISTORY_GATE.try_acquire() else {
        return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, "查询状态的请求太多，稍后再试"));
    };
    let now_ts = Utc::now().timestamp();
    let job = tokio::task::spawn_blocking(move || {
        let full = viewer.is_some();
        let scope = match &viewer {
            Some(ViewerUser(meta)) if meta.role != "admin" => Some(meta),
            _ => None,
        };
        app.db.public_push_monitors(now_ts, full, scope)
    })
    .await;
    let resp = match job.map_err(|e| anyhow::anyhow!(e)).and_then(|r| r) {
        Ok(monitors) => Json(json!({ "monitors": monitors })).into_response(),
        Err(err) => fail(err),
    };
    if authed { resp } else { with_public_cors(resp) }
}

pub async fn push_monitor_history(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<PushHistoryQuery>,
) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let authed = viewer.is_some();
    let Ok(_permit) = HISTORY_GATE.try_acquire() else {
        return with_public_cors(answer(StatusCode::SERVICE_UNAVAILABLE, "查询历史的请求太多，稍后再试"));
    };
    let hours = query.hours.clamp(1, 168);
    let now_ts = Utc::now().timestamp();
    let job = tokio::task::spawn_blocking(move || {
        let allow_private = match &viewer {
            Some(ViewerUser(meta)) if meta.role == "admin" => true,
            Some(ViewerUser(meta)) => {
                let Some(mon) = app.db.push_monitor(id, false)? else {
                    return anyhow::Ok(None);
                };
                if !meta.allows_group(&mon.group_name) {
                    return anyhow::Ok(None);
                }
                true
            }
            None => false,
        };
        app.db.push_monitor_history(id, hours, now_ts, allow_private)
    })
    .await;
    let resp = match job.map_err(|e| anyhow::anyhow!(e)).and_then(|r| r) {
        Ok(Some(payload)) => Json(payload).into_response(),
        Ok(None) => answer(StatusCode::NOT_FOUND, "被动心跳监控不存在"),
        Err(err) => fail(err),
    };
    if authed { resp } else { with_public_cors(resp) }
}

pub async fn push_heartbeat(
    State(app): State<Shared>,
    Path(token): Path<String>,
    Query(query): Query<PushPingQuery>,
) -> Response {
    let status = match query.status.trim().to_ascii_lowercase().as_str() {
        "" | "ok" | "up" => "ok",
        "fail" | "down" | "err" | "error" | "timeout" | "critical" => "fail",
        _ => return with_public_cors(bad("status 仅支持 ok / fail")),
    };
    let ping_ms = query.ping.map(|v| v.clamp(0, 600_000));
    let clean_msg: String = query.msg.trim().chars().filter(|c| !c.is_control()).take(200).collect();
    let clean_node: String = query.node.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    let clean_title: String = query.title.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    let now_ts = Utc::now().timestamp();

    let hub = app.clone();
    let tok = token.trim().to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        let node_opt = if clean_node.is_empty() { None } else { Some(clean_node.as_str()) };
        let title_opt = if clean_title.is_empty() { None } else { Some(clean_title.as_str()) };
        hub.db
            .record_push_ping_with_options(&tok, status, ping_ms, &clean_msg, node_opt, title_opt, now_ts)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))
    .and_then(|r| r);

    match outcome {
        Ok(Some((mon, prev_down, _))) => {
            if mon.changed_state(prev_down) {
                crate::notify::push_transition(&app, &mon);
            }
            with_public_cors(Json(json!({ "ok": true, "status": status })))
        }
        Ok(None) => with_public_cors(answer(StatusCode::NOT_FOUND, "无效的心跳令牌")),
        Err(err) => with_public_cors(fail(err)),
    }
}
