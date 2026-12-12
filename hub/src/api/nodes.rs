//! Fleet node CRUD, batch mutations, token lifecycle, and agent self-registration.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use tracing::warn;

use super::guard::{answer, bad, check_provisioning, fail, no_such_node, Admin, OperatorUser};
use super::views::invalidate_snapshot;
use crate::agent_ws;
use crate::auth::{client_ip, random_token};
use crate::db::{self, Node, NodePatch, TrafficPatch};
use crate::zone::Zone;
use crate::{App, Shared};

pub(crate) const MAX_NAME_CHARS: usize = 64;
const MAX_GROUP_CHARS: usize = 13;
const MAX_PUBLIC_REMARK_CHARS: usize = 100;

const REGISTER_TTL_SECS: i64 = 3_600;
const REGISTER_CLOCK_SKEW_SECS: i64 = 300;
pub(crate) const REGISTER_LIMIT: i64 = 100;
const HELD_TOKEN_HDR: &str = "x-node-token";

pub(crate) fn zone_missing_or(fallback: &'static str) -> &'static str {
    if Zone::missing_database() {
        "这台机器没有时区数据，先装 tzdata 再设时区"
    } else {
        fallback
    }
}

fn check_numeric_bounds(reset_day: Option<u32>, price: Option<f64>, cap: Option<i64>) -> Option<&'static str> {
    if reset_day.is_some_and(|d| !(1..=31).contains(&d)) {
        return Some("流量重置日要在 1 到 31 之间");
    }
    if price.is_some_and(|p| !p.is_finite() || p < 0.0) || cap.is_some_and(|v| v < 0) {
        return Some("价格和流量上限不能是负数");
    }
    None
}

fn check_traffic_base(base: Option<u32>) -> Option<&'static str> {
    if base.is_some_and(|b| b != 1000 && b != 1024) {
        Some("流量计量只能是 1000 或 1024")
    } else {
        None
    }
}

fn clean_group(group: &mut String) -> Option<&'static str> {
    *group = group.trim().to_owned();
    if group.chars().count() > MAX_GROUP_CHARS || group.chars().any(char::is_control) {
        return Some("分组名最多 13 个字，不能含控制字符");
    }
    None
}

fn clean_name(name: &mut String) -> Option<&'static str> {
    *name = name.trim().to_owned();
    if name.is_empty() {
        return Some("请填写节点名称");
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Some("节点名称最多 64 个字");
    }
    None
}

fn clean_billing(currency: Option<&mut String>, cycle: Option<&mut String>) -> Option<&'static str> {
    if let Some(code) = currency {
        *code = code.trim().to_ascii_uppercase();
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Some("货币要填三个字母的代码，如 USD、CNY、HKD");
        }
    }
    if let Some(cyc) = cycle.filter(|c| *c != "once") {
        let Some(months) = crate::cycle_months(cyc) else {
            return Some("付款周期要是整月，在 1 个月到 100 年之间");
        };
        *cyc = crate::cycle_name(months);
    }
    None
}

fn clean_reset_schedule(reset_time: Option<u32>, tz: Option<&mut String>) -> Option<&'static str> {
    if reset_time.is_some_and(|secs| secs >= 86_400) {
        return Some("重置时刻要在 00:00:00 到 23:59:59 之间");
    }
    if let Some(name) = tz {
        *name = name.trim().to_owned();
        if Zone::parse(name).is_none() {
            return Some(zone_missing_or("商家时区要填 IANA 时区名，如 Asia/Shanghai；留空跟随 hub"));
        }
    }
    None
}

fn clean_probe_settings(watch_targets: Option<&mut String>, probe_extra: Option<i64>) -> Option<&'static str> {
    if probe_extra.is_some_and(|v| !(0..=15).contains(&v)) {
        return Some("扩展探测开关取值只能在 0 到 15 之间");
    }
    let targets = watch_targets?;
    if targets.len() > 1024 || targets.chars().any(char::is_control) {
        return Some("服务监控目标总长度最多 1024 字节，不能含控制字符");
    }
    let mut normalized = Vec::new();
    for item in targets.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if normalized.len() >= agent_ws::MAX_SERVICES {
            return Some("单个节点最多配置 32 个服务监控目标");
        }
        let ok = if let Some(unit) = item.strip_prefix("systemd:") {
            !unit.is_empty()
                && unit.len() <= 64
                && unit
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        } else if let Some(proc_name) = item.strip_prefix("proc:") {
            !proc_name.is_empty()
                && proc_name.len() <= 64
                && !proc_name.contains('/')
                && !proc_name.contains('\\')
        } else if let Some(port) = item.strip_prefix("port:") {
            port.parse::<u16>().is_ok_and(|p| p > 0)
        } else if let Some(svc) = item.strip_prefix("win_svc:") {
            !svc.is_empty()
                && svc.len() <= 64
                && svc
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
        } else {
            false
        };
        if !ok {
            return Some("服务监控目标格式应为 systemd:<单元>、proc:<进程名>、port:<端口> 或 win_svc:<服务名>");
        }
        normalized.push(item.to_owned());
    }
    *targets = normalized.join(",");
    None
}

fn clean_manual_pins(patch: &mut NodePatch) -> Option<&'static str> {
    if let Some(cc) = &mut patch.country_pin {
        *cc = cc.trim().to_ascii_uppercase();
        if !cc.is_empty() && !(cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_uppercase())) {
            return Some("国家要填两个字母的代码，留空则自动识别");
        }
    }
    for (slot, want_v6) in [(&mut patch.ipv4_pin, false), (&mut patch.ipv6_pin, true)] {
        let Some(raw_pin) = slot else {
            continue;
        };
        let text = raw_pin.trim();
        if text.is_empty() {
            *raw_pin = String::new();
            continue;
        }
        let parsed = if want_v6 {
            text.parse::<Ipv6Addr>().map(IpAddr::V6)
        } else {
            text.parse::<Ipv4Addr>().map(IpAddr::V4)
        };
        match parsed {
            Ok(addr) => *raw_pin = addr.to_string(),
            Err(_) if want_v6 => return Some("IPv6 要填一个 IPv6 地址，或者留空"),
            Err(_) => return Some("IPv4 要填一个 IPv4 地址，或者留空"),
        }
    }
    None
}

pub(crate) fn patch_error(patch: &mut NodePatch) -> Option<&'static str> {
    if let Some(msg) = patch.name.as_mut().and_then(clean_name) {
        return Some(msg);
    }
    if let Some(group) = &mut patch.group {
        if let Some(msg) = clean_group(group) {
            return Some(msg);
        }
    }
    if let Some(remark) = &mut patch.public_remark {
        *remark = remark.trim().to_owned();
        if remark.chars().count() > MAX_PUBLIC_REMARK_CHARS || remark.chars().any(char::is_control) {
            return Some("公开备注最多 100 个字，不能含控制字符");
        }
    }
    if patch.mute_until.is_some_and(|ts| ts < 0) {
        return Some("维护截止时间不能是负数");
    }
    check_numeric_bounds(patch.traffic_reset_day, patch.price, patch.traffic_limit)
        .or_else(|| check_traffic_base(patch.traffic_base))
        .or_else(|| clean_billing(patch.currency.as_mut(), patch.billing_cycle.as_mut()))
        .or_else(|| clean_reset_schedule(patch.traffic_reset_time, patch.billing_timezone.as_mut()))
        .or_else(|| clean_manual_pins(patch))
        .or_else(|| clean_probe_settings(patch.watch_targets.as_mut(), patch.probe_extra))
}

pub fn unresolved_zones(app: &App) -> Vec<(String, Option<String>)> {
    let mut missing = Vec::new();
    if let Some(hub_tz) = app.db.get("timezone") {
        if Zone::parse(&hub_tz).is_none() {
            missing.push((hub_tz, None));
        }
    }
    for node in app.db.nodes().unwrap_or_default() {
        if Zone::parse(&node.billing_timezone).is_none() {
            missing.push((node.billing_timezone, Some(node.name)));
        }
    }
    missing
}

pub async fn create_node(
    _: Admin,
    State(app): State<Shared>,
    headers: HeaderMap,
    body: Result<Json<Node>, JsonRejection>,
) -> Response {
    if let Err(msg) = check_provisioning(&app, &headers) {
        return answer(StatusCode::FORBIDDEN, msg);
    }
    let Ok(Json(mut node)) = body else {
        return bad("节点数据格式不对");
    };
    if let Some(msg) = clean_name(&mut node.name)
        .or_else(|| check_numeric_bounds(Some(node.traffic_reset_day), Some(node.price), Some(node.traffic_limit)))
        .or_else(|| check_traffic_base(Some(node.traffic_base)))
        .or_else(|| clean_group(&mut node.group))
        .or_else(|| clean_billing(Some(&mut node.currency), Some(&mut node.billing_cycle)))
        .or_else(|| clean_reset_schedule(Some(node.traffic_reset_time), Some(&mut node.billing_timezone)))
        .or_else(|| clean_probe_settings(Some(&mut node.watch_targets), Some(node.probe_extra)))
    {
        return bad(msg);
    }
    let token = random_token();
    match app.db.create_node(&node, &token) {
        Ok(id) => {
            invalidate_snapshot(&app);
            Json(json!({ "id": id })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub(crate) fn left_of(deadline: i64, now: i64) -> i64 {
    let remaining = deadline.saturating_sub(now);
    if remaining > REGISTER_TTL_SECS + REGISTER_CLOCK_SKEW_SECS {
        0
    } else {
        remaining.clamp(0, REGISTER_TTL_SECS)
    }
}

pub(crate) fn register_left(app: &App) -> i64 {
    let until = app
        .db
        .get("register_until")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    left_of(until, Utc::now().timestamp())
}

fn script_error(err: impl Into<anyhow::Error>) -> Response {
    warn!("registration failed: {:#}", err.into());
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the hub hit an internal error; its log has the details",
    )
}

pub async fn agent_register(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    raw_name: String,
) -> Response {
    let ip = client_ip(&app, &headers, peer.ip());
    if app.registrations.locked(ip) {
        return answer(StatusCode::TOO_MANY_REQUESTS, "too many attempts, try again later");
    }
    if let Some(existing_tok) = headers
        .get(HELD_TOKEN_HDR)
        .and_then(|v| v.to_str().ok())
        .filter(|t| !t.is_empty())
    {
        match app.db.node_by_token(existing_tok) {
            Ok(Some(_)) => return existing_tok.to_owned().into_response(),
            Ok(None) => {}
            Err(err) => return script_error(err),
        }
    }
    let closed_resp = || {
        answer(
            StatusCode::FORBIDDEN,
            "registration is closed; open a new window from the panel's node list",
        )
    };
    let safe_name = db::reported_text(&raw_name, MAX_NAME_CHARS).trim().to_owned();
    let node = match serde_json::from_value::<Node>(json!({ "name": safe_name })) {
        Ok(parsed) => parsed,
        Err(err) => return script_error(err),
    };
    let token = random_token();
    let supplied_key = agent_ws::bearer(&headers).unwrap_or_default();
    match app.db.register_node(supplied_key, &node, &token) {
        Ok(db::Registration::Created) => {
            app.registrations.clear(ip);
            invalidate_snapshot(&app);
            token.into_response()
        }
        Ok(db::Registration::Closed) => closed_resp(),
        Ok(db::Registration::WrongKey) => {
            app.registrations.record_failure(ip);
            closed_resp()
        }
        Ok(db::Registration::Full) => answer(
            StatusCode::FORBIDDEN,
            "this window has registered enough nodes; open a new window from the panel's node list",
        ),
        Err(err) => script_error(err),
    }
}

pub async fn open_register(_: Admin, State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(msg) = check_provisioning(&app, &headers) {
        return answer(StatusCode::FORBIDDEN, msg);
    }
    let key = random_token();
    let deadline = Utc::now().timestamp() + REGISTER_TTL_SECS;
    match app.db.set_registration_window(&key, deadline) {
        Ok(()) => Json(json!({
            "register_key": key,
            "register_left": REGISTER_TTL_SECS,
        }))
        .into_response(),
        Err(err) => fail(err),
    }
}

pub async fn close_register(_: Admin, State(app): State<Shared>) -> Response {
    match app.db.set_registration_window("", 0) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => fail(err),
    }
}

fn is_mute_only(patch: &NodePatch) -> bool {
    matches!(
        patch,
        NodePatch {
            mute_until: Some(_),
            name: None, public: None, price: None, currency: None, billing_cycle: None,
            expires_at: None, remark: None, public_remark: None, traffic_limit: None,
            traffic_base: None, traffic_mode: None, traffic_reset_day: None,
            traffic_reset_time: None, billing_timezone: None, notify: None,
            country_pin: None, ipv4_pin: None, ipv6_pin: None, group: None,
            watch_targets: None, probe_extra: None,
        }
    )
}

pub async fn update_node_as(
    actor: OperatorUser,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: Result<Json<NodePatch>, JsonRejection>,
) -> Response {
    let Ok(Json(mut patch)) = body else {
        return bad("节点数据格式不对");
    };
    if actor.0.role != "admin" {
        if !is_mute_only(&patch) {
            return answer(StatusCode::FORBIDDEN, "运维账号仅允许修改节点维护静默状态");
        }
        return operator_mute(&app, &actor, &[id], patch.mute_until, false);
    }
    if let Some(msg) = patch_error(&mut patch) {
        return bad(msg);
    }
    let notify_agent = patch.watch_targets.is_some() || patch.probe_extra.is_some();
    match app.db.update_node(id, &patch) {
        Ok(true) => {
            if notify_agent {
                agent_ws::push_node_config(&app, &[id]);
            }
            invalidate_snapshot(&app);
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => no_such_node(),
        Err(err) => fail(err),
    }
}

const MISSING_BATCH_NODE: &str = "有节点已被删除，没有做任何修改；刷新后重新选择";

fn operator_mute(
    app: &Shared,
    actor: &OperatorUser,
    ids: &[i64],
    until: Option<i64>,
    batch: bool,
) -> Response {
    use db::MuteResult::*;
    match app.db.mute_as_operator(&actor.0, ids, until) {
        Ok(Updated) => {
            invalidate_snapshot(app);
            let mut reply = json!({ "ok": true });
            if batch {
                reply["affected"] = ids.len().into();
            }
            Json(reply).into_response()
        }
        Ok(NotFound) if batch => answer(StatusCode::NOT_FOUND, MISSING_BATCH_NODE),
        Ok(NotFound) => no_such_node(),
        Ok(OutsideScope) => {
            let msg = if batch {
                "包含未授权分组的节点，拒绝批量操作"
            } else {
                "无权操作未授权分组的节点"
            };
            answer(StatusCode::FORBIDDEN, msg)
        }
        Ok(MissingTime) => bad("请指定维护截止时间"),
        Ok(NegativeTime) => bad("维护截止时间不能是负数"),
        Err(err) => fail(err),
    }
}

fn normalize_selection(ids: &mut Vec<i64>) -> bool {
    ids.sort_unstable();
    ids.dedup();
    !ids.is_empty()
}

fn save_batch_patch(app: &Shared, ids: &[i64], mut patch: NodePatch, reply: serde_json::Value) -> Response {
    if let Some(msg) = patch_error(&mut patch) {
        return bad(msg);
    }
    match app.db.update_nodes(ids, &patch) {
        Ok(true) => {
            if patch.watch_targets.is_some() || patch.probe_extra.is_some() {
                agent_ws::push_node_config(app, ids);
            }
            invalidate_snapshot(app);
            Json(reply).into_response()
        }
        Ok(false) => answer(StatusCode::NOT_FOUND, MISSING_BATCH_NODE),
        Err(err) => fail(err),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct BatchPatch {
    group: Option<String>,
    notify: Option<bool>,
}

#[derive(Deserialize)]
pub struct NodeBatch {
    ids: Vec<i64>,
    #[serde(default)]
    patch: BatchPatch,
}

pub async fn update_nodes(
    _: Admin,
    State(app): State<Shared>,
    body: Result<Json<NodeBatch>, JsonRejection>,
) -> Response {
    let Ok(Json(NodeBatch { mut ids, patch })) = body else {
        return bad("批量修改只支持分组和通知");
    };
    if !normalize_selection(&mut ids) {
        return bad("没有选中节点");
    }
    let changes = NodePatch {
        group: patch.group,
        notify: patch.notify,
        ..Default::default()
    };
    save_batch_patch(&app, &ids, changes, json!({ "updated": ids.len() }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BatchFields {
    public: Option<bool>,
    group: Option<String>,
    notify: Option<bool>,
    billing_cycle: Option<String>,
    currency: Option<String>,
    price: Option<f64>,
    traffic_limit: Option<i64>,
    traffic_mode: Option<String>,
    traffic_reset_day: Option<u32>,
    traffic_base: Option<u32>,
    mute_until: Option<i64>,
    watch_targets: Option<String>,
    probe_extra: Option<i64>,
    task_ids: Vec<i64>,
}

#[derive(Deserialize)]
pub struct BatchActionRequest {
    ids: Vec<i64>,
    action: String,
    #[serde(flatten)]
    f: BatchFields,
}

fn forget_nodes(app: &Shared, ids: &[i64]) {
    {
        let mut agents = app.agents.write().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            agents.remove(id);
        }
    }
    {
        let mut readings = db::lock(&app.readings);
        for id in ids {
            readings.remove(id);
            agent_ws::forget_locate(*id);
        }
    }
    invalidate_snapshot(app);
}

async fn batch_delete_nodes(app: Shared, ids: Vec<i64>) -> Response {
    let hub = app.clone();
    let res = tokio::task::spawn_blocking(move || {
        hub.db.delete_nodes(&ids).map(|count| (ids, count))
    }).await;
    match res.map_err(anyhow::Error::from).and_then(|r| r) {
        Ok((ids, affected)) => {
            forget_nodes(&app, &ids);
            Json(json!({ "ok": true, "affected": affected })).into_response()
        }
        Err(err) => fail(err),
    }
}

async fn batch_reprobe_nodes(app: Shared, ids: Vec<i64>) -> Response {
    if ids.len() > 64 {
        return bad("单次最多同时重测 64 台节点");
    }
    let hub_check = app.clone();
    let present_ids = match tokio::task::spawn_blocking(move || hub_check.db.present_nodes(&ids))
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r)
    {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => return answer(StatusCode::NOT_FOUND, "选中的节点不存在或已被删除"),
        Err(err) => return fail(err),
    };

    let agent_notified = agent_ws::push_reprobe(&app, &present_ids);
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let mut handles = Vec::with_capacity(present_ids.len());
    for id in present_ids.iter().copied() {
        let hub = app.clone();
        let gate = Arc::clone(&sem);
        handles.push(tokio::spawn(async move {
            let _permit = gate.acquire_owned().await.ok();
            agent_ws::refresh_node_rir_country(&hub, id).await.is_some()
        }));
    }
    let mut rir_updated = 0usize;
    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        for handle in handles {
            if matches!(handle.await, Ok(true)) {
                rir_updated += 1;
            }
        }
    })
    .await;
    invalidate_snapshot(&app);
    Json(json!({
        "ok": true,
        "affected": present_ids.len(),
        "rir_updated": rir_updated,
        "agent_notified": agent_notified,
    }))
    .into_response()
}

pub async fn batch_nodes_as(
    actor: OperatorUser,
    State(app): State<Shared>,
    body: Result<Json<BatchActionRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(mut req)) = body else {
        return bad("批量操作请求格式不对");
    };
    if !normalize_selection(&mut req.ids) {
        return bad("没有选中节点");
    }
    if actor.0.role != "admin" {
        if req.action != "set_mute" {
            return answer(StatusCode::FORBIDDEN, "运维账号仅允许批量修改维护静默状态");
        }
        return operator_mute(&app, &actor, &req.ids, req.f.mute_until, true);
    }

    match req.action.as_str() {
        "delete" => return batch_delete_nodes(app, req.ids).await,
        "bind_ping_tasks" | "unbind_ping_tasks" => {
            let bind = req.action == "bind_ping_tasks";
            if req.ids.len() > 256 {
                return bad("单次批量绑定最多选择 256 台节点");
            }
            let mut task_ids = req.f.task_ids;
            if !normalize_selection(&mut task_ids) || task_ids.len() > 256 {
                return bad("请选择 1 到 256 个探测任务");
            }
            let (db_ids, hub) = (req.ids, app.clone());
            let res = tokio::task::spawn_blocking(move || hub.db.batch_bind_ping_tasks(&db_ids, &task_ids, bind)).await;
            return match res.map_err(anyhow::Error::from).and_then(|r| r) {
                Ok(affected) => {
                    agent_ws::push_ping_tasks(&app, None);
                    invalidate_snapshot(&app);
                    Json(json!({ "ok": true, "affected": affected })).into_response()
                }
                Err(err) => fail(err),
            };
        }
        "reprobe" => return batch_reprobe_nodes(app, req.ids).await,
        _ => {}
    }

    let f = req.f;
    let patch = match req.action.as_str() {
        "set_public" => match f.public {
            Some(v) => NodePatch { public: Some(v), ..Default::default() },
            None => return bad("请指定公开状态"),
        },
        "set_group" => NodePatch { group: Some(f.group.unwrap_or_default()), ..Default::default() },
        "set_notify" => match f.notify {
            Some(v) => NodePatch { notify: Some(v), ..Default::default() },
            None => return bad("请指定通知开关"),
        },
        "set_billing" => {
            if f.billing_cycle.is_none() && f.currency.is_none() && f.price.is_none()
                && f.traffic_limit.is_none() && f.traffic_mode.is_none()
                && f.traffic_reset_day.is_none() && f.traffic_base.is_none()
            {
                return bad("请指定要修改的计费或流量字段");
            }
            NodePatch {
                billing_cycle: f.billing_cycle, currency: f.currency, price: f.price,
                traffic_limit: f.traffic_limit, traffic_mode: f.traffic_mode,
                traffic_reset_day: f.traffic_reset_day, traffic_base: f.traffic_base,
                ..Default::default()
            }
        }
        "set_mute" => match f.mute_until {
            Some(ts) => NodePatch { mute_until: Some(ts), ..Default::default() },
            None => return bad("请指定维护截止时间"),
        },
        "set_probe_config" | "set_probe" => {
            if f.watch_targets.is_none() && f.probe_extra.is_none() {
                return bad("请指定服务监控目标或扩展探测开关");
            }
            NodePatch { watch_targets: f.watch_targets, probe_extra: f.probe_extra, ..Default::default() }
        }
        _ => return bad("不支持的批量操作"),
    };

    save_batch_patch(&app, &req.ids, patch, json!({ "ok": true, "affected": req.ids.len() }))
}

#[derive(Deserialize)]
pub struct Order {
    pub(crate) ids: Vec<i64>,
}

pub async fn reorder_nodes(_: Admin, State(app): State<Shared>, Json(order): Json<Order>) -> Response {
    match app.db.reorder_nodes(&order.ids) {
        Ok(()) => {
            invalidate_snapshot(&app);
            Json(json!({ "ok": true })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn delete_node(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    match app.db.delete_node(id) {
        Ok(true) => {}
        Ok(false) => return no_such_node(),
        Err(err) => return fail(err),
    }
    forget_nodes(&app, &[id]);
    Json(json!({ "ok": true })).into_response()
}

pub async fn reset_token(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    let token = random_token();
    match app.db.reset_token(id, &token) {
        Ok(true) => {}
        Ok(false) => return no_such_node(),
        Err(err) => return fail(err),
    }
    app.agents.write().unwrap_or_else(|e| e.into_inner()).remove(&id);
    invalidate_snapshot(&app);
    Json(json!({ "token": token })).into_response()
}

pub async fn node_token(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    match app.db.node(id) {
        Ok(Some(node)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "token": node.token })),
        )
            .into_response(),
        Ok(None) => no_such_node(),
        Err(err) => fail(err),
    }
}

pub async fn patch_traffic(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(patch): Json<TrafficPatch>,
) -> Response {
    if [patch.total_rx, patch.total_tx, patch.month_rx, patch.month_tx]
        .into_iter()
        .flatten()
        .any(|v| v < 0)
    {
        return bad("流量不能是负数");
    }
    match app.db.set_traffic(id, &patch) {
        Ok(true) => {
            invalidate_snapshot(&app);
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => no_such_node(),
        Err(err) => fail(err),
    }
}
