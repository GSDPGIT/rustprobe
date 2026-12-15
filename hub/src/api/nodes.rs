//! Fleet node CRUD, batch mutations, token lifecycle, and agent self-registration.

use crate::api::endpoint::*;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use super::reply;
use super::guard::{answer, bad, check_provisioning, fail, no_such_node, Admin, OperatorUser};
use super::views::invalidate_snapshot;
use crate::agent_ws;
use crate::auth::{client_ip, random_token};
use crate::db::{self, Node, NodePatch, TrafficPatch};
use crate::calendar_zone::Zone;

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

fn check_limits(day: Option<u32>, price: Option<f64>, cap: Option<i64>, base: Option<u32>) -> Option<&'static str> {
    let bad_day = day.is_some_and(|d| !(1..=31).contains(&d));
    let negative = price.is_some_and(|p| !p.is_finite() || p < 0.0) || cap.is_some_and(|limit| limit < 0);
    bad_day.then_some("流量重置日要在 1 到 31 之间")
        .or(negative.then_some("价格和流量上限不能是负数"))
        .or(base.filter(|b| !matches!(b, 1000 | 1024)).map(|_| "流量计量只能是 1000 或 1024"))
}

fn trim(text: &mut String) {
    let value = text.trim();
    if value.len() != text.len() { *text = value.to_owned(); }
}

fn clean_group(group: &mut String) -> Option<&'static str> {
    trim(group);
    (group.chars().count() > MAX_GROUP_CHARS || group.chars().any(char::is_control))
        .then_some("分组名最多 13 个字，不能含控制字符")
}

fn clean_name(name: &mut String) -> Option<&'static str> {
    trim(name);
    match name.chars().take(MAX_NAME_CHARS + 1).count() {
        0 => Some("请填写节点名称"),
        n if n > MAX_NAME_CHARS => Some("节点名称最多 64 个字"),
        _ => None,
    }
}

fn normalize_code(value: &mut String, len: usize, allow_blank: bool) -> bool {
    trim(value);
    value.make_ascii_uppercase();
    (allow_blank && value.is_empty()) || (value.len() == len && value.bytes().all(|b| b.is_ascii_uppercase()))
}

fn clean_billing(currency: Option<&mut String>, cycle: Option<&mut String>) -> Option<&'static str> {
    if currency.is_some_and(|code| !normalize_code(code, 3, false)) {
        return Some("货币要填三个字母的代码，如 USD、CNY、HKD");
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
        trim(name);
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
        let ok = match item.split_once(':') {
            Some(("port", port)) => port.parse::<u16>().is_ok_and(|p| p > 0),
            Some((kind, value)) if (1..=64).contains(&value.len()) => match kind {
                "proc" => !value.contains(['/', '\\']),
                "win_svc" | "systemd" => {
                    let extra = if kind == "systemd" { b'@' } else { b' ' };
                    value.bytes().all(|ch| ch == extra || ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
                }
                _ => false,
            },
            _ => false,
        };
        if !ok {
            return Some("服务监控目标格式应为 systemd:<单元>、proc:<进程名>、port:<端口> 或 win_svc:<服务名>");
        }
        normalized.push(item);
    }
    *targets = normalized.join(",");
    None
}

fn clean_manual_pins(patch: &mut NodePatch) -> Option<&'static str> {
    if patch.country_pin.as_mut().is_some_and(|cc| !normalize_code(cc, 2, true)) {
        return Some("国家要填两个字母的代码，留空则自动识别");
    }
    fn canonical(pin: &mut Option<String>, v6: bool, error: &'static str) -> Option<&'static str> {
        let value = pin.as_mut()?;
        trim(value);
        match value.parse::<IpAddr>() {
            Ok(addr) if addr.is_ipv6() == v6 => *value = addr.to_string(),
            _ if value.is_empty() => (),
            _ => return Some(error),
        }
        None
    }
    canonical(&mut patch.ipv4_pin, false, "IPv4 要填一个 IPv4 地址，或者留空")
        .or_else(|| canonical(&mut patch.ipv6_pin, true, "IPv6 要填一个 IPv6 地址，或者留空"))
}

pub(crate) fn patch_error(patch: &mut NodePatch) -> Option<&'static str> {
    let invalid = patch.name.as_mut().and_then(clean_name)
        .or_else(|| patch.group.as_mut().and_then(clean_group));
    if invalid.is_some() { return invalid; }
    if let Some(remark) = &mut patch.public_remark {
        trim(remark);
        if remark.chars().count() > MAX_PUBLIC_REMARK_CHARS || remark.chars().any(char::is_control) {
            return Some("公开备注最多 100 个字，不能含控制字符");
        }
    }
    if patch.mute_until.is_some_and(|ts| ts < 0) {
        return Some("维护截止时间不能是负数");
    }
    check_limits(patch.traffic_reset_day, patch.price, patch.traffic_limit, patch.traffic_base)
        .or_else(|| clean_billing(patch.currency.as_mut(), patch.billing_cycle.as_mut()))
        .or_else(|| clean_reset_schedule(patch.traffic_reset_time, patch.billing_timezone.as_mut()))
        .or_else(|| clean_manual_pins(patch))
        .or_else(|| clean_probe_settings(patch.watch_targets.as_mut(), patch.probe_extra))
}

pub fn unresolved_zones(app: &App) -> Vec<(String, Option<String>)> {
    let hub = app.db.get("timezone").map(|name| (name, None));
    let nodes = app.db.billing_zones().unwrap_or_default();
    let mut known = std::collections::HashMap::new();
    hub.into_iter().chain(nodes).filter(|(name, _)| {
        *known.entry(name.clone()).or_insert_with(|| Zone::parse(name).is_none())
    }).collect()
}

pub async fn create_node(
    Admin(app): Admin,
    headers: HeaderMap,
    body: super::BodyResult<Node>,
) -> Response {
    if let Err(msg) = check_provisioning(&app, &headers) {
        return answer(StatusCode::FORBIDDEN, msg);
    }
    let Ok(Json(mut node)) = body else {
        return bad("节点数据格式不对");
    };
    if let Some(msg) = clean_name(&mut node.name)
        .or_else(|| check_limits(
            Some(node.traffic_reset_day), Some(node.price), Some(node.traffic_limit), Some(node.traffic_base),
        ))
        .or_else(|| clean_group(&mut node.group))
        .or_else(|| clean_billing(Some(&mut node.currency), Some(&mut node.billing_cycle)))
        .or_else(|| clean_reset_schedule(Some(node.traffic_reset_time), Some(&mut node.billing_timezone)))
        .or_else(|| clean_probe_settings(Some(&mut node.watch_targets), Some(node.probe_extra)))
    {
        return bad(msg);
    }
    let token = random_token();
    reply::field("id", app.db.create_node(&node, &token).inspect(|_| invalidate_snapshot(&app)))
}

pub(crate) fn left_of(deadline: i64, now: i64) -> i64 {
    let remaining = deadline.saturating_sub(now);
    if remaining > REGISTER_TTL_SECS + REGISTER_CLOCK_SKEW_SECS {
        0
    } else {
        remaining.clamp(0, REGISTER_TTL_SECS)
    }
}

fn script_error(err: impl Into<anyhow::Error>) -> Response {
    warn!("registration failed: {:#}", err.into());
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the hub hit an internal error; its log has the details",
    )
}

pub async fn agent_register(
    (State(app), ConnectInfo(peer), headers): PeerRequest,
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

pub async fn open_register(Admin(app): Admin, headers: HeaderMap) -> Response {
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

pub async fn close_register(Admin(app): Admin) -> Response {
    super::reply::empty(app.db.set_registration_window("", 0))
}

// Comparing to a minimal patch also denies newly introduced writable fields
// to operators, including the explicit null form of expires_at.
fn is_mute_only(patch: &NodePatch) -> bool {
    patch.mute_until.is_some()
        && *patch == NodePatch { mute_until: patch.mute_until, ..NodePatch::default() }
}

pub async fn update_node_as(
    actor: OperatorUser,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: super::BodyResult<NodePatch>,
) -> Response {
    let Ok(Json(patch)) = body else {
        return bad("节点数据格式不对");
    };
    if actor.0.role != "admin" {
        if !is_mute_only(&patch) {
            return answer(StatusCode::FORBIDDEN, "运维账号仅允许修改节点维护静默状态");
        }
        return operator_mute(&app, &actor, &[id], patch.mute_until, PatchReply::Single);
    }
    save_patch(&app, &[id], patch, PatchReply::Single)
}

const MISSING_BATCH_NODE: &str = "有节点已被删除，没有做任何修改；刷新后重新选择";

fn operator_mute(
    app: &Shared,
    actor: &OperatorUser,
    ids: &[i64],
    until: Option<i64>,
    reply: PatchReply,
) -> Response {
    use db::MuteResult::*;
    match app.db.mute_as_operator(&actor.0, ids, until) {
        Ok(Updated) => reply.saved(app, ids.len()),
        Ok(NotFound) => reply.missing(),
        Ok(OutsideScope) => answer(StatusCode::FORBIDDEN, match reply {
            PatchReply::Single => "无权操作未授权分组的节点",
            _ => "包含未授权分组的节点，拒绝批量操作",
        }),
        Ok(MissingTime) => bad("请指定维护截止时间"),
        Ok(NegativeTime) => bad("维护截止时间不能是负数"),
        Err(err) => fail(err),
    }
}

fn selection(mut ids: Vec<i64>) -> Option<Vec<i64>> {
    ids.sort_unstable();
    ids.dedup();
    (!ids.is_empty()).then_some(ids)
}

enum PatchReply {
    Single,
    Updated,
    Affected,
}

impl PatchReply {
    fn missing(self) -> Response {
        match self {
            Self::Single => no_such_node(),
            _ => answer(StatusCode::NOT_FOUND, MISSING_BATCH_NODE),
        }
    }

    fn saved(self, app: &Shared, count: usize) -> Response {
        invalidate_snapshot(app);
        self.success(count)
    }

    fn success(self, count: usize) -> Response {
        match self {
            Self::Single => reply::ok(),
            Self::Updated => Json(json!({ "updated": count })).into_response(),
            Self::Affected => Json(json!({ "ok": true, "affected": count })).into_response(),
        }
    }
}

fn save_patch(app: &Shared, ids: &[i64], mut patch: NodePatch, format: PatchReply) -> Response {
    if let Some(msg) = patch_error(&mut patch) {
        return bad(msg);
    }
    match app.db.update_nodes(ids, &patch) {
        Ok(true) => {
            if patch.watch_targets.is_some() || patch.probe_extra.is_some() {
                agent_ws::push_node_config(app, ids);
            }
            format.saved(app, ids.len())
        }
        Ok(false) => format.missing(),
        Err(err) => fail(err),
    }
}

/// Both batch routes use the same sorted, nonempty selection. Parsing a
/// legacy patch remains strict; unrelated top-level keys are ignored.
#[derive(Deserialize)]
pub struct Selection<T> {
    ids: Vec<i64>,
    #[serde(flatten)]
    command: T,
}

impl<T> Selection<T> {
    fn read(body: super::BodyResult<Self>, invalid: &'static str) -> Result<(Vec<i64>, T), &'static str> {
        let Json(batch) = body.map_err(|_| invalid)?;
        let ids = selection(batch.ids).ok_or("没有选中节点")?;
        Ok((ids, batch.command))
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchPatch {
    group: Option<String>,
    notify: Option<bool>,
}

#[derive(Deserialize)]
pub struct Edit {
    #[serde(default)]
    patch: BatchPatch,
}

pub async fn update_nodes(Admin(app): Admin, body: super::BodyResult<Selection<Edit>>) -> Response {
    match Selection::read(body, "批量修改只支持分组和通知") {
        Ok((ids, edit)) => {
            let BatchPatch { group, notify } = edit.patch;
            let patch = NodePatch { group, notify, ..Default::default() };
            save_patch(&app, &ids, patch, PatchReply::Updated)
        }
        Err(reason) => bad(reason),
    }
}

// Each action lists exactly the columns it may update. Keep the wire types
// and the nonempty check together, including false and zero as valid edits.
macro_rules! batch_edits {
    ($($action:pat => $message:literal { $($field:ident: $kind:ty),+ $(,)? })+) => {
        #[derive(Default, Deserialize)]
        pub struct BatchFields {
            action: String,
            group: Option<String>,
            #[serde(default)]
            task_ids: Vec<i64>,
            $($($field: Option<$kind>,)+)+
        }

        impl BatchFields {
            fn patch(self, action: &str) -> Result<NodePatch, &'static str> {
                let mut patch = NodePatch::default();
                match action {
                    "set_group" => patch.group = Some(self.group.unwrap_or_default()),
                    $($action => {
                        if $(self.$field.is_none())&&+ {
                            return Err($message);
                        }
                        $(patch.$field = self.$field;)+
                    })+
                    _ => return Err("不支持的批量操作"),
                }
                Ok(patch)
            }
        }
    };
}

batch_edits! {
    "set_public" => "请指定公开状态" { public: bool }
    "set_notify" => "请指定通知开关" { notify: bool }
    "set_mute" => "请指定维护截止时间" { mute_until: i64 }
    "set_probe_config" | "set_probe" => "请指定服务监控目标或扩展探测开关" {
        watch_targets: String,
        probe_extra: i64,
    }
    "set_billing" => "请指定要修改的计费或流量字段" {
        billing_cycle: String,
        currency: String,
        price: f64,
        traffic_limit: i64,
        traffic_mode: String,
        traffic_reset_day: u32,
        traffic_base: u32,
    }
}

#[test]
fn batch_payloads_keep_distinct_field_rules() -> serde_json::Result<()> {
    let parse = serde_json::from_value::<Selection<Edit>>;
    assert!(parse(json!({"ids":[3], "patch":{"price":5}})).is_err());
    let legacy = parse(json!({"ids":[3,1,3], "patch":{"notify":false}}))?;
    let (ids, edit) = Selection::read(Ok(Json(legacy)), "bad").expect("valid patch");
    assert_eq!(ids, [1, 3]);
    assert_eq!(edit.patch.notify, Some(false));

    let action = serde_json::from_value::<Selection<BatchFields>>;
    assert!(action(json!({"ids":[3]})).is_err());
    let empty = action(json!({"ids":[], "action":"delete"}))?;
    assert!(Selection::read(Ok(Json(empty)), "bad").is_err());
    let command = action(json!({"ids":[3], "action":"set_mute", "mute_until":0}))?.command;
    assert_eq!(command.mute_until, Some(0));
    assert!(command.task_ids.is_empty());
    Ok(())
}

#[test]
fn batch_actions_only_apply_requested_columns() {
    let fields = || BatchFields { notify: Some(false), price: Some(0.0), ..Default::default() };
    assert!(fields().patch("set_public").is_err());
    assert!(fields().patch("set_notify").unwrap() == NodePatch { notify: Some(false), ..Default::default() });
    assert!(fields().patch("set_billing").unwrap() == NodePatch { price: Some(0.0), ..Default::default() });
}

fn forget_nodes(app: &Shared, ids: &[i64]) {
    {
        let mut agents = app.agents_mut();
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
    let deleted = app.db_task(move |db| db.delete_nodes(&ids).map(|count| (ids, count))).await;
    match deleted {
        Ok((ids, affected)) => {
            forget_nodes(&app, &ids);
            PatchReply::Affected.success(affected)
        }
        Err(err) => fail(err),
    }
}

async fn batch_reprobe_nodes(app: Shared, ids: Vec<i64>) -> Response {
    if ids.len() > 64 {
        return bad("单次最多同时重测 64 台节点");
    }
    let present_ids = match app.db_task(move |db| db.present_nodes(&ids)).await {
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
    body: super::BodyResult<Selection<BatchFields>>,
) -> Response {
    let (ids, mut fields) = match Selection::read(body, "批量操作请求格式不对") {
        Ok(parsed) => parsed,
        Err(reason) => return bad(reason),
    };
    let action = std::mem::take(&mut fields.action);
    if actor.0.role != "admin" {
        if action != "set_mute" {
            return answer(StatusCode::FORBIDDEN, "运维账号仅允许批量修改维护静默状态");
        }
        return operator_mute(&app, &actor, &ids, fields.mute_until, PatchReply::Affected);
    }

    match action.as_str() {
        "delete" => batch_delete_nodes(app, ids).await,
        "bind_ping_tasks" | "unbind_ping_tasks" => {
            let bind = action == "bind_ping_tasks";
            if ids.len() > 256 {
                return bad("单次批量绑定最多选择 256 台节点");
            }
            let Some(task_ids) = selection(fields.task_ids).filter(|tasks| tasks.len() <= 256) else {
                return bad("请选择 1 到 256 个探测任务");
            };
            let changes = app.db_task(move |db| db.batch_bind_ping_tasks(&ids, &task_ids, bind)).await;
            match changes {
                Ok(affected) => {
                    agent_ws::push_ping_tasks(&app, None);
                    PatchReply::Affected.saved(&app, affected)
                }
                Err(err) => fail(err),
            }
        }
        "reprobe" => batch_reprobe_nodes(app, ids).await,
        _ => match fields.patch(&action) {
            Ok(patch) => save_patch(&app, &ids, patch, PatchReply::Affected),
            Err(message) => bad(message),
        },
    }
}

#[derive(Deserialize)]
pub struct Order {
    pub(crate) ids: Vec<i64>,
}

pub async fn reorder_nodes(Admin(app): Admin, Json(order): Json<Order>) -> Response {
    reply::acknowledge(app.db.reorder_nodes(&order.ids).inspect(|_| invalidate_snapshot(&app)))
}

pub(super) fn node_lookup_error(app: &App, id: i64, missing: impl FnOnce() -> Response) -> Option<Response> {
    match app.db.contains_node(id) {
        Ok(true) => None,
        Ok(false) => Some(missing()),
        Err(error) => Some(fail(error)),
    }
}

pub async fn delete_node(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    node_change(app.db.delete_node(id), || {
        forget_nodes(&app, &[id]);
        reply::ok()
    })
}

fn node_change(result: anyhow::Result<bool>, success: impl FnOnce() -> Response) -> Response {
    match result {
        Ok(true) => success(),
        Ok(false) => no_such_node(),
        Err(err) => fail(err),
    }
}

pub async fn reset_token(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let token = random_token();
    node_change(app.db.reset_token(id, &token), || {
        app.agents_mut().remove(&id);
        invalidate_snapshot(&app);
        Json(json!({ "token": token })).into_response()
    })
}

pub async fn node_token(Admin(app): Admin, Path(id): Path<i64>) -> Response {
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
    Admin(app): Admin,
    Path(id): Path<i64>,
    Json(patch): Json<TrafficPatch>,
) -> Response {
    if patch.has_negative() {
        return bad("流量不能是负数");
    }
    node_change(app.db.set_traffic(id, &patch), || {
        invalidate_snapshot(&app);
        reply::ok()
    })
}
