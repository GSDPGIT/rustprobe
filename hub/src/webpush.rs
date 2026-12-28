//! Browser-native Web Push (`RFC 8292` VAPID ES256 + `RFC 8291` `aes128gcm`
//! ECDH-P256 payload encryption) and iOS Scriptable widget generator (v5.0 D13).

use crate::api::endpoint::*;
use std::{sync::{Arc, OnceLock}, time::Duration};

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

use crate::api::{reply, answer, err, BodyResult, Shared};
use crate::auth::{self, Admin};
use crate::db::{Db, PushClaim, WebPushSubRow};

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
    let mut padded = trimmed.replace('-', "+").replace('_', "/");
    let missing = (4 - padded.len() % 4) % 4;
    padded.extend(std::iter::repeat_n('=', missing));
    B64_STD
        .decode(padded.as_bytes())
        .map_err(|_| anyhow!("invalid base64 encoding"))
}

/// Loads or lazily generates and persists the Hub's P-256 VAPID keypair.
pub fn ensure_vapid_keys(db: &Db) -> Result<(Vec<u8>, String)> {
    vapid_keys_at(db, db.restore_epoch())
}

fn vapid_keys_at(db: &Db, epoch: u64) -> Result<(Vec<u8>, String)> {
    for _ in 0..2 {
        let (observed, published) = db.read_settings(|settings| (
            settings.get("vapid_private_key").cloned(),
            settings.get("vapid_public_key").cloned(),
        ));
        if db.restore_epoch() != epoch { bail!("Web Push superseded by restore"); }
        let (bytes, public) = load_or_generate_vapid(observed.as_deref())?;
        let private = B64_URL.encode(&bytes);
        let ready = observed.as_deref() == Some(private.as_str()) && published.as_deref() == Some(public.as_str());
        if ready || db.publish_vapid_if_unchanged(epoch, observed.as_deref(), &private, &public)? {
            return Ok((bytes, public));
        }
        // Another caller initialized the pair first. Use the committed key.
    }
    bail!("Web Push settings changed during initialization")
}

fn load_or_generate_vapid(stored: Option<&str>) -> Result<(Vec<u8>, String)> {
    let rng = SystemRandom::new();
    if let Some(priv_b64) = stored.filter(|s| !s.is_empty()) {
        if let Ok(pkcs8_bytes) = decode_b64_flexible(priv_b64) {
            if let Ok(kp) =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes, &rng)
            {
                let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
                return Ok((pkcs8_bytes, pub_b64));
            }
        }
    }
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|_| anyhow!("failed to generate P-256 VAPID keypair"))?;
    let pkcs8_bytes = doc.as_ref().to_vec();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes, &rng)
        .map_err(|_| anyhow!("failed to parse generated P-256 PKCS#8"))?;
    let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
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
    msg: &Dispatch,
    sub: &WebPushSubRow,
) -> Result<()> {
    if !app.db.webpush_delivery_allowed(sub.id, msg.epoch)? {
        bail!("Web Push subscription was revoked");
    }
    let endpoint = crate::egress::public_https_url(&sub.endpoint)
        .ok_or_else(|| anyhow!("rejected non-public Web Push endpoint"))?;
    let ua_pub = decode_b64_flexible(&sub.p256dh)?;
    let auth_sec = decode_b64_flexible(&sub.auth)?;
    let body = encrypt_rfc8291_aes128gcm(&ua_pub, &auth_sec, msg.payload.as_bytes())?;
    let auth_hdr = build_vapid_authorization(&msg.key, &sub.endpoint, &msg.from, crate::unix_now())?;
    if let Some(publication) = &msg.publication {
        if !publication.current(&app.db)? { bail!("incident was withdrawn or superseded"); }
    }
    if app.db.restore_epoch() != msg.epoch { bail!("Web Push superseded by restore"); }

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

    if app.db.restore_epoch() != msg.epoch { bail!("Web Push superseded by restore"); }
    match resp.status().as_u16() {
        200..=299 => Ok(()),
        code @ (404 | 410) => {
            app.db.expire_webpush_sub(sub.id, msg.epoch)?;
            bail!("subscription expired (HTTP {code})");
        }
        code => bail!("push service returned HTTP {code}"),
    }
}

// Fan-out jobs share the immutable key, sender and encoded payload.
struct Dispatch {
    epoch: u64,
    publication: Option<Arc<crate::db::PublishedIncident>>,
    key: Vec<u8>,
    from: String,
    payload: String,
}

fn notification_payload(title: &str, body: &str, url: &str) -> String {
    const BUDGET: usize = 3500;
    // Count bytes after JSON escaping. Stop as soon as the prefix is full,
    // without first copying the entire incident into a JSON value.
    fn clip(text: &str, limit: usize) -> (String, usize) {
        let mut used = 0;
        let mut prefix = (0, 0);
        for (index, ch) in text.char_indices() {
            used += match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if used > limit {
                return (format!("{}…", &text[..prefix.0]), prefix.1 + '…'.len_utf8());
            }
            if used + '…'.len_utf8() <= limit {
                prefix = (index + ch.len_utf8(), used);
            }
        }
        (text.to_owned(), used)
    }
    let ts = crate::unix_now();
    // Never cut a click target into a different route. Normal callers supply
    // /admin or a short status page slug.
    let url = if url.is_empty() || url.len() > 512 { "/" } else { url };
    let encode = |title: &str, body: &str| json!({ "title": title, "body": body, "url": url, "ts": ts }).to_string();
    let room = BUDGET - encode("", "").len();
    let (mut title, mut size) = clip(title, room);
    if size > room / 2 && (body.len() > room - size || encode(&title, body).len() > BUDGET) {
        (title, size) = clip(&title, room / 2);
    }
    let (body, _) = clip(body, room - size);
    encode(&title, &body)
}

/// Fans out a Web Push notification to all subscribers of `scope` (`"admin"` or
/// a status page `<slug>`).
pub async fn broadcast_scope(app: &Shared, epoch: u64, scope: &str, title: &str, body: &str, url: &str) -> usize {
    if app.db.restore_epoch() != epoch { return 0; }
    let Ok(subs) = app.db.webpush_subs(scope) else { return 0 };
    broadcast_to(app, epoch, subs, title, body, url, None).await
}

pub(crate) async fn broadcast_to(
    app: &Shared, epoch: u64, subs: Vec<WebPushSubRow>, title: &str, body: &str, url: &str,
    publication: Option<Arc<crate::db::PublishedIncident>>,
) -> usize {
    if subs.is_empty() || app.db.restore_epoch() != epoch { return 0; }
    let Ok((key, _)) = vapid_keys_at(&app.db, epoch) else { return 0 };
    let from = app.db.get("site_url").unwrap_or_default();
    let payload = notification_payload(title, body, url);

    const FANOUT_PARALLELISM: usize = 8;
    static DELIVERY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
    let message = Arc::new(Dispatch { epoch, key, from, payload, publication });
    let mut sent = 0;
    let mut jobs = tokio::task::JoinSet::new();
    for sub in subs {
        if jobs.len() == FANOUT_PARALLELISM {
            sent += usize::from(matches!(jobs.join_next().await, Some(Ok(true))));
        }
        if app.db.restore_epoch() != epoch { return 0; }
        let app = app.clone();
        let msg = message.clone();
        jobs.spawn(async move {
            let Ok(_permit) = DELIVERY.acquire().await else { return false };
            send_single_webpush(&app, &msg, &sub).await.is_ok()
        });
    }
    while let Some(result) = jobs.join_next().await {
        sent += usize::from(matches!(result, Ok(true)));
    }
    if app.db.restore_epoch() == epoch { sent } else { 0 }
}

// ---- HTTP Handlers ----

pub async fn vapid_public_key(State(app): State<Shared>) -> Response {
    reply::field("public_key", ensure_vapid_keys(&app.db).map(|(_, key)| key))
}

input_models! {
    pub(crate) SubscribeKeys {
        p256dh: String,
        auth: String,
    }
    pub(crate) SubscribeBody {
        page_id: Option<i64>,
        scope: String => (default = "default_admin_scope"),
        endpoint: String,
        keys: SubscribeKeys,
    }
    pub(crate) SubscriptionRequest {
        page_id: Option<i64>,
        scope: String,
        endpoint: String,
        auth: String,
        cancel: bool => (default),
    }
}

fn default_admin_scope() -> String {
    "admin".into()
}

fn status_push_scope(scope: &str) -> String {
    let scope = scope.trim().to_ascii_lowercase();
    match scope.as_str() {
        "admin" => scope,
        page if page.starts_with("status:") => scope,
        _ => format!("status:{scope}"),
    }
}

fn subscription_scope(
    app: &Shared, scope: &str, expected: Option<i64>, headers: &HeaderMap, denied: &'static str,
) -> Result<(Option<String>, Option<i64>), Response> {
    if scope == "admin" {
        let session = auth::current_session(headers).filter(|_| auth::authed(app, headers));
        return session.map(|s| (Some(s), None)).ok_or_else(|| answer(StatusCode::FORBIDDEN, denied));
    }
    let missing = || answer(StatusCode::NOT_FOUND, "状态页不存在");
    let page = scope.strip_prefix("status:").filter(|slug| (1..=48).contains(&slug.len())).ok_or_else(missing)?;
    let current = app.db.status_page_by_slug(page).map_err(err)?.ok_or_else(missing)?;
    if expected.is_some_and(|id| id != current.id) {
        return Err(answer(StatusCode::CONFLICT, "状态页已变化，请刷新后重试"));
    }
    Ok((None, Some(current.id)))
}

pub async fn subscribe(
    (State(app), ConnectInfo(peer), headers): PeerRequest,
    body: BodyResult<SubscribeBody>,
) -> ApiResult {
    let Json(b) = body.map_err(|err| answer(StatusCode::BAD_REQUEST, err.body_text()))?;
    let scope = status_push_scope(&b.scope);
    let (session, page_id) = subscription_scope(&app, &scope, b.page_id, &headers, "订阅管理端告警需要管理员权限")?;
    let public_source = session.is_none().then(|| auth::client_ip(&app, &headers, peer.ip()));
    if let Some(ip) = public_source {
        static PUBLIC_SUBS: OnceLock<auth::Throttle> = OnceLock::new();
        if !PUBLIC_SUBS.get_or_init(Default::default).allow_attempt(ip) {
            return Err(answer(StatusCode::TOO_MANY_REQUESTS, "订阅次数过多，请稍后再试"));
        }
    }
    let endpoint = b.endpoint.trim();
    if endpoint.len() > 1024 || crate::egress::public_https_url(endpoint).is_none() {
        return Err(answer(StatusCode::BAD_REQUEST, "Web Push Endpoint 必须为合法的公网 HTTPS 地址"));
    }
    let Ok(ua_pub) = decode_b64_flexible(&b.keys.p256dh) else {
        return Err(answer(StatusCode::BAD_REQUEST, "p256dh 公钥编码无效"));
    };
    let Ok(auth_sec) = decode_b64_flexible(&b.keys.auth) else {
        return Err(answer(StatusCode::BAD_REQUEST, "auth 密钥编码无效"));
    };
    if ua_pub.len() != 65 || ua_pub[0] != 0x04 || auth_sec.len() != 16 {
        return Err(answer(StatusCode::BAD_REQUEST, "Web Push 订阅密钥长度不符合 P-256 规范"));
    }
    let p256dh = B64_URL.encode(ua_pub);
    let auth = B64_URL.encode(auth_sec);
    let claim = PushClaim { scope: &scope, page_id, endpoint, auth: &auth, session: session.as_deref() };
    app.db.register_push(claim, &p256dh, public_source).map(reply::record).map_err(crate::api::fail)
}

pub async fn subscription(
    (State(app), headers): SiteRequest,
    Json(req): Json<SubscriptionRequest>,
) -> ApiResult {
    let scope = status_push_scope(&req.scope);
    let (session, page_id) = subscription_scope(&app, &scope, req.page_id, &headers, "管理端告警需要管理员权限")?;
    if req.endpoint.len() > 1024 {
        return Err(answer(StatusCode::BAD_REQUEST, "订阅地址过长"));
    }
    let auth = match decode_b64_flexible(&req.auth) {
        Ok(bytes) if bytes.len() == 16 => B64_URL.encode(bytes),
        _ => return Err(answer(StatusCode::BAD_REQUEST, "订阅认证值无效")),
    };
    let claim = PushClaim { scope: &scope, page_id, endpoint: &req.endpoint, auth: &auth, session: session.as_deref() };
    Ok(reply::field("active", app.db.push_subscription(claim, req.cancel)))
}

pub async fn test_webpush(Admin(app): Admin) -> Response {
    let epoch = app.db.restore_epoch();
    let subs = match app.db.webpush_subs("admin") {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    if subs.is_empty() {
        return answer(StatusCode::BAD_REQUEST, "当前还没有已订阅的浏览器设备，请先点击「开启当前浏览器推送」");
    }
    let sent = broadcast_scope(
        &app,
        epoch,
        "admin",
        "RustProbe Web Push 测试",
        "浏览器原生 VAPID 锁屏推送通道已连通！",
        "/admin",
    )
    .await;
    if epoch != app.db.restore_epoch() {
        return answer(StatusCode::CONFLICT, "数据库已恢复，请重新检查订阅设备");
    }
    if sent == 0 {
        return answer(StatusCode::BAD_GATEWAY, "推送投递未成功，订阅可能已过期");
    }
    Json(serde_json::json!({ "ok": true, "sent": sent })).into_response()
}

// ---- iOS Scriptable Desktop Widget Generator ----

pub async fn scriptable_widget(
    (State(app), headers): SiteRequest,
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
const API_KEY = "PASTE_YOUR_RUSTPROBE_WIDGET_KEY";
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

#[test]
fn long_notification_keeps_the_target_and_respects_the_json_budget() {
    for text in ["服务🟠", "\u{0001}", "\n\t\"\\", "warning"] {
        let title = text.repeat(1200);
        let body = format!("事件详情 {}", text.repeat(4000));
        let payload = notification_payload(&title, &body, "/s/east");
        assert!(payload.len() <= 3500, "{} bytes", payload.len());
        let fields: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(fields["url"], "/s/east");
        for (key, original) in [("title", title), ("body", body)] {
            let prefix = fields[key].as_str().unwrap().strip_suffix('…').unwrap();
            assert!(!prefix.is_empty() && original.starts_with(prefix));
        }
    }
}

#[test]
fn long_ascii_alert_keeps_more_than_the_first_400_characters() {
    let body = format!("{} unavailable {}", "x".repeat(500), "y".repeat(4000));
    let data = notification_payload("offline", &body, "/admin");
    assert!(data.len() <= 3500 && data.contains("unavailable"));
    let short = notification_payload("标题", "短消息\n\"详情\"", "");
    let fields: serde_json::Value = serde_json::from_str(&short).unwrap();
    assert_eq!(fields["title"], "标题");
    assert_eq!(fields["body"], "短消息\n\"详情\"");
    assert_eq!(fields["url"], "/");
}

#[test]
fn notification_preserves_exact_fit_and_never_splits_the_click_target() {
    let empty = notification_payload("", "", "/admin");
    let title = "长".repeat(900);
    let body = "b".repeat(3500 - empty.len() - title.len());
    let full = notification_payload(&title, &body, "/admin");
    assert_eq!(full.len(), 3500);
    assert!(full.contains(&body) && full.contains(&title));
    let controls: String = (0..=31).map(char::from).collect();
    for length in [0, 1, 511, 512, 513, 6000] {
        let url = "\0".repeat(length);
        let sent = notification_payload(&controls.repeat(100), &controls.repeat(100), &url);
        let fields: serde_json::Value = serde_json::from_str(&sent).unwrap();
        assert!(sent.len() <= 3500);
        assert_eq!(fields["url"], if (1..=512).contains(&length) { &url } else { "/" });
    }
}

scenarios!(@group check (db = Db::memory()) {
    initial_webpush_settings_are_published_as_a_pair {
        db.conn().execute_batch(
            "CREATE TEMP TRIGGER reject_public BEFORE INSERT ON setting
             WHEN NEW.key = 'vapid_public_key' BEGIN SELECT RAISE(ABORT, 'full'); END;"
        )?;
        assert!(ensure_vapid_keys(&db).is_err());
        assert!(db.get("vapid_private_key").is_none());
        assert!(db.get("vapid_public_key").is_none());
        let partial: i64 = db.conn().query_row(
            "SELECT COUNT(*) FROM setting WHERE key IN ('vapid_private_key', 'vapid_public_key')",
            [], |row| row.get(0),
        )?;
        assert_eq!(partial, 0);
        db.conn().execute_batch("DROP TRIGGER reject_public;")?;
        let (_, active) = ensure_vapid_keys(&db)?;
        assert_eq!(db.get("vapid_public_key").as_ref(), Some(&active));
    }

    stale_initialization_cannot_write_after_restore_or_replace_another_publication {
        let epoch = db.restore_epoch();
        let current = db.bump_restore_epoch();
        assert!(!db.publish_vapid_if_unchanged(epoch, None, "obsolete", "old")?);
        assert!(vapid_keys_at(&db, epoch).is_err());
        assert!(db.get("vapid_public_key").is_none());
        let (_, key) = ensure_vapid_keys(&db)?;
        assert!(!db.publish_vapid_if_unchanged(current, None, "obsolete", "old")?);
        db.set("vapid_public_key", "")?;
        let (_, recovered) = ensure_vapid_keys(&db)?;
        assert_eq!(key, recovered);
        assert_eq!(db.get("vapid_public_key").as_ref(), Some(&key));
    }

    concurrent_first_page_loads_get_the_same_webpush_public_key {
        let gate = std::sync::Barrier::new(12);
        let issued = std::thread::scope(|scope| {
            let pending = (0..12).map(|_| scope.spawn(|| {
                gate.wait();
                ensure_vapid_keys(&db).unwrap().1
            })).collect::<Vec<_>>();
            pending.into_iter().map(|job| job.join().unwrap()).collect::<Vec<_>>()
        });
        let (_, active) = ensure_vapid_keys(&db)?;
        assert!(issued.iter().all(|public| *public == active));
        assert_eq!(db.get("vapid_public_key").as_ref(), Some(&active));
    }

    vapid_es256_jwt_and_rfc8291_aes128gcm_encryption_produce_valid_frames {
        let (pkcs8, pub_b64) = ensure_vapid_keys(&db).unwrap();
        let pub_raw = B64_URL.decode(pub_b64.as_bytes())?;
        assert_eq!(pub_raw.len(), 65);
        assert_eq!(pub_raw[0], 0x04);

        let auth_hdr = build_vapid_authorization(
            &pkcs8,
            "https://fcm.googleapis.com/fcm/send/abc",
            "https://probe.example.com",
            1_700_000_000,
        )?;
        assert!(auth_hdr.starts_with("vapid t="));
        assert!(auth_hdr.contains(&format!(", k={pub_b64}")));
        let jwt = auth_hdr
            .strip_prefix("vapid t=")
            .and_then(|text| text.split(',').next())
            .ok_or_else(|| anyhow::anyhow!("missing VAPID token"))?;
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let sig_bytes = B64_URL.decode(parts[2].as_bytes())?;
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
});
