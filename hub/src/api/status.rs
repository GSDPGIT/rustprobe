//! Public status pages, custom-domain resolution, RSS feeds, incidents, and webhook subscribers.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use super::guard::{
    answer, bad, fail, is_foreign_origin, parse_host_port, with_public_cors, Admin, ViewerUser,
    HISTORY_GATE,
};
use super::views::{build_node_view, cached_sla};
use crate::auth::client_ip;
use crate::db::{IncidentInput, StatusPageInput, Traffic};
use crate::{App, Shared};

fn is_valid_slug(slug: &str) -> bool {
    let raw = slug.as_bytes();
    if raw.is_empty() || raw.len() > 48 || matches!(slug, "api" | "admin") {
        return false;
    }
    let starts_ok = raw[0].is_ascii_lowercase() || raw[0].is_ascii_digit();
    starts_ok && raw.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars().filter(|&c| !c.is_control() || matches!(c, '\n' | '\t')) {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn deser_string_or_csv<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s),
        Some(Value::Array(items)) => {
            let joined: Vec<String> = items
                .into_iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_owned()))
                .filter(|s| !s.is_empty())
                .collect();
            Ok(joined.join(","))
        }
        _ => Err(serde::de::Error::custom("expected string or array of strings")),
    }
}

// Missing fields mean "leave targeting unchanged" on update. A supplied
// empty list (or null from older clients) still explicitly clears it.
fn provided_groups<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    deser_string_or_csv(d).map(Some)
}

fn deser_id_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<i64>>, D::Error> {
    let mut ids = match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => return Ok(Some(Vec::new())),
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
            .filter(|&id| id > 0)
            .collect::<Vec<_>>(),
        Some(Value::String(raw)) => raw
            .split(',')
            .filter_map(|part| part.trim().parse::<i64>().ok())
            .filter(|&id| id > 0)
            .collect::<Vec<_>>(),
        _ => return Err(serde::de::Error::custom("expected array of node ids or CSV string")),
    };
    ids.sort_unstable();
    ids.dedup();
    Ok(Some(ids))
}

fn default_show_matrix() -> bool {
    true
}

pub async fn public_incidents(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let authed_same_origin = !is_foreign_origin(&headers) && ViewerUser::from_headers(&app, &headers).is_some();
    if !authed_same_origin && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    match app.db.public_incidents(None, Utc::now().timestamp()) {
        Ok(list) => with_public_cors(Json(json!({ "incidents": list }))),
        Err(err) => with_public_cors(fail(err)),
    }
}

pub async fn public_status_page(State(app): State<Shared>, Path(raw_slug): Path<String>) -> Response {
    let slug = raw_slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在"));
    }
    let page = match app.db.status_page_by_slug(&slug) {
        Ok(Some(row)) => row,
        Ok(None) => return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在")),
        Err(err) => return with_public_cors(fail(err)),
    };

    let now = Utc::now();
    let now_ts = now.timestamp();
    let incidents = match app.db.public_incidents(Some(&page.slug), now_ts) {
        Ok(rows) => rows,
        Err(err) => return with_public_cors(fail(err)),
    };
    let all_nodes = match app.db.nodes() {
        Ok(list) => list,
        Err(err) => return with_public_cors(fail(err)),
    };

    let target_groups: Vec<&str> = page
        .groups
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let target_ids: HashSet<i64> = page.node_ids.iter().copied().collect();
    let include_all_public = target_groups.is_empty() && target_ids.is_empty();

    let traffic_map = app.db.all_traffic();
    let hub_zone = app.db.hub_zone();
    let sla_map = cached_sla(&app, now, &hub_zone);

    let (nodes_json, selected_ids, fleet_sla_30d) = {
        let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
        let zero = Traffic::default();
        let mut rendered = Vec::new();
        let mut ids = HashSet::new();
        let mut sla_total = 0.0_f64;
        let mut sla_samples = 0_usize;

        for node in &all_nodes {
            let group_hit = !node.group.is_empty()
                && target_groups.iter().any(|g| g.eq_ignore_ascii_case(&node.group));
            if !(node.public && (include_all_public || target_ids.contains(&node.id) || group_hit)) {
                continue;
            }
            ids.insert(node.id);
            let node_sla = sla_map.get(&node.id).copied().unwrap_or((None, None));
            if let Some(pct) = node_sla.0 {
                sla_total += pct;
                sla_samples += 1;
            }
            let mut view = build_node_view(
                node,
                agents.get(&node.id),
                traffic_map.get(&node.id).unwrap_or(&zero),
                node_sla,
                false,
                now,
                &hub_zone,
                None,
            );
            if !page.show_hardware {
                view.price = 0.0;
                view.currency = "";
                view.billing_cycle = "";
                view.expires_at = None;
                view.expires_in = None;
                view.cpu_name = "";
                view.os = "";
                view.kernel = "";
                view.virt = "";
                if let Some(mv) = &mut view.metrics {
                    mv.strip_hardware = true;
                }
            }
            if let Ok(val) = serde_json::to_value(&view) {
                rendered.push(val);
            }
        }
        let fleet_sla = if sla_samples > 0 {
            Some(((sla_total * 100.0) / sla_samples as f64).round() / 100.0)
        } else {
            None
        };
        (rendered, ids, fleet_sla)
    };

    let matrix = if page.show_matrix && !selected_ids.is_empty() {
        if let Ok(_permit) = HISTORY_GATE.try_acquire() {
            let hub = app.clone();
            tokio::task::spawn_blocking(move || {
                hub.db.latency_matrix_filtered(24, false, now_ts, Some(&selected_ids))
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    } else {
        Value::Null
    };

    let domain_watches: Vec<Value> = app
        .db
        .domain_watches()
        .unwrap_or_default()
        .into_iter()
        .map(|w| {
            let healthy = w.chain_ok.unwrap_or(true)
                && w.dns_ok.unwrap_or(true)
                && w.last_error.is_empty()
                && w.cert_days.is_none_or(|d| d > 0);
            json!({
                "id": w.id,
                "name": w.name,
                "domain": w.domain,
                "port": w.port,
                "cert_days": w.cert_days,
                "domain_days": w.domain_days,
                "chain_ok": w.chain_ok,
                "dns_ok": w.dns_ok,
                "ok": healthy,
                "last_check_at": w.last_check_at,
            })
        })
        .collect();

    with_public_cors(Json(json!({
        "page": {
            "id": page.id,
            "slug": page.slug,
            "title": page.title,
            "subtitle": page.subtitle,
            "logo_url": page.logo_url,
            "custom_domain": page.custom_domain,
            "show_hardware": page.show_hardware,
            "show_matrix": page.show_matrix,
        },
        "fleet_sla_30d": fleet_sla_30d,
        "nodes": nodes_json,
        "incidents": incidents,
        "domain_watches": domain_watches,
        "matrix": matrix,
    })))
}

pub async fn status_page_by_host(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let raw = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let (host, _) = parse_host_port(raw);
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "未绑定自定义域名状态页"));
    }
    match app.db.status_page_by_domain(&clean) {
        Ok(Some(page)) => public_status_page(State(app), Path(page.slug)).await,
        Ok(None) => with_public_cors(answer(StatusCode::NOT_FOUND, "未绑定自定义域名状态页")),
        Err(err) => with_public_cors(fail(err)),
    }
}

pub async fn status_page_rss(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
) -> Response {
    let slug = raw_slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在"));
    }
    let page = match app.db.status_page_by_slug(&slug) {
        Ok(Some(row)) => row,
        Ok(None) => return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在")),
        Err(err) => return with_public_cors(fail(err)),
    };
    let incidents = match app.db.public_incidents(Some(&page.slug), Utc::now().timestamp()) {
        Ok(rows) => rows,
        Err(err) => return with_public_cors(fail(err)),
    };

    let base_url = if !app.site.is_empty() {
        app.site.trim_end_matches('/').to_owned()
    } else if let Some(cfg) = app.db.get("site_url").filter(|s| !s.trim().is_empty()) {
        cfg.trim().trim_end_matches('/').to_owned()
    } else if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| !h.is_empty())
    {
        let scheme = if app.secure_cookies(&headers) { "https" } else { "http" };
        format!("{scheme}://{host}")
    } else {
        "https://localhost".to_owned()
    };

    let link = format!("{base_url}/s/{}", page.slug);
    let desc = if page.subtitle.trim().is_empty() {
        format!("{} 状态订阅", page.title)
    } else {
        page.subtitle.clone()
    };
    let mut items = String::new();
    for inc in &incidents {
        let pub_date = DateTime::from_timestamp(inc.created_at, 0)
            .unwrap_or_else(Utc::now)
            .to_rfc2822();
        items.push_str(&format!(
            "    <item>\n      <title>{}</title>\n      <link>{}</link>\n      <description>{}</description>\n      <pubDate>{}</pubDate>\n      <guid isPermaLink=\"false\">rustprobe-incident-{}-{}</guid>\n    </item>\n",
            escape_xml(&format!("[{} / {}] {}", inc.severity, inc.status, inc.title)),
            escape_xml(&link),
            escape_xml(&inc.body),
            pub_date,
            inc.id,
            inc.updated_at,
        ));
    }

    let feed = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\">\n  <channel>\n    <title>{}</title>\n    <link>{}</link>\n    <description>{}</description>\n    <lastBuildDate>{}</lastBuildDate>\n{}  </channel>\n</rss>\n",
        escape_xml(&page.title),
        escape_xml(&link),
        escape_xml(&desc),
        escape_xml(&Utc::now().to_rfc2822()),
        items,
    );
    with_public_cors(([(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")], feed))
}

#[derive(Deserialize)]
pub struct StatusPageBody {
    pub(crate) slug: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) subtitle: String,
    #[serde(default)]
    pub(crate) logo_url: String,
    #[serde(default)]
    pub(crate) custom_domain: String,
    #[serde(default, deserialize_with = "provided_groups")]
    pub(crate) groups: Option<String>,
    #[serde(default, deserialize_with = "deser_id_list")]
    pub(crate) node_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub(crate) show_hardware: bool,
    #[serde(default = "default_show_matrix")]
    pub(crate) show_matrix: bool,
}

pub(crate) fn validate_status_page(raw: StatusPageBody) -> Result<StatusPageInput, &'static str> {
    let slug = raw.slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return Err("状态页路径 slug 只能包含小写字母、数字和连字符（1-48 位，首字符为字母或数字）");
    }
    let title = raw.title.trim().to_owned();
    if title.is_empty() || title.chars().count() > 80 || title.chars().any(char::is_control) {
        return Err("状态页标题不能为空，最多 80 个字，且不能含控制字符");
    }
    let subtitle = raw.subtitle.trim().to_owned();
    if subtitle.chars().count() > 200 || subtitle.chars().any(char::is_control) {
        return Err("状态页副标题最多 200 个字，不能含控制字符");
    }
    let logo_url = raw.logo_url.trim().to_owned();
    if !logo_url.is_empty() {
        let allowed_logo = logo_url.len() <= 2048
            && !logo_url.chars().any(char::is_control)
            && (logo_url.starts_with("https://")
                || (logo_url.starts_with('/') && !logo_url.starts_with("//"))
                || logo_url.starts_with("data:image/png;base64,")
                || logo_url.starts_with("data:image/jpeg;base64,")
                || logo_url.starts_with("data:image/webp;base64,"));
        if !allowed_logo {
            return Err("Logo 地址必须是 https:// 链接、站内相对路径或 PNG/JPEG/WebP 图标");
        }
    }
    let custom_domain = raw
        .custom_domain
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !custom_domain.is_empty() {
        let ok = custom_domain.len() <= 253
            && custom_domain.contains('.')
            && !custom_domain.contains('/')
            && !custom_domain.contains(':')
            && custom_domain
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
        if !ok {
            return Err("自定义域名格式不合法（请填写类似 status.example.com 的纯域名）");
        }
    }
    let groups = raw
        .groups
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(",");
    if groups.len() > 512 || groups.chars().any(char::is_control) {
        return Err("状态页分组列表过长或包含控制字符");
    }
    if raw.node_ids.as_ref().is_some_and(|ids| ids.len() > 500) {
        return Err("单个状态页最多关联 500 个指定节点");
    }
    Ok(StatusPageInput {
        slug,
        title,
        subtitle,
        logo_url,
        groups: raw.groups.map(|_| groups),
        node_ids: raw.node_ids,
        show_hardware: raw.show_hardware,
        show_matrix: raw.show_matrix,
        custom_domain,
    })
}

pub async fn admin_list_status_pages(_: Admin, State(app): State<Shared>) -> Response {
    match app.db.status_pages() {
        Ok(pages) => Json(json!({ "pages": pages })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn admin_create_status_page(
    _: Admin,
    State(app): State<Shared>,
    body: Result<Json<StatusPageBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("状态页参数格式不对");
    };
    let input = match validate_status_page(raw) {
        Ok(v) => v,
        Err(msg) => return bad(msg),
    };
    match app.db.create_status_page(&input) {
        Ok(id) => Json(json!({ "ok": true, "id": id })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn admin_update_status_page(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: Result<Json<StatusPageBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("状态页参数格式不对");
    };
    let input = match validate_status_page(raw) {
        Ok(v) => v,
        Err(msg) => return bad(msg),
    };
    match app.db.update_status_page(id, &input) {
        Ok(true) => Json(json!({ "ok": true, "id": id })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "状态页不存在"),
        Err(err) => fail(err),
    }
}

pub async fn admin_delete_status_page(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.delete_status_page(id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "状态页不存在"),
        Err(err) => fail(err),
    }
}

#[derive(Deserialize)]
pub struct IncidentBody {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    page_slug: String,
    #[serde(default, deserialize_with = "deser_id_list")]
    node_ids: Option<Vec<i64>>,
}

fn validate_incident(raw: IncidentBody) -> Result<IncidentInput, &'static str> {
    let title = raw.title.trim().to_owned();
    if title.is_empty() || title.chars().count() > 120 || title.chars().any(char::is_control) {
        return Err("事件标题不能为空，最多 120 个字，不能含控制字符");
    }
    let body_src = if !raw.body.trim().is_empty() { raw.body } else { raw.message };
    let body = body_src.trim().to_owned();
    if body.chars().count() > 4000
        || body.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("事件详情最多 4000 个字，不能含非法控制字符");
    }
    let severity = match raw.severity.trim().to_ascii_lowercase().as_str() {
        "" | "warning" | "minor" => "warning",
        "info" | "notice" => "info",
        "critical" | "major" => "critical",
        "maintenance" => "maintenance",
        _ => return Err("事件级别只能是 info、warning、critical 或 maintenance"),
    }
    .to_owned();
    let status = match raw.status.trim().to_ascii_lowercase().as_str() {
        "" | "investigating" => "investigating",
        "identified" => "identified",
        "monitoring" => "monitoring",
        "scheduled" | "maintenance" => "scheduled",
        "resolved" => "resolved",
        _ => return Err("事件状态只能是 investigating、identified、monitoring、scheduled 或 resolved"),
    }
    .to_owned();
    let page_slug = raw.page_slug.trim().to_ascii_lowercase();
    if !page_slug.is_empty() && !is_valid_slug(&page_slug) {
        return Err("关联状态页 slug 格式不合法");
    }
    if raw.node_ids.as_ref().is_some_and(|ids| ids.len() > 500) {
        return Err("关联节点过多");
    }
    Ok(IncidentInput {
        title,
        body,
        severity,
        status,
        page_slug,
        node_ids: raw.node_ids,
    })
}

pub async fn admin_list_incidents(_: Admin, State(app): State<Shared>) -> Response {
    match app.db.incidents() {
        Ok(list) => Json(json!({ "incidents": list })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn admin_create_incident(
    _: Admin,
    State(app): State<Shared>,
    body: Result<Json<IncidentBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("事件参数格式不对");
    };
    let input = match validate_incident(raw) {
        Ok(v) => v,
        Err(msg) => return bad(msg),
    };
    match app.db.create_incident(&input) {
        Ok(id) => {
            crate::notify::fanout_incident(
                app.clone(),
                input.page_slug,
                input.title,
                input.status,
                input.severity,
                input.body,
            );
            Json(json!({ "ok": true, "id": id })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn admin_update_incident(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: Result<Json<IncidentBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("事件参数格式不对");
    };
    let input = match validate_incident(raw) {
        Ok(v) => v,
        Err(msg) => return bad(msg),
    };
    match app.db.update_incident(id, &input) {
        Ok(true) => {
            crate::notify::fanout_incident(
                app.clone(),
                input.page_slug,
                input.title,
                input.status,
                input.severity,
                input.body,
            );
            Json(json!({ "ok": true, "id": id })).into_response()
        }
        Ok(false) => answer(StatusCode::NOT_FOUND, "事件不存在"),
        Err(err) => fail(err),
    }
}

pub async fn admin_delete_incident(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.delete_incident(id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "事件不存在"),
        Err(err) => fail(err),
    }
}

#[derive(Deserialize)]
pub struct StatusSubscribeBody {
    #[serde(default)]
    pub(crate) kind: String,
    pub(crate) target: String,
}

fn check_subscribe_rate(app: &App, headers: &HeaderMap, peer_ip: std::net::IpAddr) -> bool {
    static GATE: OnceLock<crate::auth::Throttle> = OnceLock::new();
    GATE.get_or_init(Default::default)
        .allow_attempt(client_ip(app, headers, peer_ip))
}

pub async fn subscribe_status_page_preflight() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (header::ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS"),
            (header::ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type"),
        ],
    )
        .into_response()
}

pub async fn subscribe_status_page(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
    body: Result<Json<StatusSubscribeBody>, JsonRejection>,
) -> Response {
    let slug = raw_slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在"));
    }
    match app.db.status_page_by_slug(&slug) {
        Ok(Some(_)) => {}
        Ok(None) => return with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在")),
        Err(err) => return with_public_cors(fail(err)),
    }
    let Ok(Json(raw)) = body else {
        return with_public_cors(bad("订阅参数格式不对"));
    };
    let kind_norm = raw.kind.trim().to_ascii_lowercase();
    let kind = if kind_norm.is_empty() { "webhook" } else { kind_norm.as_str() };
    if kind != "webhook" {
        return with_public_cors(bad("目前仅支持 webhook 类型的故障通知订阅"));
    }
    let target = raw.target.trim();
    if target.len() > 1024 || crate::egress::public_https_url(target).is_none() {
        return with_public_cors(bad("请输入合法的公网 HTTPS Webhook 地址"));
    }
    if !check_subscribe_rate(&app, &headers, peer.ip()) {
        return with_public_cors(answer(StatusCode::TOO_MANY_REQUESTS, "订阅次数过多，请稍后再试"));
    }
    let ip = client_ip(&app, &headers, peer.ip());
    match app.db.create_status_subscriber_from_client(&slug, kind, target, ip) {
        Ok(id) => with_public_cors(Json(json!({ "ok": true, "id": id }))),
        Err(err) => with_public_cors(fail(err)),
    }
}

pub async fn admin_list_status_subscribers(_: Admin, State(app): State<Shared>) -> Response {
    match app.db.status_subscribers(None) {
        Ok(list) => Json(json!({ "subscribers": list })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn admin_delete_status_subscriber(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Response {
    match app.db.delete_status_subscriber(id) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => answer(StatusCode::NOT_FOUND, "订阅记录不存在"),
        Err(err) => fail(err),
    }
}
