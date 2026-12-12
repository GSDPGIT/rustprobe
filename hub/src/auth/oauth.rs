//! GitHub OAuth2 and generic OpenID Connect (PKCE + RS256 JWKS) single sign-on.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Redirect, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::Utc;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tracing::{info, warn};

use super::session::{
    client_ip, configured_site, constant_eq, failure_cookie, format_cookie, is_loopback,
    issue_sso_session, percent_encode, random_token, read_cookie, sso_epoch, strip_port,
    with_cookies, Throttle,
};
use crate::api::answer;
use crate::{App, Shared, Shown};

pub const GITHUB_IDS: &str = "github_user_ids";

const GH_STATE_COOKIE: &str = "monitor_oauth_state";
const OIDC_STATE_COOKIE: &str = "monitor_oidc_state";
const OIDC_MAX_BODY: usize = 64 * 1024;
const OIDC_STATE_TTL: Duration = Duration::from_secs(300);
const OIDC_MAX_PENDING: usize = 1024;

#[derive(Deserialize, Default)]
pub struct Callback {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

// ---- GitHub OAuth ----

pub fn allowed_logins(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn github_id(entry: &str) -> Option<u64> {
    entry.strip_prefix("id:")?.parse::<u64>().ok().filter(|&n| n > 0)
}

pub fn bound_id<'a>(pairs: &'a str, login: &str) -> Option<&'a str> {
    pairs
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .find(|(name, _)| *name == login)
        .map(|(_, id)| id)
}

pub fn keep_listed(pairs: &str, allow_csv: &str) -> String {
    let allowed = allowed_logins(allow_csv);
    pairs
        .split(',')
        .filter(|pair| pair.split_once(':').is_some_and(|(l, _)| allowed.iter().any(|a| a == l)))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn github_enabled(app: &App) -> bool {
    let list = allowed_logins(&app.db.get("github_allowed_users").unwrap_or_default());
    let bindings = app.db.get(GITHUB_IDS).unwrap_or_default();
    app.db.get("github_client_id").is_some_and(|s| !s.trim().is_empty())
        && app.db.get("github_client_secret").is_some_and(|s| !s.is_empty())
        && list
            .iter()
            .any(|item| github_id(item).is_some() || bound_id(&bindings, item).is_some())
}

pub async fn github_start(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if !github_enabled(&app) {
        return answer(
            StatusCode::PRECONDITION_FAILED,
            "GitHub 登录需要客户端凭据和已授权的 GitHub 账号 ID",
        );
    }
    let Some(client_id) = app.db.get("github_client_id").filter(|s| !s.is_empty()) else {
        return answer(StatusCode::PRECONDITION_FAILED, "没有配置 GitHub 登录");
    };
    let nonce = random_token();
    let dest = format!(
        "https://github.com/login/oauth/authorize?client_id={}&scope=read:user&state={nonce}",
        percent_encode(&client_id)
    );
    with_cookies(
        Redirect::to(&dest),
        [format_cookie(GH_STATE_COOKIE, &nonce, 600, app.secure_cookies(&headers))],
    )
}

fn redirect_gh_failure(app: &App, headers: &HeaderMap, err: &anyhow::Error) -> Response {
    let reason = err
        .downcast_ref::<Shown>()
        .map_or(crate::api::INTERNAL, |s| s.0.as_str());
    let clear = format_cookie(GH_STATE_COOKIE, "", 0, app.secure_cookies(headers));
    let flash = failure_cookie(reason, app.secure_cookies(headers));
    with_cookies(Redirect::to("/admin/nodes"), [clear, flash])
}

fn gh_unverified_err(app: &App, headers: &HeaderMap, err: anyhow::Error) -> Response {
    app.github_callbacks.failed((), &err);
    redirect_gh_failure(app, headers, &err)
}

fn gh_http_err(err: reqwest::Error) -> anyhow::Error {
    let msg = if err.is_decode() {
        "GitHub 的回复无法识别，稍后重新登录"
    } else {
        "hub 连不上 GitHub，检查它的网络后重新登录"
    };
    anyhow::Error::from(err).context(Shown(msg.into()))
}

async fn gh_exchange_code(app: &App, code: &str) -> Result<String> {
    let (Some(id), Some(secret)) = (app.db.get("github_client_id"), app.db.get("github_client_secret"))
    else {
        refuse!("没有配置 GitHub 登录");
    };
    if !github_enabled(app) {
        refuse!("没有配置允许登录的 GitHub 账号 ID");
    }
    #[derive(Deserialize)]
    struct TokenReply {
        access_token: Option<String>,
        error_description: Option<String>,
    }
    let reply: TokenReply = app
        .http
        .post("https://github.com/login/oauth/access_token")
        .header(header::ACCEPT, "application/json")
        .json(&serde_json::json!({ "client_id": id, "client_secret": secret, "code": code }))
        .send()
        .await
        .map_err(gh_http_err)?
        .json()
        .await
        .map_err(gh_http_err)?;
    match reply.access_token {
        Some(tok) => Ok(tok),
        None => {
            let desc = reply.error_description.unwrap_or_else(|| "no access token".into());
            Err(anyhow!(desc)
                .context(Shown("GitHub 没有发放令牌，检查 Client Secret 是否正确后重新登录".into())))
        }
    }
}

fn admit_gh_account(app: &App, login: &str, account_id: &str) -> Result<()> {
    match app.db.allowed_github_account(&login.to_ascii_lowercase(), account_id)? {
        None => {
            let list = app.db.get("github_allowed_users").unwrap_or_default();
            warn!("GitHub user {login} is not on the allowed list {list:?}");
            refuse!("GitHub 用户 {login} 不在允许登录的名单里");
        }
        Some(bound) if bound != account_id => {
            warn!("GitHub user {login} is account {account_id}, previously bound to {bound}");
            refuse!("GitHub 用户 {login} 已经不是第一次登录时的那个账号，请在允许名单中填写核验后的账号 ID");
        }
        Some(_) => Ok(()),
    }
}

async fn gh_fetch_identity(app: &App, access_token: &str) -> Result<(String, String)> {
    #[derive(Deserialize)]
    struct GhProfile {
        login: String,
        id: i64,
    }
    let resp = app
        .http
        .get("https://api.github.com/user")
        .header(header::AUTHORIZATION, format!("Bearer {access_token}"))
        .header(header::USER_AGENT, "monitor-hub")
        .send()
        .await
        .map_err(gh_http_err)?;
    let status = resp.status();
    let body = resp.text().await.map_err(gh_http_err)?;
    let profile: GhProfile = serde_json::from_str(&body)
        .with_context(|| format!("user response ({status}): {}", body.chars().take(200).collect::<String>()))
        .context(Shown(format!("GitHub 没有返回用户信息（HTTP {}），重新登录再试", status.as_u16())))?;
    if !status.is_success() || profile.id <= 0 {
        refuse!("GitHub 未返回有效的账号身份");
    }
    let id_str = profile.id.to_string();
    admit_gh_account(app, &profile.login, &id_str)?;
    info!("GitHub sign-in accepted for {}", profile.login);
    Ok((profile.login, id_str))
}

pub async fn github_callback(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    if let Some(err_code) = &q.error {
        let desc = q.error_description.as_deref().unwrap_or(err_code);
        let msg = if err_code == "access_denied" {
            "在 GitHub 上取消了授权"
        } else {
            "GitHub 拒绝了这次登录，原因见 hub 日志"
        };
        return gh_unverified_err(
            &app,
            &headers,
            anyhow!("GitHub returned {err_code:?}: {desc:?}").context(Shown(msg.into())),
        );
    }

    let state = q.state.as_deref().unwrap_or_default();
    if state.is_empty() || read_cookie(&headers, GH_STATE_COOKIE).as_deref() != Some(state) {
        return gh_unverified_err(
            &app,
            &headers,
            anyhow!("mismatched oauth state").context(Shown("登录已过期，请从登录页重新开始".into())),
        );
    }
    let Some(code) = q.code.as_deref().filter(|s| !s.is_empty()) else {
        return gh_unverified_err(
            &app,
            &headers,
            anyhow!("missing authorization code").context(Shown("GitHub 没有返回授权码，请重新登录".into())),
        );
    };

    let epoch = match sso_epoch(&app, "github") {
        Ok(e) => e,
        Err(err) => {
            warn!("GitHub sign-in rejected: {err:#}");
            return redirect_gh_failure(&app, &headers, &err);
        }
    };
    let access = match gh_exchange_code(&app, code).await {
        Ok(tok) => tok,
        Err(err) => return gh_unverified_err(&app, &headers, err),
    };
    let (login_name, account_id) = match gh_fetch_identity(&app, &access).await {
        Ok(pair) => pair,
        Err(err) => {
            warn!("GitHub sign-in rejected: {err:#}");
            return redirect_gh_failure(&app, &headers, &err);
        }
    };
    let session = match issue_sso_session(&app, &headers, "github", &account_id, &epoch) {
        Ok(c) => c,
        Err(err) => {
            warn!("GitHub sign-in rejected: {err:#}");
            return redirect_gh_failure(&app, &headers, &err);
        }
    };
    app.github_callbacks.succeeded();
    crate::notify::signed_in(&app, &format!("GitHub {login_name}"), client_ip(&app, &headers, peer.ip()));
    let clear = format_cookie(GH_STATE_COOKIE, "", 0, app.secure_cookies(&headers));
    with_cookies(Redirect::to("/admin/nodes"), [clear, session])
}

// ---- Generic OIDC ----

pub fn oidc_enabled(app: &App) -> bool {
    ["oidc_issuer", "oidc_client_id", "oidc_client_secret"]
        .into_iter()
        .all(|k| app.db.get(k).is_some_and(|v| !v.trim().is_empty()))
        && app
            .db
            .get("oidc_admin_subjects")
            .is_some_and(|csv| csv.split(',').map(str::trim).any(|s| !s.is_empty()))
}

pub fn oidc_name(app: &App) -> String {
    app.db
        .get("oidc_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "SSO 单点登录".to_owned())
}

pub(crate) fn oidc_issuer_url(raw: &str) -> Option<reqwest::Url> {
    let url = crate::egress::public_https_url(raw)?;
    (url.query().is_none() && url.fragment().is_none()).then_some(url)
}

#[derive(Clone, Deserialize)]
struct OidcDiscovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

struct PendingOidc {
    created: Instant,
    epoch: String,
    nonce: String,
    verifier: String,
    redirect_uri: String,
    meta: OidcDiscovery,
}

fn oidc_store() -> &'static Mutex<HashMap<String, PendingOidc>> {
    static STORE: OnceLock<Mutex<HashMap<String, PendingOidc>>> = OnceLock::new();
    STORE.get_or_init(Mutex::default)
}

fn oidc_callback_url(app: &App, headers: &HeaderMap) -> Result<String> {
    if let Some(site) = configured_site(app) {
        let parsed = reqwest::Url::parse(&site)?;
        if parsed.scheme() != "https" && !parsed.host_str().is_some_and(is_loopback) {
            refuse!("生产环境下的 OIDC 回调要求 HTTPS");
        }
        return Ok(format!("{site}/api/auth/oidc/callback"));
    }
    let raw_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost");
    let Some(host) = strip_port(raw_host) else {
        refuse!("请求 Host 头格式无效");
    };
    if !is_loopback(host) {
        refuse!("生产环境启用 OIDC 前，请先配置 HTTPS 站点地址");
    }
    let scheme = if app.secure_cookies(headers) { "https" } else { "http" };
    Ok(format!("{scheme}://{raw_host}/api/auth/oidc/callback"))
}

fn validate_oidc_url(raw: &str) -> Result<reqwest::Url> {
    crate::egress::public_https_url(raw)
        .filter(|u| u.fragment().is_none())
        .context("invalid public HTTPS OIDC endpoint")
}

async fn fetch_oidc_json<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T> {
    let mut resp = req.send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if chunk.len() > OIDC_MAX_BODY - bytes.len() {
            refuse!("OIDC 响应超过大小限制");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn discover_oidc(app: &App) -> Result<OidcDiscovery> {
    let raw_issuer = app.db.auth_setting("oidc_issuer")?.unwrap_or_default();
    let issuer = raw_issuer.trim();
    let base = oidc_issuer_url(issuer).context("bad OIDC issuer")?;

    type CacheSlot = Option<(String, Instant, OidcDiscovery)>;
    static CACHE: OnceLock<Mutex<CacheSlot>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    {
        let guard = crate::db::lock(cache);
        if let Some((cached_iss, ts, doc)) = guard.as_ref() {
            if cached_iss == issuer && ts.elapsed() < Duration::from_secs(60) {
                return Ok(doc.clone());
            }
        }
    }

    let doc_url = validate_oidc_url(&format!(
        "{}/.well-known/openid-configuration",
        base.as_str().trim_end_matches('/')
    ))?;
    let doc: OidcDiscovery = fetch_oidc_json(crate::egress::public_client()?.get(doc_url)).await?;
    if doc.issuer != issuer {
        refuse!("OIDC 元数据中的发行者与配置不一致");
    }
    for ep in [&doc.authorization_endpoint, &doc.token_endpoint, &doc.jwks_uri] {
        validate_oidc_url(ep)?;
    }
    *crate::db::lock(cache) = Some((issuer.to_owned(), Instant::now(), doc.clone()));
    Ok(doc)
}

fn redirect_oidc_failure(app: &App, headers: &HeaderMap, err: &anyhow::Error) -> Response {
    let reason = err
        .downcast_ref::<Shown>()
        .map_or("OIDC 登录失败，请检查身份提供方配置后重试", |s| s.0.as_str());
    let clear = format_cookie(OIDC_STATE_COOKIE, "", 0, app.secure_cookies(headers));
    let flash = failure_cookie(reason, app.secure_cookies(headers));
    with_cookies(Redirect::to("/admin/nodes"), [clear, flash])
}

pub async fn oidc_start(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Response {
    static START_LIMIT: OnceLock<Throttle> = OnceLock::new();
    static START_GATE: Semaphore = Semaphore::const_new(4);

    let ip = client_ip(&app, &headers, peer.ip());
    if !START_LIMIT.get_or_init(Default::default).allow_burst(ip, 20, Duration::from_secs(60)) {
        return answer(StatusCode::TOO_MANY_REQUESTS, "正在进行的 OIDC 登录过多，请稍后再试");
    }
    if !oidc_enabled(&app) {
        return answer(
            StatusCode::PRECONDITION_FAILED,
            "OIDC 需要 HTTPS 发行者、客户端凭据及非空的管理员 sub 名单",
        );
    }
    let Ok(_permit) = START_GATE.try_acquire() else {
        return answer(StatusCode::TOO_MANY_REQUESTS, "正在进行的 OIDC 登录过多，请稍后再试");
    };

    let prep: Result<(String, PendingOidc, reqwest::Url)> = async {
        let epoch = sso_epoch(&app, "oidc")?;
        let redirect_uri = oidc_callback_url(&app, &headers)?;
        let client_id = app.db.auth_setting("oidc_client_id")?.unwrap_or_default();
        let meta = discover_oidc(&app).await?;
        if sso_epoch(&app, "oidc")? != epoch {
            refuse!("OIDC 配置已变化，请重新登录");
        }
        let nonce = random_token();
        let verifier = random_token();
        let pkce = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = random_token();
        let mut auth_url = validate_oidc_url(&meta.authorization_endpoint)?;
        auth_url
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id.trim())
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", "openid")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &pkce)
            .append_pair("code_challenge_method", "S256");
        Ok((
            state,
            PendingOidc {
                created: Instant::now(),
                epoch,
                nonce,
                verifier,
                redirect_uri,
                meta,
            },
            auth_url,
        ))
    }
    .await;

    let (state, pending, auth_url) = match prep {
        Ok(v) => v,
        Err(err) => return redirect_oidc_failure(&app, &headers, &err),
    };
    let mut map = crate::db::lock(oidc_store());
    map.retain(|_, v| v.created.elapsed() < OIDC_STATE_TTL);
    if map.len() >= OIDC_MAX_PENDING {
        return answer(StatusCode::TOO_MANY_REQUESTS, "正在进行的 OIDC 登录过多，请稍后再试");
    }
    map.insert(state.clone(), pending);
    with_cookies(
        Redirect::to(auth_url.as_str()),
        [format_cookie(OIDC_STATE_COOKIE, &state, 300, app.secure_cookies(&headers))],
    )
}

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<JwkRsa>,
}

#[derive(Deserialize)]
struct JwkRsa {
    kty: String,
    kid: Option<String>,
    alg: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    List(Vec<String>),
}

fn verify_id_token(
    jwt: &str,
    jwks: JwkSet,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<String> {
    #[derive(Deserialize)]
    struct Header {
        alg: String,
        kid: Option<String>,
        crit: Option<Vec<String>>,
    }
    #[derive(Deserialize)]
    struct Claims {
        iss: String,
        sub: String,
        aud: Audience,
        azp: Option<String>,
        exp: i64,
        iat: i64,
        nbf: Option<i64>,
        nonce: String,
    }
    let (signing_input, sig_b64) = jwt.rsplit_once('.').context("malformed ID token")?;
    let (hdr_b64, body_b64) = signing_input.split_once('.').context("malformed ID token")?;
    let hdr: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(hdr_b64)?)?;
    if hdr.alg != "RS256" || hdr.crit.is_some() {
        refuse!("OIDC ID Token 要求 RS256 签名");
    }
    let sig = URL_SAFE_NO_PAD.decode(sig_b64)?;
    let sig_valid = jwks.keys.into_iter().any(|k| {
        if k.kty != "RSA"
            || hdr.kid.as_ref().is_some_and(|kid| k.kid.as_ref() != Some(kid))
            || k.alg.as_deref().is_some_and(|a| a != "RS256")
            || k.usage.as_deref().is_some_and(|u| u != "sig")
            || k.key_ops.is_some_and(|ops| !ops.iter().any(|op| op == "verify"))
        {
            return false;
        }
        let Some(n) = k.n.as_deref().and_then(|s| URL_SAFE_NO_PAD.decode(s).ok()) else {
            return false;
        };
        let Some(e) = k.e.as_deref().and_then(|s| URL_SAFE_NO_PAD.decode(s).ok()) else {
            return false;
        };
        ring::signature::RsaPublicKeyComponents { n, e }
            .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signing_input.as_bytes(), &sig)
            .is_ok()
    });
    if !sig_valid {
        refuse!("OIDC ID Token 签名校验失败");
    }

    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body_b64)?)?;
    let auds = match &claims.aud {
        Audience::One(a) => std::slice::from_ref(a),
        Audience::List(v) => v.as_slice(),
    };
    let now = Utc::now().timestamp();
    let bad_claims = claims.iss != issuer
        || claims.sub.is_empty()
        || claims.sub.len() > 255
        || !auds.iter().any(|a| a == client_id)
        || ((auds.len() > 1 || claims.azp.is_some()) && claims.azp.as_deref() != Some(client_id))
        || claims.exp <= now
        || claims.iat > now + 60
        || claims.nbf.is_some_and(|nbf| nbf > now + 60)
        || !constant_eq(claims.nonce.as_bytes(), nonce.as_bytes());
    if bad_claims {
        refuse!("OIDC ID Token 的发行者、受众、有效期或随机数校验失败");
    }
    Ok(claims.sub)
}

pub async fn oidc_callback(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let outcome: Result<(String, String)> = async {
        let state = q.state.as_deref().unwrap_or_default();
        if state.is_empty() || read_cookie(&headers, OIDC_STATE_COOKIE).as_deref() != Some(state) {
            refuse!("登录已过期，请从登录页重新开始");
        }
        let pending = crate::db::lock(oidc_store())
            .remove(state)
            .filter(|p| p.created.elapsed() < OIDC_STATE_TTL)
            .context(Shown("登录已过期，请从登录页重新开始".into()))?;
        if q.error.is_some() {
            refuse!("身份提供方拒绝了登录");
        }
        if !oidc_enabled(&app)
            || sso_epoch(&app, "oidc")? != pending.epoch
            || oidc_callback_url(&app, &headers)? != pending.redirect_uri
        {
            refuse!("OIDC 配置已变化，请重新登录");
        }
        let Some(code) = q.code.as_deref().filter(|s| !s.is_empty()) else {
            refuse!("身份提供方未返回授权码");
        };
        let client_id = app.db.auth_setting("oidc_client_id")?.unwrap_or_default();
        let client_secret = app.db.auth_setting("oidc_client_secret")?.unwrap_or_default();
        if sso_epoch(&app, "oidc")? != pending.epoch {
            refuse!("OIDC 配置已变化，请重新登录");
        }

        #[derive(Deserialize)]
        struct OidcToken {
            id_token: String,
        }
        let client = crate::egress::public_client()?;
        let mut form = format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&code_verifier={}",
            percent_encode(code),
            percent_encode(&pending.redirect_uri),
            percent_encode(&pending.verifier)
        );
        let mut req = client.post(validate_oidc_url(&pending.meta.token_endpoint)?);
        let auth_methods = pending.meta.token_endpoint_auth_methods_supported.as_deref();
        let has_method = |m: &str| auth_methods.is_some_and(|list| list.iter().any(|x| x == m));
        if auth_methods.is_none() || has_method("client_secret_basic") {
            req = req.basic_auth(percent_encode(client_id.trim()), Some(percent_encode(&client_secret)));
        } else if has_method("client_secret_post") {
            form.push_str(&format!(
                "&client_id={}&client_secret={}",
                percent_encode(client_id.trim()),
                percent_encode(&client_secret)
            ));
        } else {
            refuse!("OIDC 提供方不支持此面板的 Client Secret 认证方式");
        }

        let token: OidcToken = fetch_oidc_json(
            req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form),
        )
        .await?;
        let jwks: JwkSet = fetch_oidc_json(client.get(validate_oidc_url(&pending.meta.jwks_uri)?)).await?;
        let sub = verify_id_token(&token.id_token, jwks, &pending.meta.issuer, client_id.trim(), &pending.nonce)?;

        let allowed = app.db.auth_setting("oidc_admin_subjects")?.unwrap_or_default();
        if !allowed.split(',').map(str::trim).any(|s| s == sub) {
            refuse!("当前 SSO 账号不在允许登录的名单里");
        }
        let cookie = issue_sso_session(&app, &headers, "oidc", &sub, &pending.epoch)?;
        Ok((cookie, sub))
    }
    .await;

    match outcome {
        Ok((cookie, sub)) => {
            let clean = crate::db::reported_text(&sub, 64);
            crate::notify::signed_in(
                &app,
                &format!("{} ({clean})", oidc_name(&app)),
                client_ip(&app, &headers, peer.ip()),
            );
            let clear = format_cookie(OIDC_STATE_COOKIE, "", 0, app.secure_cookies(&headers));
            with_cookies(Redirect::to("/admin/nodes"), [clear, cookie])
        }
        Err(err) => {
            warn!("OIDC sign-in refused: {err:#}");
            redirect_oidc_failure(&app, &headers, &err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::{COOKIE, FAILURE_COOKIE};

    #[tokio::test]
    async fn github_callback_guards_and_account_admission() {
        let app = std::sync::Arc::new(App::for_test(crate::db::Db::open(":memory:").unwrap()));
        let peer = ConnectInfo("198.51.100.7:40000".parse().unwrap());

        app.db.set("github_allowed_users", "Alice,bob,id:2121").unwrap();
        app.db.set(GITHUB_IDS, "alice:1001").unwrap();
        assert!(admit_gh_account(&app, "renamed", "2121").is_ok());
        assert!(admit_gh_account(&app, "ALICE", "1001").is_ok());
        assert!(admit_gh_account(&app, "bob", "3434").is_err());
        assert!(admit_gh_account(&app, "alice", "2002").is_err());
        assert!(admit_gh_account(&app, "stranger", "9999").is_err());

        // Missing or mismatched OAuth state never issues session cookie
        let q = Callback { code: Some("c".into()), state: Some("abc".into()), ..Default::default() };
        let res = github_callback(State(app.clone()), peer, HeaderMap::new(), Query(q)).await;
        assert_eq!(res.headers()[header::LOCATION], "/admin/nodes");
        let cookies: Vec<_> = res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|c| c.to_str().unwrap())
            .collect();
        assert!(!cookies.iter().any(|c| c.starts_with(&format!("{COOKIE}="))));
        assert!(cookies.iter().any(|c| c.starts_with(&format!("{FAILURE_COOKIE}="))));

        // Access denied carries its own message
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, format!("{GH_STATE_COOKIE}=abc").parse().unwrap());
        let denied = Callback { error: Some("access_denied".into()), state: Some("abc".into()), ..Default::default() };
        let res = github_callback(State(app), peer, h, Query(denied)).await;
        let expected = format!("{FAILURE_COOKIE}={};", percent_encode("在 GitHub 上取消了授权"));
        assert!(res
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|c| c.to_str().unwrap().starts_with(&expected)));
    }
}
