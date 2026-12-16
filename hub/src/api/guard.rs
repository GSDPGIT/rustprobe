//! Request guards, RBAC extractors, origin enforcement, and response builders.

use super::endpoint::*;

use axum::{
    extract::{rejection::JsonRejection, FromRequestParts, Request},
    http::{request::Parts, HeaderValue, Method},
    middleware::Next,
};
use base64::{engine::general_purpose, Engine};

use crate::{auth::session_user, db::SessionMeta};

pub type BodyResult<T> = Result<Json<T>, JsonRejection>;

pub(crate) const INTERNAL: &str = "hub 内部出错，详细原因见 hub 日志";
pub(crate) const HISTORY_SLOTS: usize = 4;
pub(crate) static HISTORY_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(HISTORY_SLOTS);

const PROVISIONING_REFUSED: &str = "请通过 HTTPS 域名访问面板后添加或安装节点；\
     从隧道或回环地址进面板时，给 hub 加 --site 指定节点可达的域名；\
     --site 必须是 https:// 加域名，不能是 IP、不能带路径";

const ORIGIN_ABSENT: &str = "请求没有带 Origin 头。浏览器都会发送它，多半是反向代理清掉了\
     （例如 proxy_set_header Origin \"\"），去掉那一行后再试";

#[derive(Clone)]
struct AuthoredBody;

impl SessionMeta {
    pub(super) fn groups(&self) -> impl Iterator<Item = &str> {
        crate::csv_items(&self.allowed_groups)
    }

    pub fn allows_group(&self, group_name: &str) -> bool {
        let name = group_name.trim();
        self.role == "admin"
            || self.allowed_groups.trim().is_empty()
            || self.groups().any(|group| group == "*" || group.eq_ignore_ascii_case(name))
    }

    pub fn allowed_groups_list(&self) -> Vec<String> {
        self.groups().filter(|g| *g != "*").map(str::to_owned).collect()
    }
}

// Every extractor loads exactly one current session. Only the projection
// differs: an administrator gets the shared app, other callers keep metadata.
macro_rules! session_guard {
    (user $name:ident, $($policy:tt)+) => {
        #[derive(Debug, Clone)]
        pub struct $name(pub SessionMeta);
        session_guard!($name, $($policy)+);
    };
    ($name:ident, |$state:ident, $meta:ident| $project:expr) => {
        impl FromRequestParts<Shared> for $name {
            type Rejection = Response;

            async fn from_request_parts(parts: &mut Parts, $state: &Shared) -> Result<Self, Response> {
                let $meta = session_user($state, &parts.headers)
                    .ok_or_else(|| answer(StatusCode::UNAUTHORIZED, EXPIRED))?;
                $project
            }
        }
    };
}

pub struct Admin(pub Shared);

session_guard!(Admin, |app, meta| match meta.role.as_str() {
    "admin" => Ok(Admin(app.clone())),
    _ => Err(answer(StatusCode::FORBIDDEN, "当前账号权限不足（需要管理员权限）")),
});
session_guard!(user OperatorUser, |app, meta| match meta.role.as_str() {
    "admin" | "operator" => Ok(OperatorUser(meta)),
    _ => Err(answer(StatusCode::FORBIDDEN, "只读账号无权执行此操作")),
});
session_guard!(user ViewerUser, |app, meta| Ok(ViewerUser(meta)));

impl ViewerUser {
    pub fn from_headers(app: &App, headers: &HeaderMap) -> Option<Self> {
        (!is_foreign_origin(headers)).then_some(())?;
        session_user(app, headers).map(Self)
    }
}

pub(crate) fn parse_host_port(authority: &str) -> (&str, Option<u16>) {
    let trimmed = authority.trim();
    if let Some(after_open) = trimmed.strip_prefix('[') {
        if let Some((v6_body, tail)) = after_open.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|raw| raw.parse::<u16>().ok());
            let host = trimmed.get(..v6_body.len() + 2).unwrap_or(trimmed);
            return (host, port);
        }
    }
    match trimmed.rsplit_once(':') {
        Some((host, raw_port)) if !host.contains(':') => (host, raw_port.parse::<u16>().ok()),
        _ => (trimmed, None),
    }
}

fn web_origin(raw: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

pub(crate) fn origin_matches_host(origin: &str, host_hdr: &str) -> bool {
    let (name, port) = parse_host_port(host_hdr);
    web_origin(origin).is_some_and(|url| {
        let same_port = match port {
            Some(value) => url.port_or_known_default() == Some(value),
            None => url.port().is_none(),
        };
        same_port && !name.is_empty() && url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(name))
    })
}

pub(crate) fn is_foreign_origin(headers: &HeaderMap) -> bool {
    match (headers.get("sec-fetch-site"), headers.get(header::ORIGIN)) {
        (Some(site), _) => site != "same-origin",
        (_, Some(origin)) => {
            let host = headers.get(header::HOST).and_then(|raw| raw.to_str().ok());
            !origin.to_str().ok().zip(host).is_some_and(|(o, h)| origin_matches_host(o, h))
        }
        _ => false,
    }
}

pub(crate) fn is_cross_site_mutation(method: &Method, headers: &HeaderMap) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && is_foreign_origin(headers)
}

pub async fn same_origin_writes(req: Request, next: Next) -> Response {
    match is_cross_site_mutation(req.method(), req.headers()) {
        true => answer(StatusCode::FORBIDDEN, "请求来自其他网站，已拒绝"),
        false => next.run(req).await,
    }
}

pub(crate) fn with_public_cors(resp: impl IntoResponse) -> Response {
    let mut built = resp.into_response();
    built.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    built
}

fn authored(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut reply = (status, body).into_response();
    reply.extensions_mut().insert(AuthoredBody);
    reply
}

pub(crate) fn answer(status: StatusCode, message: impl Into<String>) -> Response {
    let body: String = message.into();
    authored(status, body)
}

pub(crate) fn json_answer(status: StatusCode, payload: Value) -> Response {
    authored(status, Json(payload))
}

pub(crate) fn fail(error: impl Into<anyhow::Error>) -> Response {
    let err = error.into();
    match err.downcast_ref::<crate::Shown>() {
        Some(problem) => {
            info!("request refused: {err:#}");
            bad(&problem.0)
        }
        None => {
            warn!("request failed: {err:#}");
            authored(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
        }
    }
}

pub(super) fn caption(text: &str, max: usize, required: bool, error: &'static str) -> Result<String, &'static str> {
    let trimmed = text.trim();
    if (required && trimmed.is_empty()) || trimmed.chars().enumerate().any(|(i, c)| i == max || c.is_control()) {
        return Err(error);
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn bad(message: &str) -> Response {
    authored(StatusCode::BAD_REQUEST, message.to_owned())
}

pub(super) const MISSING_NODE: &str = "节点不存在，可能已被删除";

pub(crate) fn no_such_node() -> Response {
    missing(Some(MISSING_NODE))
}

pub(crate) use super::reply::record as saved;

pub(super) fn missing(reason: Option<&str>) -> Response {
    let status = StatusCode::NOT_FOUND;
    reason.map_or_else(|| status.into_response(), |msg| answer(status, msg))
}

// Preserve the difference between empty legacy 404s and authored messages.
// The callback publishes cache updates only after a committed change.
pub(super) fn on_change(
    result: anyhow::Result<bool>, reason: Option<&str>, success: impl FnOnce() -> Response,
) -> Response {
    result.map_or_else(fail, |applied| match applied {
        true => success(),
        false => missing(reason),
    })
}

pub(crate) fn updated(result: anyhow::Result<bool>, id: i64, reason: &str) -> Response {
    on_change(result, Some(reason), || saved(id))
}

pub(crate) fn changed(result: anyhow::Result<bool>, reason: Option<&str>) -> Response {
    on_change(result, reason, super::reply::ok)
}

const EXPIRED: &str = "登录已失效，请重新登录";

// No fallback for successful or explicitly authored responses. Replacing
// a body preserves the original status, extensions and non-entity headers.
fn error_text(code: StatusCode) -> Option<&'static str> {
    match code {
        StatusCode::UNAUTHORIZED => Some(EXPIRED),
        StatusCode::NOT_FOUND => Some("请求的内容不存在"),
        StatusCode::PAYLOAD_TOO_LARGE => Some("提交的内容过大"),
        other if other.is_server_error() => Some(INTERNAL),
        other if other.is_client_error() => Some("请求格式不对"),
        _ => None,
    }
}

pub async fn plain_errors(mut response: Response) -> Response {
    let message = error_text(response.status())
        .filter(|_| response.extensions().get::<AuthoredBody>().is_none());
    let Some(text) = message else { return response };
    response.headers_mut().remove(header::CONTENT_LENGTH);
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response.map(|_| Body::from(text))
}

pub(crate) fn accepts(headers: &HeaderMap, encoding: &str) -> bool {
    crate::runtime::directives(headers, header::ACCEPT_ENCODING).any(|token| {
        let mut segs = token.split(';').map(str::trim);
        let name = segs.next().unwrap_or_default();
        let q = segs
            .find_map(|p| p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")))
            .map_or(1.0_f32, |raw| raw.parse::<f32>().unwrap_or(0.0));
        let matched = name.eq_ignore_ascii_case(encoding)
            || (encoding == "gzip" && name.eq_ignore_ascii_case("x-gzip"));
        matched && q > 0.0
    })
}

// The site and provisioning endpoints require a bare origin. Probe
// endpoints permit a path and query but never URL credentials.
pub(super) fn http_url(raw: &str) -> Option<reqwest::Url> {
    web_origin(raw).filter(|url| {
        url.host_str().is_some_and(|host| !host.is_empty()) && crate::egress::without_credentials(url)
    })
}

pub(crate) fn site_origin(raw: &str) -> Option<reqwest::Url> {
    web_origin(raw).filter(crate::egress::bare_authority)
}

pub(crate) fn https_domain(raw: &str) -> Option<reqwest::Url> {
    site_origin(raw).filter(|url| {
        let remote = url.domain().is_some_and(|d| d != "localhost" && !d.ends_with(".localhost"));
        remote && url.scheme() == "https" && url.path() == "/"
    })
}

fn is_loopback_origin(origin: &str) -> bool {
    web_origin(origin).is_some_and(|url| {
        url.host_str().is_some_and(|host| {
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            host == "localhost"
                || host.ends_with(".localhost")
                || bare.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback())
        })
    })
}

pub(crate) fn check_provisioning(app: &App, headers: &HeaderMap) -> Result<(), &'static str> {
    if !app.web.site.is_empty() && https_domain(&app.web.site).is_none() {
        debug!("provisioning refused: invalid --site {:?}", app.web.site);
        return Err(PROVISIONING_REFUSED);
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        debug!("provisioning refused: absent Origin header");
        return Err(ORIGIN_ABSENT);
    };
    if https_domain(origin).is_none() && !(is_loopback_origin(origin) && !app.web.site.is_empty()) {
        debug!("provisioning refused: Origin {:?} not eligible", origin);
        return Err(PROVISIONING_REFUSED);
    }
    Ok(())
}

pub(crate) fn decode_b64_flexible(raw: &str) -> Option<Vec<u8>> {
    use general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let data = raw.trim();
    (!data.is_empty()).then_some(())?;
    [&URL_SAFE_NO_PAD, &URL_SAFE, &STANDARD_NO_PAD, &STANDARD]
        .iter()
        .find_map(|engine| engine.decode(data).ok())
}

fn fixed_bytes<const N: usize>(raw: &str) -> Option<[u8; N]> {
    let data = raw.trim();
    if data.len() == N * 2 && data.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(data).ok()?.try_into().ok();
    }
    decode_b64_flexible(data)?.try_into().ok()
}

pub(crate) fn decode_ed25519_pubkey(raw: &str) -> Option<[u8; 32]> {
    fixed_bytes(raw)
}

pub(crate) fn decode_ed25519_sig(raw: &str) -> Option<[u8; 64]> {
    fixed_bytes(raw)
}

pub(crate) fn can_read_node(app: &App, viewer: Option<&ViewerUser>, node_id: i64) -> bool {
    match viewer {
        Some(ViewerUser(meta)) if meta.role != "admin" => {
            app.db.node(node_id).ok().flatten().is_some_and(|n| meta.allows_group(&n.group))
        }
        Some(_) => true,
        None => app.public_page() && app.db.node(node_id).ok().flatten().is_some_and(|n| n.public),
    }
}
