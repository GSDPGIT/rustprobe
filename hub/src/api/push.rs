//! Passive heartbeat push checks CRUD, public summaries, history, and check-in endpoint.

use crate::api::endpoint::*;
use super::reply;
use super::guard::{answer, bad, fail, with_public_cors, Admin, ViewerUser};
use crate::db::PushCheckInput;

fn validate_push_check(raw: PushCheckInput) -> Result<PushCheckInput, Response> {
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
    if raw.node_id.is_some_and(|id| id <= 0) {
        return Err(bad("关联节点 ID 无效"));
    }
    Ok(PushCheckInput { name, group_name, chain, ..raw }.bounded())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct PushPingQuery {
    status: String,
    ping: Option<i64>,
    msg: String,
    node: String,
    title: String,
}

use super::views::{HistoryHours, HistoryRead};

pub async fn list_push_checks(viewer: ViewerUser, State(app): State<Shared>) -> Response {
    let reveal_tokens = viewer.0.role == "admin";
    let checks = app.db.push_checks(reveal_tokens).map(|mut rows| {
        rows.retain(|row| viewer.0.allows_group(&row.group_name));
        rows
    });
    reply::field("checks", checks)
}

pub async fn save_push_check(
    Admin(app): Admin,
    target: Option<Path<i64>>,
    body: super::BodyResult<PushCheckInput>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("被动心跳监控参数格式不对");
    };
    let input = match validate_push_check(raw) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(error) = input.node_id.and_then(|id| {
        super::nodes::node_lookup_error(&app, id, || bad("关联节点不存在"))
    }) {
        return error;
    }
    if let Some(Path(id)) = target {
        return super::updated(app.db.update_push_check(id, &input), id, "被动心跳监控不存在");
    }
    match app.db.create_push_check(&input) {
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

pub async fn delete_push_check(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    crate::api::changed(app.db.delete_push_check(id), Some("被动心跳监控不存在"))
}

pub async fn public_push_checks(request: SiteRequest) -> Response {
    HistoryRead::Checks.run(request).await
}

pub async fn push_check_history(
    request: SiteRequest,
    Path(id): Path<i64>,
    Query(query): Query<HistoryHours>,
) -> Response {
    HistoryRead::Heartbeat(id, query.requested()).run(request).await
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

    let tok = token.trim().to_owned();
    let outcome = app.db_task(move |db| {
        let node = (!clean_node.is_empty()).then_some(clean_node.as_str());
        let title = (!clean_title.is_empty()).then_some(clean_title.as_str());
        db.record_push_ping_with_options(&tok, status, ping_ms, &clean_msg, node, title, now_ts)
    }).await;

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
