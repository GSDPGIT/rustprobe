//! Request guards, RBAC extractors, origin enforcement, and response builders.

use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, TryLockError};

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::auth::session_user;
use crate::db::SessionMeta;
use crate::{App, Shared};

pub type BodyResult<T> = Result<Json<T>, JsonRejection>;

pub(crate) const INTERNAL: &str = "hub 内部出错，详细原因见 hub 日志";
pub(crate) const HISTORY_SLOTS: usize = 4;
pub(crate) static HISTORY_GATE: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(HISTORY_SLOTS);

const PROVISIONING_REFUSED: &str = "请通过 HTTPS 域名访问面板后添加或安装节点；\
     从隧道或回环地址进面板时，给 hub 加 --site 指定节点可达的域名；\
     --site 必须是 https:// 加域名，不能是 IP、不能带路径";

const ORIGIN_ABSENT: &str = "请求没有带 Origin 头。浏览器都会发送它，多半是反向代理清掉了\
     （例如 proxy_set_header Origin \"\"），去掉那一行后再试";

#[derive(Clone)]
struct AuthoredBody;

impl SessionMeta {
    pub fn allows_group(&self, group_name: &str) -> bool {
        if self.role == "admin" {
            return true;
        }
        let spec = self.allowed_groups.trim();
        if spec.is_empty() || spec == "*" {
            return true;
        }
        let target = group_name.trim();
        spec.split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .any(|entry| entry == "*" || (!target.is_empty() && entry.eq_ignore_ascii_case(target)))
    }

    pub fn allowed_groups_list(&self) -> Vec<String> {
        self.allowed_groups
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty() && *entry != "*")
            .map(str::to_owned)
            .collect()
    }
}

/// Only expose the shared application after checking the current session.
pub struct Admin(pub Shared);

impl FromRequestParts<Shared> for Admin {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, Self::Rejection> {
        match session_user(state, &parts.headers) {
            Some(meta) if meta.role == "admin" => Ok(Self(state.clone())),
            Some(_) => Err(answer(StatusCode::FORBIDDEN, "当前账号权限不足（需要管理员权限）")),
            None => Err(answer(StatusCode::UNAUTHORIZED, "登录已失效，请重新登录")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OperatorUser(pub SessionMeta);

impl FromRequestParts<Shared> for OperatorUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, Self::Rejection> {
        match session_user(state, &parts.headers) {
            Some(meta) if matches!(meta.role.as_str(), "admin" | "operator") => Ok(Self(meta)),
            Some(_) => Err(answer(StatusCode::FORBIDDEN, "只读账号无权执行此操作")),
            None => Err(answer(StatusCode::UNAUTHORIZED, "登录已失效，请重新登录")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ViewerUser(pub SessionMeta);

impl ViewerUser {
    pub fn from_headers(app: &App, headers: &HeaderMap) -> Option<Self> {
        if is_foreign_origin(headers) {
            return None;
        }
        session_user(app, headers).map(Self)
    }
}

impl FromRequestParts<Shared> for ViewerUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, Self::Rejection> {
        match session_user(state, &parts.headers) {
            Some(meta) => Ok(Self(meta)),
            None => Err(answer(StatusCode::UNAUTHORIZED, "登录已失效，请重新登录")),
        }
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

pub(crate) fn origin_matches_host(origin: &str, host_hdr: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let (hdr_host, hdr_port) = parse_host_port(host_hdr);
    if hdr_host.is_empty() || !origin_host.eq_ignore_ascii_case(hdr_host) {
        return false;
    }
    match (parsed.port(), hdr_port) {
        (Some(a), Some(b)) => a == b,
        (None, Some(b)) => parsed.port_or_known_default() == Some(b),
        (None, None) => true,
        (Some(_), None) => false,
    }
}

pub(crate) fn is_foreign_origin(headers: &HeaderMap) -> bool {
    if let Some(fetch_site) = headers.get("sec-fetch-site") {
        return fetch_site != "same-origin";
    }
    if let Some(origin_val) = headers.get(header::ORIGIN) {
        let Ok(origin_str) = origin_val.to_str() else {
            return true;
        };
        let Some(host_str) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
            return true;
        };
        return !origin_matches_host(origin_str, host_str);
    }
    false
}

pub(crate) fn is_cross_site_mutation(method: &Method, headers: &HeaderMap) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && is_foreign_origin(headers)
}

pub async fn same_origin_writes(request: Request, next: Next) -> Response {
    if is_cross_site_mutation(request.method(), request.headers()) {
        return answer(StatusCode::FORBIDDEN, "请求来自其他网站，已拒绝");
    }
    next.run(request).await
}

pub(crate) fn with_public_cors(resp: impl IntoResponse) -> Response {
    let mut built = resp.into_response();
    built
        .headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    built
}

pub(crate) fn answer(status: StatusCode, message: impl Into<String>) -> Response {
    let mut built = (status, message.into()).into_response();
    built.extensions_mut().insert(AuthoredBody);
    built
}

pub(crate) fn json_answer(status: StatusCode, payload: Value) -> Response {
    let mut built = (status, Json(payload)).into_response();
    built.extensions_mut().insert(AuthoredBody);
    built
}

pub(crate) fn fail(error: impl Into<anyhow::Error>) -> Response {
    let err = error.into();
    if let Some(shown) = err.downcast_ref::<crate::Shown>() {
        info!("request refused: {err:#}");
        answer(StatusCode::BAD_REQUEST, shown.0.clone())
    } else {
        warn!("request failed: {err:#}");
        answer(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
    }
}

pub(crate) fn bad(message: &str) -> Response {
    answer(StatusCode::BAD_REQUEST, message)
}

pub(crate) fn no_such_node() -> Response {
    answer(StatusCode::NOT_FOUND, "节点不存在，可能已被删除")
}

pub(crate) fn saved(id: i64) -> Response {
    Json(serde_json::json!({ "ok": true, "id": id })).into_response()
}

pub(crate) fn updated(result: anyhow::Result<bool>, id: i64, missing: &str) -> Response {
    match result {
        Ok(true) => saved(id),
        other => changed(other, Some(missing)),
    }
}

/// Older endpoints rely on plain_errors to supply the text of a bare 404.
/// Keep explicit resource-specific messages on endpoints that have them.
pub(crate) fn changed(result: anyhow::Result<bool>, missing: Option<&str>) -> Response {
    match result {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => match missing {
            Some(message) => answer(StatusCode::NOT_FOUND, message),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Err(error) => fail(error),
    }
}

pub async fn plain_errors(response: Response) -> Response {
    let code = response.status();
    if !(code.is_client_error() || code.is_server_error())
        || response.extensions().get::<AuthoredBody>().is_some()
    {
        return response;
    }
    let localized = match code {
        StatusCode::UNAUTHORIZED => "登录已失效，请重新登录",
        StatusCode::NOT_FOUND => "请求的内容不存在",
        StatusCode::PAYLOAD_TOO_LARGE => "提交的内容过大",
        s if s.is_server_error() => INTERNAL,
        _ => "请求格式不对",
    };
    let (mut parts, _) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Response::from_parts(parts, localized.into())
}

pub(crate) fn accepts(headers: &HeaderMap, encoding: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|val| val.to_str().ok())
        .flat_map(|line| line.split(','))
        .any(|token| {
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

pub(crate) fn https_domain(raw: &str) -> Option<reqwest::Url> {
    let parsed = reqwest::Url::parse(raw).ok()?;
    let domain_ok = parsed
        .domain()
        .is_some_and(|d| d != "localhost" && !d.ends_with(".localhost"));
    if parsed.scheme() == "https"
        && domain_ok
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.path() == "/"
        && parsed.query().is_none()
        && parsed.fragment().is_none()
    {
        Some(parsed)
    } else {
        None
    }
}

fn is_loopback_origin(origin: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(origin) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    matches!(parsed.scheme(), "http" | "https")
        && (host == "localhost"
            || host.ends_with(".localhost")
            || bare.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback()))
}

pub(crate) fn check_provisioning(app: &App, headers: &HeaderMap) -> Result<(), &'static str> {
    if !app.site.is_empty() && https_domain(&app.site).is_none() {
        debug!("provisioning refused: invalid --site {:?}", app.site);
        return Err(PROVISIONING_REFUSED);
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        debug!("provisioning refused: absent Origin header");
        return Err(ORIGIN_ABSENT);
    };
    if https_domain(origin).is_none() && !(is_loopback_origin(origin) && !app.site.is_empty()) {
        debug!("provisioning refused: Origin {:?} not eligible", origin);
        return Err(PROVISIONING_REFUSED);
    }
    Ok(())
}

pub(crate) fn lock_sync<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(err)) => err.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let acquire = || mutex.lock().unwrap_or_else(|e| e.into_inner());
            match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(acquire),
                _ => acquire(),
            }
        }
    }
}

pub(crate) fn decode_b64_flexible(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(trimmed))
        .ok()
}

pub(crate) fn decode_ed25519_pubkey(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(trimmed).ok()?.try_into().ok();
    }
    decode_b64_flexible(trimmed)?.try_into().ok()
}

pub(crate) fn decode_ed25519_sig(raw: &str) -> Option<[u8; 64]> {
    let trimmed = raw.trim();
    if trimmed.len() == 128 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(trimmed).ok()?.try_into().ok();
    }
    decode_b64_flexible(trimmed)?.try_into().ok()
}

pub(crate) fn can_read_node(app: &App, viewer: Option<&ViewerUser>, node_id: i64) -> bool {
    match viewer {
        Some(ViewerUser(meta)) if meta.role != "admin" => {
            app.db.node(node_id).ok().flatten().is_some_and(|n| meta.allows_group(&n.group))
        }
        Some(_) => true,
        None => {
            app.public_page()
                && app.db.node(node_id).ok().flatten().is_some_and(|n| n.public)
        }
    }
}
