//! Public status pages, custom-domain resolution, RSS feeds, incidents, and webhook subscribers.

use crate::api::endpoint::*;
use std::collections::HashSet;
use std::sync::OnceLock;

use chrono::DateTime;

use super::reply;
use super::guard::{
    answer, bad, fail, is_foreign_origin, parse_host_port, with_public_cors, Admin, ViewerUser,
    HISTORY_GATE,
};
use super::views::export_fleet;
use crate::auth::client_ip;
use crate::db::{IncidentInput, IncidentRow, StatusPageInput, StatusPageRow};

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

use crate::db::deser_id_list;

pub async fn public_incidents((State(app), headers): SiteRequest) -> Response {
    let authed_same_origin = !is_foreign_origin(&headers) && ViewerUser::from_headers(&app, &headers).is_some();
    if !authed_same_origin && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let incidents = app.db.public_incidents(None, Utc::now().timestamp());
    with_public_cors(reply::field("incidents", incidents))
}

fn published_page(app: &App, raw: &str) -> Result<StatusPageRow, Response> {
    let slug = raw.trim().to_ascii_lowercase();
    let missing = || with_public_cors(answer(StatusCode::NOT_FOUND, "状态页不存在"));
    if !is_valid_slug(&slug) {
        return Err(missing());
    }
    app.db.status_page_by_slug(&slug)
        .map_err(|e| with_public_cors(fail(e)))?
        .ok_or_else(missing)
}

pub async fn public_status_page(State(app): State<Shared>, Path(raw_slug): Path<String>) -> Response {
    let page = match published_page(&app, &raw_slug) {
        Ok(page) => page,
        Err(response) => return response,
    };

    let sampled = Utc::now();
    let now_ts = sampled.timestamp();
    let incidents = match app.db.public_incidents(Some(&page.slug), now_ts) {
        Ok(rows) => rows,
        Err(err) => return with_public_cors(fail(err)),
    };
    let selected = match app.db.page_nodes(&page.node_ids, &page.groups) {
        Ok(nodes) => nodes,
        Err(err) => return with_public_cors(fail(err)),
    };
    let fleet = export_fleet(&app, sampled, &selected, page.show_hardware);
    // Do not retain the full DB rows across a potentially slow matrix query.
    let selected_ids = (page.show_matrix && !selected.is_empty())
        .then(|| selected.iter().map(|node| node.id).collect::<HashSet<_>>());
    drop(selected);
    let matrix = match selected_ids {
        Some(ids) => page_matrix(&app, now_ts, ids).await,
        None => Value::Null,
    };
    let watches = app.db.domain_watches().unwrap_or_default();
    let domain_watches = watches.into_iter().map(DomainStatus::from).collect();

    #[derive(Serialize)]
    struct PublicStatus {
        domain_watches: Vec<DomainStatus>,
        fleet_sla_30d: Option<f64>,
        incidents: Vec<IncidentRow>,
        matrix: Value,
        nodes: Vec<Box<serde_json::value::RawValue>>,
        page: Value,
    }

    with_public_cors(Json(PublicStatus {
        domain_watches,
        fleet_sla_30d: fleet.totals.rounded_sla(),
        incidents,
        matrix,
        nodes: fleet.nodes,
        page: json!({
            "id": page.id,
            "slug": page.slug,
            "title": page.title,
            "subtitle": page.subtitle,
            "logo_url": page.logo_url,
            "custom_domain": page.custom_domain,
            "show_hardware": page.show_hardware,
            "show_matrix": page.show_matrix,
        }),
    }))
}

async fn page_matrix(hub: &Shared, at: i64, ids: HashSet<i64>) -> Value {
    let Ok(_permit) = HISTORY_GATE.try_acquire() else { return Value::Null };
    let read = hub.db_task(move |db| db.latency_matrix_filtered(24, false, at, Some(&ids)));
    read.await.unwrap_or(Value::Null)
}

#[derive(Serialize)]
struct DomainStatus {
    cert_days: Option<i64>,
    chain_ok: Option<bool>,
    dns_ok: Option<bool>,
    domain: String,
    domain_days: Option<i64>,
    id: i64,
    last_check_at: i64,
    name: String,
    ok: bool,
    port: u16,
}

impl From<crate::db::DomainWatchRow> for DomainStatus {
    fn from(row: crate::db::DomainWatchRow) -> Self {
        let ok = row.healthy();
        let crate::db::DomainWatchRow {
            cert_days, chain_ok, dns_ok, domain, domain_days, id, last_check_at, name, port, ..
        } = row;
        Self { cert_days, chain_ok, dns_ok, domain, domain_days, id, last_check_at, name, ok, port }
    }
}

pub async fn status_page_by_host((State(app), headers): SiteRequest) -> Response {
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
    (State(app), headers): SiteRequest,
    Path(raw_slug): Path<String>,
) -> Response {
    let page = match published_page(&app, &raw_slug) {
        Ok(page) => page,
        Err(response) => return response,
    };
    let incidents = match app.db.public_incidents(Some(&page.slug), Utc::now().timestamp()) {
        Ok(rows) => rows,
        Err(err) => return with_public_cors(fail(err)),
    };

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
    with_public_cors(([(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")], feed))
}

pub type StatusPageBody = StatusPageInput;

fn caption(text: &str, max: usize, required: bool, error: &'static str) -> Result<String, &'static str> {
    let trimmed = text.trim();
    if (required && trimmed.is_empty()) || trimmed.chars().count() > max || trimmed.chars().any(char::is_control) {
        return Err(error);
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_status_page(raw: StatusPageBody) -> Result<StatusPageInput, &'static str> {
    let slug = raw.slug.trim().to_ascii_lowercase();
    if !is_valid_slug(&slug) {
        return Err("状态页路径 slug 只能包含小写字母、数字和连字符（1-48 位，首字符为字母或数字）");
    }
    let title = caption(&raw.title, 80, true, "状态页标题不能为空，最多 80 个字，且不能含控制字符")?;
    let subtitle = caption(&raw.subtitle, 200, false, "状态页副标题最多 200 个字，不能含控制字符")?;
    let logo_url = raw.logo_url.trim();
    let allowed_logo = logo_url.is_empty()
        || (logo_url.starts_with('/') && !logo_url.starts_with("//"))
        || ["https://", "data:image/png;base64,", "data:image/jpeg;base64,", "data:image/webp;base64,"]
            .iter().any(|prefix| logo_url.starts_with(prefix));
    if !allowed_logo || logo_url.len() > 2048 || logo_url.chars().any(char::is_control) {
        return Err("Logo 地址必须是 https:// 链接、站内相对路径或 PNG/JPEG/WebP 图标");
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
    let groups = raw.groups.as_deref().map(|csv| {
        csv.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(",")
    });
    if groups.as_ref().is_some_and(|g| g.len() > 512 || g.chars().any(char::is_control)) {
        return Err("状态页分组列表过长或包含控制字符");
    }
    if raw.node_ids.as_ref().is_some_and(|ids| ids.len() > 500) {
        return Err("单个状态页最多关联 500 个指定节点");
    }
    Ok(StatusPageInput {
        slug,
        title,
        subtitle,
        logo_url: logo_url.to_owned(),
        groups,
        custom_domain,
        ..raw
    })
}

// Both resources share the response contract. Validate once and never
// publish an incident on a failed insert or a missing update target.
macro_rules! publication {
    ($label:literal, $key:literal,
     list $list:ident => $query:ident,
     delete $delete:ident => $remove:ident,
     save $save:ident($body:ty) => $validate:ident, $create:ident, $update:ident
     $(, after |$app:ident, $event:ident| $notify:expr)?) => {
        pub async fn $list(Admin(app): Admin) -> Response {
            reply::field($key, app.db.$query())
        }

        pub async fn $delete(Admin(app): Admin, Path(id): Path<i64>) -> Response {
            super::changed(app.db.$remove(id), Some(concat!($label, "不存在")))
        }

        pub async fn $save(
            Admin(app): Admin,
            target: Option<Path<i64>>,
            request: super::BodyResult<$body>,
        ) -> Response {
            let Ok(Json(payload)) = request else {
                return bad(concat!($label, "参数格式不对"));
            };
            let input = match $validate(payload) {
                Ok(input) => input,
                Err(reason) => return bad(reason),
            };
            let id = match target {
                Some(Path(id)) => match app.db.$update(id, &input) {
                    Ok(true) => id,
                    other => return super::changed(other, Some(concat!($label, "不存在"))),
                },
                None => match app.db.$create(&input) {
                    Ok(id) => id,
                    Err(error) => return fail(error),
                },
            };
            $(
                let ($app, $event) = (app, input);
                $notify;
            )?
            super::saved(id)
        }
    };
}

publication! {
    "状态页", "pages",
    list admin_list_status_pages => status_pages,
    delete admin_delete_status_page => delete_status_page,
    save admin_save_status_page(StatusPageBody) => validate_status_page, create_status_page, update_status_page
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
    let title = caption(&raw.title, 120, true, "事件标题不能为空，最多 120 个字，不能含控制字符")?;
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
        "watching" => "watching",
        "scheduled" | "maintenance" => "scheduled",
        "resolved" => "resolved",
        _ => return Err("事件状态只能是 investigating、identified、watching、scheduled 或 resolved"),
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

publication! {
    "事件", "incidents",
    list admin_list_incidents => incidents,
    delete admin_delete_incident => delete_incident,
    save admin_save_incident(IncidentBody) => validate_incident, create_incident, update_incident,
    after |app, event| crate::notify::fanout_incident(
        app, event.page_slug, event.title, event.status, event.severity, event.body,
    )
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
    (State(app), ConnectInfo(peer), headers): PeerRequest,
    Path(raw_slug): Path<String>,
    body: super::BodyResult<StatusSubscribeBody>,
) -> Response {
    let slug = match published_page(&app, &raw_slug) {
        Ok(page) => page.slug,
        Err(response) => return response,
    };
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
    let saved = app.db.create_status_subscriber_from_client(&slug, kind, target, ip);
    with_public_cors(saved.map_or_else(fail, super::saved))
}

pub async fn admin_list_status_subscribers(Admin(app): Admin) -> Response {
    reply::field("subscribers", app.db.status_subscribers(None))
}

pub async fn admin_delete_status_subscriber(
    Admin(app): Admin,
    Path(id): Path<i64>,
) -> Response {
    crate::api::changed(app.db.delete_status_subscriber(id), Some("订阅记录不存在"))
}
