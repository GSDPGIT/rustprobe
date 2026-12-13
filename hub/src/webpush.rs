//! Browser-native Web Push (`RFC 8292` VAPID ES256 + `RFC 8291` `aes128gcm`
//! ECDH-P256 payload encryption) and iOS Scriptable widget generator (v5.0 D13).

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine as _;
use chrono::Utc;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::Deserialize;

use crate::api::{answer, err, BodyResult, Shared};
use crate::auth::{self, Admin};
use crate::db::{Db, WebPushSubRow};

const WEBPUSH_TIMEOUT: Duration = Duration::from_secs(8);

struct HkdfLen(usize);

impl KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn decode_b64_flexible(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim().trim_end_matches('=');
    if let Ok(b) = B64_URL.decode(trimmed.as_bytes()) {
        return Ok(b);
    }
    let std_norm: String = trimmed
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let pad = (4 - (std_norm.len() % 4)) % 4;
    let padded = format!("{std_norm}{}", "=".repeat(pad));
    B64_STD
        .decode(padded.as_bytes())
        .map_err(|_| anyhow!("invalid base64 encoding"))
}

/// Loads or lazily generates and persists the Hub's P-256 VAPID keypair.
pub fn ensure_vapid_keys(db: &Db) -> Result<(Vec<u8>, String)> {
    let rng = SystemRandom::new();
    if let Some(priv_b64) = db.get("vapid_private_key").filter(|s| !s.is_empty()) {
        if let Ok(pkcs8_bytes) = decode_b64_flexible(&priv_b64) {
            if let Ok(kp) =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes, &rng)
            {
                let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
                if db.get("vapid_public_key").as_deref() != Some(pub_b64.as_str()) {
                    let _ = db.set("vapid_public_key", &pub_b64);
                }
                return Ok((pkcs8_bytes, pub_b64));
            }
        }
    }
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|_| anyhow!("failed to generate P-256 VAPID keypair"))?;
    let pkcs8_bytes = doc.as_ref().to_vec();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes, &rng)
        .map_err(|_| anyhow!("failed to parse generated P-256 PKCS#8"))?;
    let priv_b64 = B64_URL.encode(&pkcs8_bytes);
    let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
    db.set("vapid_private_key", &priv_b64)?;
    db.set("vapid_public_key", &pub_b64)?;
    Ok((pkcs8_bytes, pub_b64))
}

fn endpoint_origin(endpoint: &str) -> Result<String> {
    let parsed = reqwest::Url::parse(endpoint).map_err(|_| anyhow!("invalid push endpoint URL"))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("push endpoint missing host"))?;
    Ok(match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Builds an `RFC 8292` `vapid t=<jwt>, k=<pub_key>` Authorization header value.
pub fn build_vapid_authorization(
    pkcs8_der: &[u8],
    endpoint: &str,
    subject: &str,
    now: i64,
) -> Result<String> {
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8_der, &rng)
        .map_err(|_| anyhow!("invalid VAPID PKCS#8 key"))?;
    let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
    let aud = endpoint_origin(endpoint)?;
    let exp = now.saturating_add(12 * 3_600);
    let sub = if subject.starts_with("https://") || subject.starts_with("mailto:") {
        subject
    } else {
        "mailto:admin@rustprobe.example"
    };

    let header_b64 = B64_URL.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({
        "aud": aud,
        "exp": exp,
        "sub": sub,
    });
    let claims_b64 = B64_URL.encode(claims.to_string().as_bytes());
    let signing_input = format!("{header_b64}.{claims_b64}");
    let sig = kp
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| anyhow!("VAPID ES256 signing failed"))?;
    let sig_b64 = B64_URL.encode(sig.as_ref());
    Ok(format!("vapid t={signing_input}.{sig_b64}, k={pub_b64}"))
}

/// Encrypts `plaintext` using `RFC 8291` (`aes128gcm` + ECDH P-256 + HKDF-SHA256).
pub fn encrypt_rfc8291_aes128gcm(
    ua_pub_raw: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    if ua_pub_raw.len() != 65 || ua_pub_raw[0] != 0x04 {
        bail!("subscriber p256dh key must be 65-byte uncompressed P-256 point");
    }
    if auth_secret.len() != 16 {
        bail!("subscriber auth secret must be 16 bytes");
    }
    if plaintext.len() > 3800 {
        bail!("Web Push payload exceeds 4 KiB frame budget");
    }

    let rng = SystemRandom::new();
    let as_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
        .map_err(|_| anyhow!("ECDH key generation failed"))?;
    let as_pub = as_priv
        .compute_public_key()
        .map_err(|_| anyhow!("ECDH public key computation failed"))?;
    let as_pub_bytes = as_pub.as_ref();

    let peer_pub = UnparsedPublicKey::new(&ECDH_P256, ua_pub_raw);
    let ecdh_secret: [u8; 32] = agree_ephemeral(as_priv, &peer_pub, |shared| {
        if shared.len() != 32 {
            return Err(ring::error::Unspecified);
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(shared);
        Ok(arr)
    })
    .map_err(|_| anyhow!("ECDH P-256 key agreement failed"))?
    .map_err(|_| anyhow!("ECDH P-256 shared secret length mismatch"))?;

    // IKM = HKDF-SHA256(salt=auth_secret, ikm=ecdh_secret, info="WebPush: info\0" || ua_pub || as_pub, L=32)
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_pub_raw);
    key_info.extend_from_slice(as_pub_bytes);

    let prk_auth = Salt::new(HKDF_SHA256, auth_secret).extract(&ecdh_secret);
    let key_info_refs = [key_info.as_slice()];
    let mut ikm = [0u8; 32];
    prk_auth
        .expand(&key_info_refs, HkdfLen(32))
        .map_err(|_| anyhow!("HKDF WebPush info expand failed"))?
        .fill(&mut ikm)
        .map_err(|_| anyhow!("HKDF WebPush info fill failed"))?;

    let salt = rand::random::<[u8; 16]>();
    let prk = Salt::new(HKDF_SHA256, &salt).extract(&ikm);

    let cek_info = [b"Content-Encoding: aes128gcm\0".as_slice()];
    let mut cek = [0u8; 16];
    prk.expand(&cek_info, HkdfLen(16))
        .map_err(|_| anyhow!("HKDF CEK expand failed"))?
        .fill(&mut cek)
        .map_err(|_| anyhow!("HKDF CEK fill failed"))?;

    let nonce_info = [b"Content-Encoding: nonce\0".as_slice()];
    let mut nonce = [0u8; 12];
    prk.expand(&nonce_info, HkdfLen(12))
        .map_err(|_| anyhow!("HKDF nonce expand failed"))?
        .fill(&mut nonce)
        .map_err(|_| anyhow!("HKDF nonce fill failed"))?;

    let unbound = UnboundKey::new(&AES_128_GCM, &cek).map_err(|_| anyhow!("AES-128-GCM key init"))?;
    let aead_key = LessSafeKey::new(unbound);
    let mut record = Vec::with_capacity(plaintext.len() + 1 + 16);
    record.extend_from_slice(plaintext);
    record.push(0x02); // Final record delimiter (RFC 8188 Section 2)
    aead_key
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut record)
        .map_err(|_| anyhow!("AES-128-GCM seal failed"))?;

    // RFC 8188 header: salt(16) || rs(4, 4096) || idlen(1, 65) || keyid(65) || ciphertext
    let mut out = Vec::with_capacity(86 + record.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&4096u32.to_be_bytes());
    out.push(as_pub_bytes.len() as u8);
    out.extend_from_slice(as_pub_bytes);
    out.extend_from_slice(&record);
    Ok(out)
}

async fn send_single_webpush(
    app: &Shared,
    pkcs8_der: &[u8],
    subject: &str,
    sub: &WebPushSubRow,
    payload_bytes: &[u8],
) -> Result<()> {
    if !app.db.webpush_delivery_allowed(sub.id)? {
        bail!("Web Push subscription was revoked");
    }
    let endpoint = crate::egress::public_https_url(&sub.endpoint)
        .ok_or_else(|| anyhow!("rejected non-public Web Push endpoint"))?;
    let ua_pub = decode_b64_flexible(&sub.p256dh)?;
    let auth_sec = decode_b64_flexible(&sub.auth)?;
    let body = encrypt_rfc8291_aes128gcm(&ua_pub, &auth_sec, payload_bytes)?;
    let auth_hdr = build_vapid_authorization(pkcs8_der, &sub.endpoint, subject, Utc::now().timestamp())?;

    let resp = tokio::time::timeout(
        WEBPUSH_TIMEOUT,
        crate::egress::public_client()?
            .post(endpoint)
            .header(header::AUTHORIZATION, auth_hdr)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_ENCODING, "aes128gcm")
            .header("TTL", "86400")
            .header("Urgency", "high")
            .body(body)
            .send(),
    )
    .await
    .map_err(|_| anyhow!("Web Push HTTP timeout"))??;

    let code = resp.status().as_u16();
    if code == 404 || code == 410 {
        let _ = app.db.delete_webpush_sub(sub.id);
        bail!("subscription expired (HTTP {code})");
    }
    if !(200..300).contains(&code) {
        bail!("push service returned HTTP {code}");
    }
    Ok(())
}

/// Fans out a Web Push notification to all subscribers of `scope` (`"admin"` or
/// a status page `<slug>`).
pub async fn broadcast_scope(app: &Shared, scope: &str, title: &str, body: &str, url: &str) -> usize {
    let Ok(subs) = app.db.webpush_subs(scope) else { return 0 };
    if subs.is_empty() {
        return 0;
    }
    let Ok((pkcs8_der, _)) = ensure_vapid_keys(&app.db) else { return 0 };
    let site_url = app.db.get("site_url").unwrap_or_default();
    let payload = serde_json::json!({
        "title": title,
        "body": body,
        "url": if url.is_empty() { "/" } else { url },
        "ts": Utc::now().timestamp(),
    });
    let mut payload_str = payload.to_string();
    if payload_str.len() > 3500 {
        let truncated: String = body.chars().take(400).collect();
        payload_str = serde_json::json!({
            "title": title,
            "body": truncated,
            "url": if url.is_empty() { "/" } else { url },
            "ts": Utc::now().timestamp(),
        })
        .to_string();
    }
    const FANOUT_PARALLELISM: usize = 8;
    static DELIVERY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
    let mut sent = 0usize;
    let mut remaining = subs.into_iter();
    let mut running = tokio::task::JoinSet::new();
    loop {
        while running.len() < FANOUT_PARALLELISM {
            let Some(sub) = remaining.next() else { break };
            let (app, key, from, payload) = (app.clone(), pkcs8_der.clone(), site_url.clone(), payload_str.clone());
            running.spawn(async move {
                let Ok(_permit) = DELIVERY.acquire().await else { return false };
                send_single_webpush(&app, &key, &from, &sub, payload.as_bytes()).await.is_ok()
            });
        }
        match running.join_next().await {
            Some(Ok(true)) => sent += 1,
            Some(_) => {}
            None => break,
        }
    }
    sent
}

// ---- HTTP Handlers ----

pub async fn vapid_public_key(State(app): State<Shared>) -> Response {
    match ensure_vapid_keys(&app.db) {
        Ok((_, pub_b64)) => Json(serde_json::json!({ "public_key": pub_b64 })).into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
pub struct SubscribeKeys {
    pub p256dh: String,
    pub auth: String,
}

#[derive(Deserialize)]
pub struct SubscribeBody {
    #[serde(default = "default_admin_scope")]
    pub scope: String,
    pub endpoint: String,
    pub keys: SubscribeKeys,
}

fn default_admin_scope() -> String {
    "admin".into()
}

fn status_push_scope(scope: &str) -> String {
    let scope = scope.trim().to_ascii_lowercase();
    if scope == "admin" || scope.starts_with("status:") {
        scope
    } else {
        format!("status:{scope}")
    }
}

fn subscription_scope(app: &Shared, scope: &str, headers: &HeaderMap) -> Result<Option<Option<String>>> {
    if scope == "admin" {
        return Ok(auth::current_session(headers)
            .filter(|_| auth::authed(app, headers))
            .map(Some));
    }
    let Some(slug) = scope.strip_prefix("status:") else { return Ok(None) };
    if slug.is_empty() || slug.len() > 48 || app.db.status_page_by_slug(slug)?.is_none() {
        return Ok(None);
    }
    Ok(Some(None))
}

pub async fn subscribe(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: BodyResult<SubscribeBody>,
) -> Response {
    let Json(b) = match body {
        Ok(v) => v,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let scope = status_push_scope(&b.scope);
    let session = match subscription_scope(&app, &scope, &headers) {
        Ok(Some(session)) => session,
        Ok(None) if scope == "admin" => return answer(StatusCode::FORBIDDEN, "订阅管理端告警需要管理员权限"),
        Ok(None) => return answer(StatusCode::NOT_FOUND, "状态页不存在"),
        Err(e) => return err(e),
    };
    let public_source = if session.is_none() {
        static PUBLIC_SUBS: std::sync::OnceLock<auth::Throttle> = std::sync::OnceLock::new();
        let attempts = PUBLIC_SUBS.get_or_init(Default::default);
        let ip = auth::client_ip(&app, &headers, peer.ip());
        if !attempts.allow_attempt(ip) {
            return answer(StatusCode::TOO_MANY_REQUESTS, "订阅次数过多，请稍后再试");
        }
        Some(ip)
    } else {
        None
    };
    let endpoint = b.endpoint.trim();
    if endpoint.len() > 1024 || crate::egress::public_https_url(endpoint).is_none() {
        return answer(StatusCode::BAD_REQUEST, "Web Push Endpoint 必须为合法的公网 HTTPS 地址");
    }
    let Ok(ua_pub) = decode_b64_flexible(&b.keys.p256dh) else {
        return answer(StatusCode::BAD_REQUEST, "p256dh 公钥编码无效");
    };
    let Ok(auth_sec) = decode_b64_flexible(&b.keys.auth) else {
        return answer(StatusCode::BAD_REQUEST, "auth 密钥编码无效");
    };
    if ua_pub.len() != 65 || ua_pub[0] != 0x04 || auth_sec.len() != 16 {
        return answer(StatusCode::BAD_REQUEST, "Web Push 订阅密钥长度不符合 P-256 规范");
    }
    let result = match public_source {
        Some(ip) => app.db.upsert_webpush_sub_from_client(
            &scope,
            endpoint,
            &B64_URL.encode(&ua_pub),
            &B64_URL.encode(&auth_sec),
            ip,
        ),
        None => app.db.upsert_webpush_sub(
            &scope,
            endpoint,
            &B64_URL.encode(&ua_pub),
            &B64_URL.encode(&auth_sec),
            session.as_deref(),
        ),
    };
    match result {
        Ok(id) => Json(serde_json::json!({ "ok": true, "id": id })).into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
pub struct SubscriptionRequest {
    scope: String,
    endpoint: String,
    auth: String,
    #[serde(default)]
    cancel: bool,
}

pub async fn subscription(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<SubscriptionRequest>,
) -> Response {
    let scope = status_push_scope(&req.scope);
    let session = match subscription_scope(&app, &scope, &headers) {
        Ok(Some(session)) => session,
        Ok(None) if scope == "admin" => return answer(StatusCode::FORBIDDEN, "管理端告警需要管理员权限"),
        Ok(None) => return answer(StatusCode::NOT_FOUND, "状态页不存在"),
        Err(e) => return err(e),
    };
    if req.endpoint.len() > 1024 {
        return answer(StatusCode::BAD_REQUEST, "订阅地址过长");
    }
    let Ok(auth) = decode_b64_flexible(&req.auth) else {
        return answer(StatusCode::BAD_REQUEST, "订阅认证值无效");
    };
    if auth.len() != 16 {
        return answer(StatusCode::BAD_REQUEST, "订阅认证值无效");
    }
    let auth = B64_URL.encode(auth);
    let result = if req.cancel {
        app.db.unsubscribe_webpush(&scope, &req.endpoint, session.as_deref(), &auth).map(|()| false)
    } else {
        app.db.webpush_subscription_active(&scope, &req.endpoint, session.as_deref(), &auth)
    };
    match result {
        Ok(active) => Json(serde_json::json!({ "active": active })).into_response(),
        Err(e) => err(e),
    }
}

pub async fn test_webpush(Admin(app): Admin) -> Response {
    let subs = match app.db.webpush_subs("admin") {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if subs.is_empty() {
        return answer(StatusCode::BAD_REQUEST, "当前还没有已订阅的浏览器设备，请先点击「开启当前浏览器推送」");
    }
    let sent = broadcast_scope(
        &app,
        "admin",
        "RustProbe Web Push 测试",
        "浏览器原生 VAPID 锁屏推送通道已连通！",
        "/admin",
    )
    .await;
    if sent == 0 {
        return answer(StatusCode::BAD_GATEWAY, "推送投递未成功，订阅可能已过期");
    }
    Json(serde_json::json!({ "ok": true, "sent": sent })).into_response()
}

// ---- iOS Scriptable Desktop Widget Generator ----

pub async fn scriptable_widget(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Response {
    let site_title = app
        .db
        .get("site_name")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "RustProbe".into());
    let base_url = app
        .db
        .get("site_url")
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_owned())
        .or_else(|| {
            headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(|h| format!("https://{h}"))
        })
        .unwrap_or_else(|| "https://probe.example.com".into());

    let safe_title = serde_json::Value::String(site_title);
    let safe_base = serde_json::Value::String(base_url);

    let script = format!(
        r##"// Variables used by Scriptable.
// These must be at the very top of the file. Do not edit.
// icon-color: deep-blue; icon-glyph: server;

// RustProbe iOS Scriptable Fleet Widget
const HUB_URL = {safe_base};
const API_KEY = "PASTE_YOUR_LP_WIDGET_KEY";
const TITLE = {safe_title};

async function fetchFleet() {{
  const req = new Request(`${{HUB_URL}}/api/v1/widget`);
  req.headers = {{ "Authorization": `Bearer ${{API_KEY}}` }};
  req.timeoutInterval = 8;
  return await req.loadJSON();
}}

const w = new ListWidget();
w.backgroundColor = new Color("#0b1120");
w.setPadding(14, 16, 14, 16);

try {{
  const data = await fetchFleet();
  const s = data.summary || {{ total: 0, online: 0, offline: 0 }};

  const hdr = w.addStack();
  hdr.centerAlignContent();
  const titleTxt = hdr.addText(TITLE);
  titleTxt.font = Font.boldSystemFont(13);
  titleTxt.textColor = new Color("#f8fafc");
  hdr.addSpacer();
  const badge = hdr.addText(`${{s.online}}/${{s.total}} 在线`);
  badge.font = Font.semiboldMonospacedSystemFont(11);
  badge.textColor = s.offline > 0 ? new Color("#fb7185") : new Color("#34d399");

  w.addSpacer(8);

  const nodes = (data.nodes || []).slice(0, 4);
  for (const n of nodes) {{
    const row = w.addStack();
    row.centerAlignContent();
    const dot = row.addText(n.online ? "● " : "○ ");
    dot.font = Font.systemFont(9);
    dot.textColor = n.online ? new Color("#34d399") : new Color("#ef4444");

    const name = row.addText(n.name);
    name.font = Font.mediumSystemFont(11);
    name.textColor = new Color("#e2e8f0");
    name.lineLimit = 1;
    row.addSpacer();

    const cpu = n.metrics && typeof n.metrics.cpu === "number" ? `${{Math.round(n.metrics.cpu)}}%` : "--";
    const stat = row.addText(cpu);
    stat.font = Font.regularMonospacedSystemFont(10);
    stat.textColor = new Color("#94a3b8");
    w.addSpacer(3);
  }}
}} catch (err) {{
  const t = w.addText(`${{TITLE}}: 连接失败`);
  t.font = Font.boldSystemFont(12);
  t.textColor = new Color("#f87171");
  w.addSpacer(4);
  const sub = w.addText(String(err));
  sub.font = Font.systemFont(10);
  sub.textColor = new Color("#94a3b8");
}}

if (config.runsInWidget) {{
  Script.setWidget(w);
}} else {{
  await w.presentMedium();
}}
Script.complete();
"##
    );

    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        script,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vapid_es256_jwt_and_rfc8291_aes128gcm_encryption_produce_valid_frames() {
        let db = Db::open(":memory:").unwrap();
        let (pkcs8, pub_b64) = ensure_vapid_keys(&db).unwrap();
        let pub_raw = B64_URL.decode(pub_b64.as_bytes()).unwrap();
        assert_eq!(pub_raw.len(), 65);
        assert_eq!(pub_raw[0], 0x04);

        let auth_hdr = build_vapid_authorization(
            &pkcs8,
            "https://fcm.googleapis.com/fcm/send/abc",
            "https://probe.example.com",
            1_700_000_000,
        )
        .unwrap();
        assert!(auth_hdr.starts_with("vapid t="));
        assert!(auth_hdr.contains(&format!(", k={pub_b64}")));
        let jwt = auth_hdr
            .strip_prefix("vapid t=")
            .unwrap()
            .split(',')
            .next()
            .unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let sig_bytes = B64_URL.decode(parts[2].as_bytes()).unwrap();
        assert_eq!(sig_bytes.len(), 64, "ES256 JWS signature must be 64-byte raw R||S");

        // Simulate browser subscriber P-256 ECDH public key + 16-byte auth secret
        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let ua_pub = ua_priv.compute_public_key().unwrap();
        let auth_sec = [0x42u8; 16];

        let plaintext = br#"{"title":"Alert","body":"HK-01 offline"}"#;
        let encrypted = encrypt_rfc8291_aes128gcm(ua_pub.as_ref(), &auth_sec, plaintext).unwrap();
        // 86-byte aes128gcm header + plaintext + 1 delimiter byte + 16-byte GCM tag
        assert_eq!(encrypted.len(), 86 + plaintext.len() + 1 + 16);
        assert_eq!(&encrypted[16..20], &4096u32.to_be_bytes());
        assert_eq!(encrypted[20], 65);
        assert_eq!(encrypted[21], 0x04);
    }
}
