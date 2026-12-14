//! Password hashing, session cookies, per-IP/64 throttling, proxy IP attestation,
//! and local/sub-account login & logout handlers.

use std::{collections::HashMap, net::IpAddr, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

use anyhow::Result;
use argon2::{password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString}, Argon2};
use axum::{extract::{ConnectInfo, State}, http::{header, HeaderMap, StatusCode}, response::{IntoResponse, Response}, Json};
use chrono::Utc;
use ring::hmac;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tracing::warn;

use super::totp::{consume_recovery_code, decode_base32, verify_totp_step, TOTP_LAST_STEP, TOTP_SECRET};
use crate::{api::{answer, fail, json_answer}, db::SessionMeta, App, Shared};

pub const COOKIE: &str = "rustprobe_session";
pub(super) const FAILURE_COOKIE: &str = "rustprobe_login_error";
const SESSION_LIFETIME_DAYS: i64 = 14;
const FAIL_LIMIT: u32 = 5;
const LOCKOUT_SECS: Duration = Duration::from_secs(900);
const MAX_IP_SLOTS: usize = 16_384;

static ARGON2_GATE: Semaphore = Semaphore::const_new(1);

#[cfg(test)]
pub(super) static GATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn sha256(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

pub fn random_token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

pub fn hash_password(plain: &str) -> Result<String> {
    let salt = SaltString::encode_b64(&rand::random::<[u8; 16]>())
        .map_err(|err| anyhow::anyhow!("salt: {err}"))?;
    Ok(Argon2::default()
        .hash_password(plain.as_bytes(), &salt)
        .map_err(|err| anyhow::anyhow!("hash password: {err}"))?
        .to_string())
}

pub(super) fn check_password(plain: &str, encoded: &str) -> bool {
    PasswordHash::new(encoded)
        .map(|ph| Argon2::default().verify_password(plain.as_bytes(), &ph).is_ok())
        .unwrap_or(false)
}

pub(crate) fn constant_eq(lhs: &[u8], rhs: &[u8]) -> bool {
    let dl = Sha256::digest(lhs);
    let dr = Sha256::digest(rhs);
    let diff = u8::from(lhs.len() != rhs.len());
    dl.iter()
        .zip(dr.iter())
        .fold(diff, |acc, (a, b)| acc | (a ^ b))
        == 0
}

pub struct Throttle {
    buckets: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    window: Duration,
}

impl Default for Throttle {
    fn default() -> Self {
        Self {
            buckets: Mutex::default(),
            window: LOCKOUT_SECS,
        }
    }
}

impl Throttle {
    fn bucket_ip(ip: IpAddr) -> IpAddr {
        match ip {
            IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (!0u128 << 64)).into()),
            v4 => v4,
        }
    }

    pub(crate) fn locked(&self, ip: IpAddr) -> bool {
        let key = Self::bucket_ip(ip);
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key) {
            Some((hits, ts)) if ts.elapsed() < self.window => *hits >= FAIL_LIMIT,
            Some(_) => {
                map.remove(&key);
                false
            }
            None => false,
        }
    }

    pub(crate) fn allow_attempt(&self, ip: IpAddr) -> bool {
        self.allow_burst(ip, FAIL_LIMIT, self.window)
    }

    pub(crate) fn allow_burst(&self, ip: IpAddr, max_hits: u32, window: Duration) -> bool {
        let key = Self::bucket_ip(ip);
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, ts)| ts.elapsed() < window);
        if map.get(&key).is_some_and(|(hits, _)| *hits >= max_hits) {
            return false;
        }
        evict_if_full(&mut map, &key);
        map.entry(key)
            .and_modify(|(hits, _)| *hits += 1)
            .or_insert((1, Instant::now()));
        true
    }

    pub(crate) fn record_failure(&self, ip: IpAddr) {
        let key = Self::bucket_ip(ip);
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, ts)| ts.elapsed() < self.window);
        evict_if_full(&mut map, &key);
        map.entry(key).or_insert((0, Instant::now())).0 += 1;
    }

    pub(crate) fn clear(&self, ip: IpAddr) {
        self.buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&Self::bucket_ip(ip));
    }
}

fn evict_if_full(map: &mut HashMap<IpAddr, (u32, Instant)>, incoming: &IpAddr) {
    if !map.contains_key(incoming) && map.len() >= MAX_IP_SLOTS {
        if let Some(oldest) = map.iter().min_by_key(|(_, (_, ts))| *ts).map(|(&k, _)| k) {
            map.remove(&oldest);
        }
    }
}

pub(super) fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

pub(super) fn format_cookie(name: &str, value: &str, max_age: i64, secure: bool) -> String {
    let mut s = format!("{name}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}");
    if secure {
        s.push_str("; Secure");
    }
    s
}

pub(super) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(super) fn failure_cookie(reason: &str, secure: bool) -> String {
    let mut s = format!(
        "{FAILURE_COOKIE}={}; SameSite=Lax; Path=/admin; Max-Age=60",
        percent_encode(reason)
    );
    if secure {
        s.push_str("; Secure");
    }
    s
}

pub fn with_cookies<const N: usize>(resp: impl IntoResponse, cookies: [String; N]) -> Response {
    let mut res = resp.into_response();
    for raw in cookies {
        if raw.is_empty() {
            continue;
        }
        match raw.parse() {
            Ok(val) => {
                res.headers_mut().append(header::SET_COOKIE, val);
            }
            Err(err) => return fail(err),
        }
    }
    res
}

pub fn session_user(app: &App, headers: &HeaderMap) -> Option<SessionMeta> {
    let tok = read_cookie(headers, COOKIE)?;
    app.db.session_meta(&sha256(&tok))
}

pub fn authed(app: &App, headers: &HeaderMap) -> bool {
    session_user(app, headers).is_some_and(|m| m.role == "admin")
}

pub fn current_session(headers: &HeaderMap) -> Option<String> {
    read_cookie(headers, COOKIE).map(|tok| sha256(&tok))
}

pub fn issued_at(expires_at: i64) -> i64 {
    expires_at - SESSION_LIFETIME_DAYS * 86_400
}

pub(super) fn fresh_session_pair() -> (String, i64) {
    (random_token(), Utc::now().timestamp() + SESSION_LIFETIME_DAYS * 86_400)
}

pub(super) fn make_session_cookie(app: &App, headers: &HeaderMap, token: &str) -> String {
    format_cookie(COOKIE, token, SESSION_LIFETIME_DAYS * 86_400, app.secure_cookies(headers))
}

pub(crate) fn save_panel_settings(
    app: &App,
    headers: &HeaderMap,
    edits: &[(&str, &str)],
    password_digest: Option<&str>,
) -> Result<String> {
    let Some(digest) = password_digest else {
        app.db.apply_settings(edits, None)?;
        return Ok(String::new());
    };
    let (token, expires) = fresh_session_pair();
    let token_hash = sha256(&token);
    let change = crate::db::PasswordChange { digest, replacement: Some((&token_hash, expires)) };
    app.db.apply_settings(edits, Some(change))?;
    Ok(make_session_cookie(app, headers, &token))
}

fn issue_password_session(
    app: &App,
    headers: &HeaderMap,
    expected_hash: &str,
) -> Result<String> {
    let (tok, exp) = fresh_session_pair();
    if !app.db.create_password_session(&sha256(&tok), exp, expected_hash)? {
        refuse!("登录凭据已变化，请重新登录");
    }
    Ok(make_session_cookie(app, headers, &tok))
}

pub(super) fn sso_epoch(app: &App, provider: &str) -> Result<String> {
    Ok(app.db.auth_setting(&format!("{provider}_session_epoch"))?.unwrap_or_default())
}

pub(super) fn issue_sso_session(
    app: &App,
    headers: &HeaderMap,
    provider: &str,
    subject: &str,
    epoch: &str,
) -> Result<String> {
    let (tok, exp) = fresh_session_pair();
    if !app.db.create_sso_session(&sha256(&tok), exp, provider, subject, epoch)? {
        refuse!("身份提供方配置已变化，请重新登录");
    }
    Ok(make_session_cookie(app, headers, &tok))
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub username: Option<String>,
    pub(super) password: String,
    pub(super) totp_code: Option<String>,
}

pub async fn login(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    let ip = client_ip(&app, &headers, peer.ip());
    if app.throttle.locked(ip) {
        return answer(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，稍后再试");
    }
    let Ok(_permit) = ARGON2_GATE.try_acquire() else {
        return answer(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，稍后再试");
    };

    let uname = body
        .username
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !uname.is_empty() && uname != "admin" {
        return login_sub_account(&app, &headers, ip, &uname, body.password).await;
    }

    let stored_hash = match app.db.auth_setting("admin_password_hash") {
        Ok(Some(h)) => h,
        Ok(None) => return answer(StatusCode::FORBIDDEN, "没有设置应急密码，无法用密码登录"),
        Err(err) => return fail(err),
    };
    let pw = body.password;
    let expected = stored_hash.clone();
    let ok = match tokio::task::spawn_blocking(move || check_password(&pw, &stored_hash)).await {
        Ok(v) => v,
        Err(err) => return fail(err),
    };
    if !ok {
        app.throttle.record_failure(ip);
        return answer(StatusCode::UNAUTHORIZED, "密码错误");
    }

    if let Some(secret_b32) = app.db.get(TOTP_SECRET).filter(|s| !s.is_empty()) {
        let code = body.totp_code.as_deref().map(str::trim).unwrap_or("");
        if code.is_empty() {
            return json_answer(
                StatusCode::PRECONDITION_REQUIRED,
                serde_json::json!({
                    "totp_required": true,
                    "error": "请输入两步验证动态口令",
                }),
            );
        }
        let totp_ok = match decode_base32(&secret_b32) {
            Some(raw_secret) => {
                let _lock = crate::db::lock(&app.totp_step_lock);
                let prev_step = app.db.get(TOTP_LAST_STEP).and_then(|s| s.parse::<u64>().ok());
                match verify_totp_step(&raw_secret, code, Utc::now().timestamp(), prev_step) {
                    Some(step) => {
                        if let Err(err) = app.db.set(TOTP_LAST_STEP, &step.to_string()) {
                            return fail(err);
                        }
                        true
                    }
                    None => false,
                }
            }
            None => false,
        };
        let second_factor = if totp_ok {
            true
        } else {
            match consume_recovery_code(&app, code) {
                Ok(hit) => hit,
                Err(err) => return fail(err),
            }
        };
        if !second_factor {
            app.throttle.record_failure(ip);
            return answer(StatusCode::UNAUTHORIZED, "动态口令或恢复码错误");
        }
    }

    app.throttle.clear(ip);
    match issue_password_session(&app, &headers, &expected) {
        Ok(cookie) => {
            crate::notify::signed_in(&app, "应急密码", ip);
            with_cookies(
                Json(serde_json::json!({"ok": true, "role": "admin", "username": "admin"})),
                [cookie],
            )
        }
        Err(err) => fail(err),
    }
}

async fn login_sub_account(
    app: &App,
    headers: &HeaderMap,
    ip: IpAddr,
    uname: &str,
    pw: String,
) -> Response {
    let record = match app.db.panel_user_by_username(uname) {
        Ok(u) => u,
        Err(err) => return fail(err),
    };
    let stored = record.as_ref().map(|u| u.password_hash.clone()).unwrap_or_default();
    let exists = !stored.is_empty();
    let opt_hash = exists.then_some(stored);

    let ok = match tokio::task::spawn_blocking(move || {
        static TIMING_GUARD: OnceLock<String> = OnceLock::new();
        let target = opt_hash.as_deref().unwrap_or_else(|| {
            TIMING_GUARD
                .get_or_init(|| hash_password("rustprobe-dummy-timing-guard").unwrap_or_default())
                .as_str()
        });
        check_password(&pw, target)
    })
    .await
    {
        Ok(v) => exists && v,
        Err(err) => return fail(err),
    };

    let Some(user) = record.filter(|_| ok) else {
        app.throttle.record_failure(ip);
        return answer(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    };
    let (tok, exp) = fresh_session_pair();
    let meta = match app.db.create_verified_user_session(
        &sha256(&tok),
        exp,
        user.id,
        uname,
        &user.password_hash,
    ) {
        Ok(Some(m)) => m,
        Ok(None) => return answer(StatusCode::UNAUTHORIZED, "登录凭据已变化，请重新登录"),
        Err(err) => return fail(err),
    };
    app.throttle.clear(ip);
    let _ = app.db.touch_panel_user_login(user.id, Utc::now().timestamp());
    crate::notify::signed_in(app, &format!("子账号 ({})", meta.username), ip);
    with_cookies(
        Json(serde_json::json!({"ok": true, "role": meta.role, "username": meta.username})),
        [make_session_cookie(app, headers, &tok)],
    )
}

pub async fn logout(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(tok) = read_cookie(&headers, COOKIE) {
        let _ = app.db.drop_session(&sha256(&tok));
    }
    with_cookies(
        Json(serde_json::json!({"ok": true})),
        [format_cookie(COOKIE, "", 0, app.secure_cookies(&headers))],
    )
}

pub fn proxy_ip_secret_from_env() -> Option<String> {
    let val = std::env::var("RUSTPROBE_TRUSTED_PROXY_SECRET").ok()?;
    if val.is_empty() {
        return None;
    }
    if val.trim().len() < 32 {
        warn!("RUSTPROBE_TRUSTED_PROXY_SECRET must contain at least 32 bytes; forwarded client IP headers will be ignored");
        return None;
    }
    Some(val)
}

fn trusted_proxies() -> &'static [IpAddr] {
    static LIST: OnceLock<Vec<IpAddr>> = OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("RUSTPROBE_TRUSTED_PROXY_IPS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.trim().parse::<IpAddr>().ok().map(|ip| ip.to_canonical()))
            .collect()
    })
}

fn parse_ip_token(raw: &str) -> Option<IpAddr> {
    let s = raw.trim();
    s.parse::<IpAddr>()
        .ok()
        .or_else(|| s.parse::<std::net::SocketAddr>().ok().map(|sa| sa.ip()))
        .or_else(|| s.strip_prefix('[')?.strip_suffix(']')?.parse().ok())
}

fn forwarded_ip(headers: &HeaderMap, proxies: &[IpAddr]) -> Option<IpAddr> {
    if let Some(cf) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_ip_token)
        .map(|ip| ip.to_canonical())
        .filter(|ip| !proxies.contains(ip))
    {
        return Some(cf);
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|ln| ln.split(','))
        .filter_map(parse_ip_token)
        .map(|ip| ip.to_canonical())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find(|ip| !proxies.contains(ip))
}

pub(crate) const CLIENT_IP: &str = "x-rustprobe-client-ip";
const CLIENT_SIGNATURE: &str = "x-rustprobe-client-ip-signature";

// Never combine two forwarding namespaces, even if one pair has a valid MAC.
pub(crate) fn has_conflicting_ip_headers(headers: &HeaderMap) -> bool {
    headers.keys().any(|key| {
        let name = key.as_str();
        name.starts_with("x-")
            && (name.ends_with("-client-ip") || name.ends_with("-client-ip-signature"))
            && !matches!(name, CLIENT_IP | CLIENT_SIGNATURE)
    })
}

fn attested_client_ip(headers: &HeaderMap, secret: &str) -> Option<IpAddr> {
    if has_conflicting_ip_headers(headers) {
        return None;
    }
    let mut ips = headers.get_all(CLIENT_IP).iter();
    let ip = ips.next()?.to_str().ok()?.trim().parse::<IpAddr>().ok()?.to_canonical();
    if ips.next().is_some() {
        return None;
    }
    let mut sigs = headers.get_all(CLIENT_SIGNATURE).iter();
    let hex_sig = sigs.next()?.to_str().ok()?.trim();
    if sigs.next().is_some()
        || hex_sig.len() != 64
        || !hex_sig.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let sig_bytes = hex::decode(hex_sig).ok()?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let msg = format!("rustprobe-client-ip-v1:{ip}");
    hmac::verify(&key, msg.as_bytes(), &sig_bytes).ok()?;
    Some(ip)
}

pub fn client_ip(app: &App, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
    let canon = peer.to_canonical();
    if app.db.get("origin_cdn_only").as_deref() == Some("on") {
        if let Some(secret) = app.proxy_ip_secret.as_deref() {
            if let Some(ip) = attested_client_ip(headers, secret) {
                return ip;
            }
        }
    }
    let proxies = trusted_proxies();
    if !proxies.is_empty() && proxies.contains(&canon) {
        if let Some(ip) = forwarded_ip(headers, proxies) {
            return ip;
        }
    }
    canon
}

fn public_header_ips<'a>(headers: &'a HeaderMap, name: &str) -> impl Iterator<Item = IpAddr> + 'a {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(parse_ip_token)
        .map(|ip| ip.to_canonical())
        .filter(|ip| crate::agent_ws::public(*ip))
}

pub fn node_ip(app: &App, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
    public_header_ips(headers, "cf-connecting-ip")
        .next()
        .or_else(|| public_header_ips(headers, "x-forwarded-for").next())
        .unwrap_or_else(|| client_ip(app, headers, peer))
}

pub(super) fn strip_port(raw: &str) -> Option<&str> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (v6, _) = rest.split_once(']')?;
        return (!v6.is_empty()).then_some(v6);
    }
    let host = match s.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => s,
    };
    (!host.is_empty()).then_some(host)
}

pub(super) fn configured_site(app: &App) -> Option<String> {
    let cli = app.site.trim().trim_end_matches('/');
    if !cli.is_empty() {
        return Some(cli.to_owned());
    }
    app.db
        .get("site_url")
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

pub(super) fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign_proxy(domain: &str, secret: &str, ip: IpAddr) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        hex::encode(hmac::sign(&key, format!("{domain}:{}", ip.to_canonical()).as_bytes()).as_ref())
    }

    #[test]
    fn password_throttle_cookie_and_proxy_attestation() {
        let h = hash_password("alpha-secret").unwrap();
        assert!(check_password("alpha-secret", &h));
        assert!(!check_password("wrong", &h));
        assert!(!check_password("x", "invalid-hash"));
        assert_ne!(hash_password("dup").unwrap(), hash_password("dup").unwrap());

        let t = Throttle { window: Duration::from_millis(40), ..Default::default() };
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        for _ in 0..FAIL_LIMIT {
            assert!(!t.locked(ip));
            t.record_failure(ip);
        }
        assert!(t.locked(ip));
        std::thread::sleep(Duration::from_millis(80));
        assert!(!t.locked(ip));

        // IPv6 /64 grouping
        let v6_t = Throttle::default();
        for i in 0..FAIL_LIMIT {
            v6_t.record_failure(format!("2001:db8:1:2::{i:x}").parse().unwrap());
        }
        assert!(v6_t.locked("2001:db8:1:2:ffff::9".parse().unwrap()));
        assert!(!v6_t.locked("2001:db8:1:3::1".parse().unwrap()));

        // Proxy IP attestation: IPv4/IPv6, duplicate, mixed and invalid signatures.
        let mut app = App::for_test(crate::db::Db::open(":memory:").unwrap());
        let sec = "proxy-attestation-key-with-at-least-32-bytes";
        app.proxy_ip_secret = Some(sec.into());
        app.db.set("origin_cdn_only", "on").unwrap();
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        let target: IpAddr = "198.51.100.12".parse().unwrap();

        let mut v2 = HeaderMap::new();
        v2.insert("x-rustprobe-client-ip", target.to_string().parse().unwrap());
        v2.insert("x-rustprobe-client-ip-signature", sign_proxy("rustprobe-client-ip-v1", sec, target).parse().unwrap());
        assert_eq!(client_ip(&app, &v2, peer), target);

        let ipv6: IpAddr = "2001:db8::1".parse().unwrap();
        let mut signed_v6 = HeaderMap::new();
        signed_v6.insert(CLIENT_IP, ipv6.to_string().parse().unwrap());
        signed_v6.insert(CLIENT_SIGNATURE, sign_proxy("rustprobe-client-ip-v1", sec, ipv6).parse().unwrap());
        assert_eq!(client_ip(&app, &signed_v6, peer), ipv6);

        let mut mixed = v2.clone();
        mixed.insert("x-other-client-ip", "198.51.100.9".parse().unwrap());
        assert_eq!(client_ip(&app, &mixed, peer), peer);
        let mut duplicate = v2.clone();
        duplicate.append(CLIENT_IP, target.to_string().parse().unwrap());
        assert_eq!(client_ip(&app, &duplicate, peer), peer);
        v2.insert(CLIENT_SIGNATURE, sign_proxy("wrong-context", sec, target).parse().unwrap());
        assert_eq!(client_ip(&app, &v2, peer), peer);

        // Node IP trusts CDN forwarding for geo while client_ip ignores unsigned XFF
        let mut edge = HeaderMap::new();
        edge.insert("x-forwarded-for", "198.51.100.77, 162.158.88.126".parse().unwrap());
        assert_eq!(node_ip(&app, &edge, peer), "198.51.100.77".parse::<IpAddr>().unwrap());
        assert_eq!(client_ip(&app, &edge, peer), peer);
    }

    #[tokio::test]
    async fn password_login_and_logout_roundtrip() {
        let _guard = GATE_LOCK.lock().await;
        let app = std::sync::Arc::new(App::for_test(crate::db::Db::open(":memory:").unwrap()));
        app.db.replace_password(&hash_password("right-pass").unwrap()).unwrap();
        let peer = ConnectInfo("198.51.100.7:40000".parse().unwrap());

        let bad = login(
            State(app.clone()),
            peer,
            HeaderMap::new(),
            Json(LoginBody { username: None, password: "nope".into(), totp_code: None }),
        )
        .await;
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

        let ok = login(
            State(app.clone()),
            peer,
            HeaderMap::new(),
            Json(LoginBody { username: None, password: "right-pass".into(), totp_code: None }),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let raw_cookie = ok.headers()[header::SET_COOKIE].to_str().unwrap().to_owned();
        let tok = raw_cookie.split(';').next().unwrap().split_once('=').unwrap().1;
        assert!(app.db.session_valid(&sha256(tok)));

        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, format!("{COOKIE}={tok}").parse().unwrap());
        logout(State(app.clone()), h).await;
        assert!(!app.db.session_valid(&sha256(tok)));
    }
}
