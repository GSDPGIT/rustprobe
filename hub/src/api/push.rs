//! Passive heartbeat push checks CRUD, public summaries, history, and check-in endpoint.

use crate::api::endpoint::*;
use super::reply;
use super::guard::{answer, bad, fail, with_public_cors, Admin, ViewerUser};
use crate::db::{Heartbeat, PushCheckInput};

impl PushCheckInput {
    fn prepare(self) -> ApiResult<Self> {
        use super::guard::caption;
        let name = caption(&self.name, 80, true, "监控名称不能为空，最多 80 个字，不能含控制字符").map_err(bad)?;
        let group_name = caption(&self.group_name, 64, false, "分组名称过长或包含控制字符").map_err(bad)?;
        let chain = caption(&self.chain, 200, false, "链路说明最多 200 个字，不能含控制字符").map_err(bad)?;
        if self.node_id.is_some_and(|id| id <= 0) {
            return Err(bad("关联节点 ID 无效"));
        }
        Ok(Self { name, group_name, chain, ..self }.bounded())
    }
}

input_models! { @local
    pub PushPingQuery + Default => (default) {
        status: String,
        ping: Option<i64>,
        msg: String,
        node: String,
        title: String,
    }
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
) -> ApiResult {
    let input = reply::input(body, "被动心跳监控参数格式不对")?.prepare()?;
    if let Some(id) = input.node_id {
        super::nodes::require_node(&app, id, || bad("关联节点不存在"))?;
    }
    if let Some(Path(id)) = target {
        let changed = app.db.update_push_check(id, &input);
        return Ok(super::updated(changed, id, "被动心跳监控不存在"));
    }
    let (id, token) = app.db.create_push_check(&input).map_err(fail)?;
    let push_url = format!("/api/push/{token}");
    Ok(Json(json!({ "ok": true, "id": id, "token": token, "push_url": push_url })).into_response())
}

pub async fn delete_push_check((Admin(app), Path(id)): AdminPath) -> Response {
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
) -> ApiResult {
    let status = match query.status.trim().to_ascii_lowercase().as_str() {
        "" | "ok" | "up" => "ok",
        "fail" | "down" | "err" | "error" | "timeout" | "critical" => "fail",
        _ => return Err(with_public_cors(bad("status 仅支持 ok / fail"))),
    };
    let ping_ms = query.ping.map(|v| v.clamp(0, 600_000));
    let clean = |s: &str, limit| s.trim().chars().filter(|c| !c.is_control()).take(limit).collect::<String>();
    let message = clean(&query.msg, 200);
    let node = clean(&query.node, 64);
    let title = clean(&query.title, 80);
    let sample = Heartbeat::new(crate::unix_now(), status == "ok", ping_ms, &message);
    let outcome = app.db_task(move |db| {
        db.record_push_ping(token.trim(), sample, Some(&node), Some(&title))
    }).await;

    let receipt = outcome.map_err(|error| with_public_cors(fail(error)))?
        .ok_or_else(|| with_public_cors(answer(StatusCode::NOT_FOUND, "无效的心跳令牌")))?;
    if let Some(transition) = receipt.transition() {
        crate::notify::push_transition(&app, &transition);
    }
    Ok(with_public_cors(Json(json!({ "ok": true, "status": status }))))
}
