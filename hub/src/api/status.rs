//! Public status pages, custom-domain resolution, RSS feeds, incidents, and webhook subscribers.

use crate::api::endpoint::*;
use std::{collections::HashSet, sync::OnceLock};

use chrono::DateTime;

use super::reply;
use super::guard::{
    answer, bad, caption, fail, is_foreign_origin, parse_host_port, with_public_cors, Admin, ViewerUser,
    HISTORY_GATE,
};
use super::views::export_fleet;
use crate::{
    auth::client_ip,
    db::{IncidentInput, IncidentRow, StatusPageInput, StatusPageRow},
};

fn is_valid_slug(slug: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut bytes = slug.bytes();
    slug.len() <= 48 && !matches!(slug, "api" | "admin")
        && bytes.next().is_some_and(alnum) && bytes.all(|b| b == b'-' || alnum(b))
}

fn escape_xml(input: &str) -> String {
    reply::markup(input, "&apos;", |c| !c.is_control() || matches!(c, '\n' | '\t'))
}

pub async fn public_incidents((State(app), headers): SiteRequest) -> Response {
    let authed_same_origin = !is_foreign_origin(&headers) && ViewerUser::from_headers(&app, &headers).is_some();
    if !authed_same_origin && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let incidents = app.db.public_incidents(None, crate::unix_now());
    with_public_cors(reply::field("incidents", incidents))
}

fn public_failure(error: anyhow::Error) -> Response {
    with_public_cors(fail(error))
}

fn page_missing() -> Response {
    with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在"))
}

fn published_page(app: &App, raw: &str) -> ApiResult<StatusPageRow> {
    let slug = raw.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return Err(page_missing());
    }
    app.db.status_page_by_slug(&slug).map_err(public_failure)?.ok_or_else(page_missing)
}

pub async fn public_status_page(State(app): State<Shared>, Path(slug): Path<String>) -> ApiResult {
    let page = published_page(&app, &slug)?;
    render_page(&app, page).await
}

async fn render_page(app: &Shared, page: StatusPageRow) -> ApiResult {
    let sampled = Utc::now();
    let now_ts = sampled.timestamp();
    let incidents = app.db.public_incidents(Some(&page.slug), now_ts).map_err(public_failure)?;
    let selected = app.db.page_nodes(&page.node_ids, &page.groups).map_err(public_failure)?;
    let fleet = export_fleet(app, sampled, &selected, page.show_hardware);
    // Do not retain the full DB rows across a potentially slow matrix query.
    let selected_ids = (page.show_matrix && !selected.is_empty())
        .then(|| selected.iter().map(|(node, _)| node.id).collect::<HashSet<_>>());
    drop(selected);
    let matrix = match selected_ids {
        Some(ids) => page_matrix(app, now_ts, ids).await,
        None => Value::Null,
    };
    let watches = app.db.domain_watches().unwrap_or_default();
    let domain_watches = watches.into_iter().map(DomainStatus).collect();

    #[derive(Serialize)]
    struct PublicStatus {
        domain_watches: Vec<DomainStatus>,
        fleet_sla_30d: Option<f64>,
        incidents: Vec<IncidentRow>,
        matrix: Value,
        nodes: Vec<Box<serde_json::value::RawValue>>,
        page: PublishedPage,
    }

    Ok(with_public_cors(Json(PublicStatus {
        domain_watches,
        fleet_sla_30d: fleet.totals.rounded_sla(),
        incidents,
        matrix,
        nodes: fleet.nodes,
        page: PublishedPage(page),
    })))
}

async fn page_matrix(hub: &Shared, at: i64, ids: HashSet<i64>) -> Value {
    let Ok(_permit) = HISTORY_GATE.try_acquire() else { return Value::Null };
    let read = hub.db_task(move |db| db.latency_matrix(24, crate::db::ProbeScope::Selected(ids), at));
    read.await.unwrap_or(Value::Null)
}

// Closed allowlists, in wire order. Serialize straight from the records;
// neither the node selection nor internal DNS details belong on a public page.
macro_rules! published {
    ($view:ident($source:ty) { $($key:ident $(=> $method:ident)?),+ $(,)? }) => {
        struct $view($source);
        impl Serialize for $view {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                $(map.serialize_entry(stringify!($key), published!(@get self, $key $(, $method)?))?;)+
                map.end()
            }
        }
    };
    (@get $row:ident, $key:ident) => { &$row.0.$key };
    (@get $row:ident, $key:ident, $method:ident) => { &$row.0.$method() };
}

published!(PublishedPage(StatusPageRow) {
    custom_domain, id, logo_url, show_hardware, show_matrix, slug, subtitle, title
});

published!(DomainStatus(crate::db::DomainWatchRow) {
    cert_days, chain_ok, dns_ok, domain, domain_days, id, last_check_at, name, ok => healthy, port
});

pub async fn status_page_by_host((State(app), headers): SiteRequest) -> ApiResult {
    let raw = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let (host, _) = parse_host_port(raw);
    let clean = host.trim().trim_end_matches('.');
    let page = app.db.status_page_by_domain(clean).map_err(public_failure)?
        .ok_or_else(|| with_public_cors(answer(StatusCode::NOT_FOUND, "未绑定自定义域名状态页")))?;
    // Canonical rows are complete projections. Legacy slugs still go
    // through normalization and the same lookup as the public slug route.
    if !is_valid_slug(&page.slug) {
        return public_status_page(State(app), Path(page.slug)).await;
    }
    render_page(&app, page).await
}

pub async fn status_page_rss(
    (State(app), headers): SiteRequest,
    Path(raw_slug): Path<String>,
) -> ApiResult {
    let page = published_page(&app, &raw_slug)?;
    let incidents = app.db.public_incidents(Some(&page.slug), crate::unix_now()).map_err(public_failure)?;

    let base_url = if !app.web.site.is_empty() {
        app.web.site.trim_end_matches('/').to_owned()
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
    Ok(with_public_cors(([(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")], feed)))
}

pub(crate) fn validate_status_page(mut raw: StatusPageInput) -> Result<StatusPageInput, &'static str> {
    raw.slug = raw.slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&raw.slug) {
        return Err("状态页路径 slug 只能包含小写字母、数字和连字符（1-48 位，首字符为字母或数字）");
    }
    raw.title = caption(&raw.title, 80, true, "状态页标题不能为空，最多 80 个字，且不能含控制字符")?;
    raw.subtitle = caption(&raw.subtitle, 200, false, "状态页副标题最多 200 个字，不能含控制字符")?;
    super::trim(&mut raw.logo_url);
    let logo_url = &raw.logo_url;
    let allowed_logo = logo_url.is_empty()
        || (logo_url.starts_with('/') && !logo_url.starts_with("//"))
        || ["https://", "data:image/png;base64,", "data:image/jpeg;base64,", "data:image/webp;base64,"]
            .iter().any(|prefix| logo_url.starts_with(prefix));
    if !allowed_logo || logo_url.len() > 2048 || logo_url.chars().any(char::is_control) {
        return Err("Logo 地址必须是 https:// 链接、站内相对路径或 PNG/JPEG/WebP 图标");
    }
    raw.custom_domain = raw
        .custom_domain
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host = raw.custom_domain.as_str();
    if !host.is_empty() && (host.len() > 253 || !host.contains('.') ||
        !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))) {
        return Err("自定义域名格式不合法（请填写类似 status.example.com 的纯域名）");
    }
    raw.groups = raw.groups.as_deref().map(crate::normalized_groups);
    if raw.groups.as_ref().is_some_and(|g| g.len() > 512 || g.chars().any(char::is_control)) {
        return Err("状态页分组列表过长或包含控制字符");
    }
    if raw.node_ids.as_ref().is_some_and(|ids| ids.len() > 500) {
        return Err("单个状态页最多关联 500 个指定节点");
    }
    Ok(raw)
}

#[derive(Deserialize)]
pub(crate) struct StatusReview {
    pub revision: Option<String>,
}

// Keep the editor's comparison token out of public and feed projections.
#[derive(Serialize)]
struct Editable<T> {
    #[serde(flatten)]
    item: T,
    revision: String,
}

fn reviewed_rows<T>(items: anyhow::Result<Vec<T>>, revision: fn(&T) -> anyhow::Result<String>)
    -> anyhow::Result<Vec<Editable<T>>>
{
    items?.into_iter().map(|item| Ok(Editable { revision: revision(&item)?, item })).collect()
}

pub async fn admin_list_status_pages(Admin(app): Admin) -> Response {
    let rows = reviewed_rows(app.db.status_pages(), StatusPageRow::revision);
    ([(header::CACHE_CONTROL, "no-store")], reply::field("pages", rows)).into_response()
}

pub async fn admin_delete_status_page((Admin(app), Path(id)): AdminPath, Query(review): Query<StatusReview>) -> Response {
    super::changed(app.db.delete_status_page(id, review.revision.as_deref()), Some("状态页不存在"))
}

pub async fn admin_save_status_page(
    (Admin(app), target): AdminEdit, request: super::BodyResult<StatusPageInput>,
) -> ApiResult {
    let input = validate_status_page(reply::input(request, "状态页参数格式不对")?).map_err(bad)?;
    let id = match target {
        Some(Path(id)) => app.db.update_status_page(id, &input).map_err(fail)?
            .then_some(id).ok_or_else(|| super::guard::missing(Some("状态页不存在")))?,
        None => app.db.create_status_page(&input).map_err(fail)?,
    };
    Ok(super::saved(id))
}

fn validate_incident(mut raw: IncidentInput) -> Result<IncidentInput, &'static str> {
    raw.title = caption(&raw.title, 120, true, "事件标题不能为空，最多 120 个字，不能含控制字符")?;
    if raw.body.trim().is_empty() {
        raw.body = std::mem::take(&mut raw.message);
    }
    super::trim(&mut raw.body);
    let body = &raw.body;
    if body.chars().count() > 4000
        || body.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("事件详情最多 4000 个字，不能含非法控制字符");
    }
    raw.severity = match raw.severity.trim().to_ascii_lowercase().as_str() {
        "" | "warning" | "minor" => "warning",
        "info" | "notice" => "info",
        "critical" | "major" => "critical",
        "maintenance" => "maintenance",
        _ => return Err("事件级别只能是 info、warning、critical 或 maintenance"),
    }
    .to_owned();
    raw.status = match raw.status.trim().to_ascii_lowercase().as_str() {
        "" | "investigating" => "investigating",
        "identified" => "identified",
        "watching" => "watching",
        "scheduled" | "maintenance" => "scheduled",
        "resolved" => "resolved",
        _ => return Err("事件状态只能是 investigating、identified、watching、scheduled 或 resolved"),
    }
    .to_owned();
    raw.page_slug = raw.page_slug.trim().to_ascii_lowercase();
    if !raw.page_slug.is_empty() && !is_valid_slug(&raw.page_slug) {
        return Err("关联状态页 slug 格式不合法");
    }
    if raw.node_ids.as_ref().is_some_and(|ids| ids.len() > 500) {
        return Err("关联节点过多");
    }
    Ok(raw)
}

pub async fn admin_list_incidents(Admin(app): Admin) -> Response {
    let rows = reviewed_rows(app.db.incidents(), IncidentRow::revision);
    ([(header::CACHE_CONTROL, "no-store")], reply::field("incidents", rows)).into_response()
}

pub async fn admin_delete_incident((Admin(app), Path(id)): AdminPath, Query(review): Query<StatusReview>) -> Response {
    super::changed(app.db.delete_incident(id, review.revision.as_deref()), Some("事件不存在"))
}

pub async fn admin_save_incident(
    (Admin(app), target): AdminEdit, request: super::BodyResult<IncidentInput>,
) -> ApiResult {
    let event = validate_incident(reply::input(request, "事件参数格式不对")?).map_err(bad)?;
    let publication = app.db.save_incident(target.map(|Path(id)| id), &event).map_err(fail)?
        .ok_or_else(|| super::guard::missing(Some("事件不存在")))?;
    let id = publication.id;
    crate::notify::fanout_incident(app, publication, event);
    Ok(super::saved(id))
}

input_models! {
    pub(crate) StatusSubscribeBody {
        page_id: Option<i64>,
        kind: String => (default),
        target: String,
    }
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
    (State(app), ConnectInfo(peer), headers): PeerRequest,
    Path(raw_slug): Path<String>,
    body: super::BodyResult<StatusSubscribeBody>,
) -> ApiResult {
    let page = published_page(&app, &raw_slug)?;
    let raw = reply::input(body, "订阅参数格式不对").map_err(with_public_cors)?;
    if raw.page_id.is_some_and(|id| id != page.id) {
        return Err(with_public_cors(answer(StatusCode::CONFLICT, "状态页已变化，请刷新后再订阅")));
    }
    let kind_norm = raw.kind.trim().to_ascii_lowercase();
    let kind = if kind_norm.is_empty() { "webhook" } else { kind_norm.as_str() };
    if kind != "webhook" {
        return Err(with_public_cors(bad("目前仅支持 webhook 类型的故障通知订阅")));
    }
    let target = raw.target.trim();
    if target.len() > 1024 || crate::egress::public_https_url(target).is_none() {
        return Err(with_public_cors(bad("请输入合法的公网 HTTPS Webhook 地址")));
    }
    if !check_subscribe_rate(&app, &headers, peer.ip()) {
        return Err(with_public_cors(answer(StatusCode::TOO_MANY_REQUESTS, "订阅次数过多，请稍后再试")));
    }
    let ip = client_ip(&app, &headers, peer.ip());
    let saved = app.db.create_status_subscriber_from_client(&page.slug, Some(page.id), kind, target, ip);
    Ok(with_public_cors(super::saved(saved.map_err(public_failure)?)))
}

pub async fn admin_list_status_subscribers(Admin(app): Admin) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], reply::field("subscribers", app.db.subscriber_reviews())).into_response()
}

pub async fn admin_delete_status_subscriber(
    (Admin(app), Path(id)): AdminPath, Query(review): Query<StatusReview>,
) -> Response {
    crate::api::changed(app.db.delete_status_subscriber(id, review.revision.as_deref()), Some("订阅记录不存在"))
}
