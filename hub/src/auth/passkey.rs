//! Native WebAuthn Passkeys (ES256 & Ed25519) with inline CBOR decoding,
//! strict origin/UV verification, and sign-count clone detection.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::warn;

use super::session::{
    client_ip, configured_site, constant_eq, fresh_session_pair, is_loopback, make_session_cookie,
    sha256, with_cookies, Throttle,
};
use crate::api::{answer, fail, Admin};
use crate::db::PasskeyRecord;
use crate::{App, Shared, Shown};

const CHALLENGE_TTL: Duration = Duration::from_secs(300);
const LOGIN_CAP: usize = 1024;
const REGISTER_CAP: usize = 64;
const USER_HANDLE: &[u8; 16] = b"lee-probe-admin!";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Purpose {
    Register,
    Login,
}

#[derive(PartialEq, Eq)]
struct ExpectedOrigin {
    rp_id: String,
    origin: String,
}

type PoolMap = Mutex<HashMap<String, (ExpectedOrigin, Instant)>>;

#[derive(Default)]
pub struct Challenges {
    register: PoolMap,
    login: PoolMap,
}

impl Challenges {
    fn pool_for(&self, purpose: Purpose) -> (&PoolMap, usize) {
        match purpose {
            Purpose::Register => (&self.register, REGISTER_CAP),
            Purpose::Login => (&self.login, LOGIN_CAP),
        }
    }

    fn issue(&self, purpose: Purpose, origin: ExpectedOrigin) -> String {
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let (pool, cap) = self.pool_for(purpose);
        let mut map = crate::db::lock(pool);
        if map.len() >= cap {
            map.retain(|_, (_, ts)| ts.elapsed() < CHALLENGE_TTL);
            if map.len() >= cap {
                if let Some(oldest) = map.iter().min_by_key(|(_, (_, ts))| *ts).map(|(k, _)| k.clone()) {
                    map.remove(&oldest);
                }
            }
        }
        map.insert(token.clone(), (origin, Instant::now()));
        token
    }

    fn consume(&self, challenge: &str, purpose: Purpose) -> Option<ExpectedOrigin> {
        let (pool, _) = self.pool_for(purpose);
        let (origin, ts) = crate::db::lock(pool).remove(challenge)?;
        (ts.elapsed() < CHALLENGE_TTL).then_some(origin)
    }
}

fn resolve_origin(app: &App, headers: &HeaderMap) -> Result<ExpectedOrigin> {
    let explicit = configured_site(app);
    let pinned = explicit.is_some();
    let raw = explicit.unwrap_or_else(|| {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("localhost");
        let scheme = if app.secure_cookies(headers) { "https" } else { "http" };
        format!("{scheme}://{host}")
    });
    let parsed = reqwest::Url::parse(&raw).context(Shown("通行密钥站点地址无效".into()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        refuse!("通行密钥站点地址只能包含协议、主机和端口");
    }
    let Some(host) = parsed.host_str() else {
        refuse!("通行密钥站点地址缺少主机");
    };
    let rp_id = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let local = is_loopback(&rp_id);
    if !pinned && !local {
        refuse!("生产环境启用通行密钥前，请配置 HTTPS 站点地址（site_url / --site）");
    }
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && local) {
        refuse!("WebAuthn 通行密钥要求通过 HTTPS 访问");
    }
    Ok(ExpectedOrigin {
        rp_id,
        origin: parsed.origin().ascii_serialization(),
    })
}

fn decode_b64url(raw: &str) -> Result<Vec<u8>> {
    let clean: String = raw
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            ch => ch,
        })
        .collect();
    URL_SAFE_NO_PAD
        .decode(clean.as_bytes())
        .map_err(|e| anyhow!("invalid base64url: {e}"))
}

fn check_client_data(
    bytes: &[u8],
    challenges: &Challenges,
    purpose: Purpose,
) -> Result<(String, [u8; 32])> {
    #[derive(Deserialize)]
    struct ClientData {
        #[serde(rename = "type")]
        kind: String,
        challenge: String,
        origin: String,
        #[serde(default, rename = "crossOrigin")]
        cross_origin: bool,
        #[serde(rename = "topOrigin")]
        top_origin: Option<String>,
    }
    let expected_kind = match purpose {
        Purpose::Register => "webauthn.create",
        Purpose::Login => "webauthn.get",
    };
    let cd: ClientData = serde_json::from_slice(bytes)
        .context("malformed clientDataJSON")
        .context(Shown("浏览器返回的通行密钥数据格式无效".into()))?;
    if cd.kind != expected_kind {
        refuse!("通行密钥操作类型不匹配");
    }
    let ch_raw = decode_b64url(&cd.challenge).context(Shown("通行密钥挑战码格式无效".into()))?;
    let canon_ch = URL_SAFE_NO_PAD.encode(&ch_raw);
    let Some(expected) = challenges.consume(&canon_ch, purpose) else {
        refuse!("验证挑战已过期或已被使用，请重试");
    };
    if cd.cross_origin || cd.top_origin.is_some() || cd.origin != expected.origin {
        refuse!("通行密钥来源必须与当前站点的协议、主机及端口一致");
    }
    Ok((expected.rp_id, Sha256::digest(bytes).into()))
}

fn check_auth_data(auth_data: &[u8], rp_id: &str) -> Result<(u8, i64)> {
    if auth_data.len() < 37 {
        refuse!("通行密钥认证器数据长度不足");
    }
    let rp_hash = Sha256::digest(rp_id.as_bytes());
    if !constant_eq(&auth_data[..32], rp_hash.as_slice()) {
        refuse!("通行密钥 RP ID 与当前站点域名不匹配");
    }
    let flags = auth_data[32];
    if (flags & 0x01) == 0 {
        refuse!("认证器未确认用户在场（UP 标志缺失）");
    }
    if (flags & 0x04) == 0 {
        refuse!("认证器未完成用户验证（UV 标志缺失）。请使用 PIN、指纹或其他支持验证的设备。");
    }
    let sign_count = i64::from(u32::from_be_bytes([
        auth_data[33],
        auth_data[34],
        auth_data[35],
        auth_data[36],
    ]));
    Ok((flags, sign_count))
}

// ---- Minimal CBOR decoder for AttestationObject & COSE_Key ----

enum CborItem<'a> {
    Int(i128),
    Bytes(&'a [u8]),
    Text(&'a str),
    Map(Vec<(CborItem<'a>, CborItem<'a>)>),
    Skip,
}

struct CborCursor<'a>(&'a [u8]);

impl<'a> CborCursor<'a> {
    fn pull(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(len)?;
        self.0 = tail;
        Some(head)
    }

    fn header(&mut self) -> Option<(u8, u64)> {
        let b = *self.pull(1)?.first()?;
        let major = b >> 5;
        let low = b & 0x1f;
        let arg = match low {
            0..=23 => u64::from(low),
            24 => u64::from(*self.pull(1)?.first()?),
            25 => {
                let s = self.pull(2)?;
                u64::from(u16::from_be_bytes([s[0], s[1]]))
            }
            26 => {
                let s = self.pull(4)?;
                u64::from(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
            }
            27 => {
                let s = self.pull(8)?;
                u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
            }
            _ => return None,
        };
        Some((major, arg))
    }

    fn next_item(&mut self, depth: u8) -> Option<CborItem<'a>> {
        if depth > 8 {
            return None;
        }
        let (major, arg) = self.header()?;
        match major {
            0 => Some(CborItem::Int(i128::from(arg))),
            1 => Some(CborItem::Int(-1i128 - i128::from(arg))),
            2 => Some(CborItem::Bytes(self.pull(usize::try_from(arg).ok()?)?)),
            3 => {
                let raw = self.pull(usize::try_from(arg).ok()?)?;
                Some(CborItem::Text(std::str::from_utf8(raw).ok()?))
            }
            4 => {
                let n = usize::try_from(arg).ok().filter(|&n| n <= 256)?;
                for _ in 0..n {
                    self.next_item(depth + 1)?;
                }
                Some(CborItem::Skip)
            }
            5 => {
                let n = usize::try_from(arg).ok().filter(|&n| n <= 256)?;
                let mut pairs = Vec::with_capacity(n);
                for _ in 0..n {
                    let k = self.next_item(depth + 1)?;
                    let v = self.next_item(depth + 1)?;
                    pairs.push((k, v));
                }
                Some(CborItem::Map(pairs))
            }
            6 => self.next_item(depth + 1),
            7 => Some(CborItem::Skip),
            _ => None,
        }
    }
}

fn map_int<'a>(pairs: &'a [(CborItem<'a>, CborItem<'a>)], key: i128) -> Option<&'a CborItem<'a>> {
    pairs.iter().find_map(|(k, v)| match k {
        CborItem::Int(i) if *i == key => Some(v),
        _ => None,
    })
}

fn decode_cose_key(bytes: &[u8]) -> Result<(i64, Vec<u8>)> {
    let mut cur = CborCursor(bytes);
    let Some(CborItem::Map(pairs)) = cur.next_item(0) else {
        refuse!("无法解析认证器 COSE 公钥结构");
    };
    let Some(CborItem::Int(alg)) = map_int(&pairs, 3) else {
        refuse!("COSE 公钥缺少算法标识");
    };
    match alg {
        -7 => {
            if !matches!((map_int(&pairs, 1), map_int(&pairs, -1)), (Some(CborItem::Int(2)), Some(CborItem::Int(1)))) {
                refuse!("ES256 通行密钥曲线参数不匹配");
            }
            let (Some(CborItem::Bytes(x)), Some(CborItem::Bytes(y))) =
                (map_int(&pairs, -2), map_int(&pairs, -3))
            else {
                refuse!("ES256 通行密钥缺少坐标点");
            };
            if x.len() != 32 || y.len() != 32 {
                refuse!("ES256 公钥坐标长度无效");
            }
            let mut key = Vec::with_capacity(65);
            key.push(0x04);
            key.extend_from_slice(x);
            key.extend_from_slice(y);
            Ok((-7, key))
        }
        -8 => {
            if !matches!((map_int(&pairs, 1), map_int(&pairs, -1)), (Some(CborItem::Int(1)), Some(CborItem::Int(6)))) {
                refuse!("Ed25519 通行密钥曲线参数不匹配");
            }
            let Some(CborItem::Bytes(x)) = map_int(&pairs, -2) else {
                refuse!("Ed25519 通行密钥缺少公钥字节");
            };
            if x.len() != 32 {
                refuse!("Ed25519 公钥长度无效");
            }
            Ok((-8, x.to_vec()))
        }
        other => refuse!("暂不支持该通行密钥算法（COSE alg {other}），请使用 ES256 或 Ed25519"),
    }
}

fn decode_spki_key(alg: i64, spki: &[u8]) -> Result<(i64, Vec<u8>)> {
    match alg {
        -7 => {
            if spki.len() == 65 && spki[0] == 0x04 {
                return Ok((-7, spki.to_vec()));
            }
            let p256_oid = spki
                .windows(8)
                .any(|w| w == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]);
            if spki.len() >= 68
                && p256_oid
                && spki[spki.len() - 66] == 0x00
                && spki[spki.len() - 65] == 0x04
            {
                return Ok((-7, spki[spki.len() - 65..].to_vec()));
            }
            refuse!("无法解析 ES256 SPKI 公钥");
        }
        -8 => {
            if spki.len() == 32 {
                return Ok((-8, spki.to_vec()));
            }
            let ed_oid = spki.windows(3).any(|w| w == [0x2b, 0x65, 0x70]);
            if spki.len() >= 35 && ed_oid && spki[spki.len() - 33] == 0x00 {
                return Ok((-8, spki[spki.len() - 32..].to_vec()));
            }
            refuse!("无法解析 Ed25519 SPKI 公钥");
        }
        other => refuse!("暂不支持该通行密钥算法（alg {other}）"),
    }
}

fn extract_attestation_auth_data(cbor: &[u8]) -> Result<Vec<u8>> {
    let mut cur = CborCursor(cbor);
    let Some(CborItem::Map(pairs)) = cur.next_item(0) else {
        refuse!("无法解析 attestationObject CBOR 数据");
    };
    let found = pairs.iter().find_map(|(k, v)| match (k, v) {
        (CborItem::Text("authData"), CborItem::Bytes(b)) => Some(*b),
        _ => None,
    });
    match found {
        Some(b) => Ok(b.to_vec()),
        None => refuse!("attestationObject 缺少 authData"),
    }
}

fn verify_sig(alg: i64, pubkey: &[u8], payload: &[u8], sig: &[u8]) -> bool {
    match alg {
        -7 => ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            pubkey,
        )
        .verify(payload, sig)
        .is_ok(),
        -8 => ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, pubkey)
            .verify(payload, sig)
            .is_ok(),
        _ => false,
    }
}

// ---- HTTP Handlers ----

pub async fn passkey_register_start(
    Admin(app): Admin,
    headers: HeaderMap,
) -> Response {
    let origin = match resolve_origin(&app, &headers) {
        Ok(o) => o,
        Err(err) => return fail(err),
    };
    let rp_name = app
        .db
        .get("site_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "RustProbe".to_owned());
    let exclude = match app.db.passkey_cred_ids() {
        Ok(v) => v,
        Err(err) => return fail(err),
    };
    let rp_id = origin.rp_id.clone();
    let challenge = app.challenges.issue(Purpose::Register, origin);
    Json(serde_json::json!({
        "challenge": challenge,
        "rp_id": rp_id,
        "rp_name": rp_name,
        "user_id": URL_SAFE_NO_PAD.encode(USER_HANDLE),
        "user_name": "admin",
        "exclude_credentials": exclude,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct PasskeyRegisterFinishBody {
    #[serde(default)]
    pub name: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub attestation_object: Option<String>,
    #[serde(default, alias = "public_key_spki")]
    pub public_key: Option<String>,
    #[serde(default, alias = "alg")]
    pub public_key_alg: Option<i64>,
    pub authenticator_data: Option<String>,
}

fn complete_registration(app: &App, body: PasskeyRegisterFinishBody) -> Result<i64> {
    let clean_name = crate::db::reported_text(body.name.trim(), 64);
    let label = if clean_name.is_empty() { "Passkey".to_owned() } else { clean_name };

    let cred_raw = decode_b64url(&body.credential_id).context(Shown("凭据 ID 格式无效".into()))?;
    if cred_raw.is_empty() || cred_raw.len() > 1024 {
        refuse!("凭据 ID 长度无效");
    }
    let cred_b64 = URL_SAFE_NO_PAD.encode(&cred_raw);

    let cd_raw = decode_b64url(&body.client_data_json).context(Shown("clientDataJSON 编码无效".into()))?;
    let (rp_id, _) = check_client_data(&cd_raw, &app.challenges, Purpose::Register)?;

    let auth_data = if let Some(att) = body.attestation_object.as_deref().filter(|s| !s.is_empty()) {
        let bytes = decode_b64url(att).context(Shown("attestationObject 编码无效".into()))?;
        extract_attestation_auth_data(&bytes)?
    } else if let Some(ad) = body.authenticator_data.as_deref().filter(|s| !s.is_empty()) {
        decode_b64url(ad).context(Shown("authenticatorData 编码无效".into()))?
    } else {
        refuse!("缺少 attestationObject 或 authenticatorData");
    };

    let (flags, sign_count) = check_auth_data(&auth_data, &rp_id)?;

    let spki_fallback = |pk_opt: Option<&str>, alg_opt: Option<i64>| -> Option<Result<(i64, Vec<u8>)>> {
        let (pk_b64, alg) = (pk_opt?, alg_opt?);
        Some(
            decode_b64url(pk_b64)
                .context(Shown("SPKI 公钥编码无效".into()))
                .and_then(|spki| decode_spki_key(alg, &spki)),
        )
    };

    let (alg, pubkey) = if (flags & 0x40) != 0 && auth_data.len() >= 55 {
        let cred_len = usize::from(u16::from_be_bytes([auth_data[53], auth_data[54]]));
        let cose_at = 55usize.saturating_add(cred_len);
        if auth_data.len() <= cose_at {
            refuse!("认证器凭据数据截断");
        }
        if &auth_data[55..cose_at] != cred_raw.as_slice() {
            refuse!("凭据 ID 与认证器签名数据不一致");
        }
        match decode_cose_key(&auth_data[cose_at..]) {
            Ok(pair) => pair,
            Err(cose_err) => match spki_fallback(body.public_key.as_deref(), body.public_key_alg) {
                Some(res) => res?,
                None => return Err(cose_err),
            },
        }
    } else if let Some(res) = spki_fallback(body.public_key.as_deref(), body.public_key_alg) {
        res?
    } else {
        refuse!("认证器未返回凭据公钥数据");
    };

    app.db.insert_passkey(&label, &cred_b64, alg, &pubkey, sign_count)
}

pub async fn passkey_register_finish(
    Admin(app): Admin,
    Json(body): Json<PasskeyRegisterFinishBody>,
) -> Response {
    match complete_registration(&app, body) {
        Ok(id) => Json(serde_json::json!({ "ok": true, "id": id })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn list_passkeys(Admin(app): Admin) -> Response {
    match app.db.passkeys() {
        Ok(list) => Json(serde_json::json!({ "passkeys": list })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn delete_passkey(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    crate::api::changed(app.db.delete_passkey(id), Some("Passkey 不存在"))
}

pub async fn passkey_login_start(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Response {
    static START_LIMIT: OnceLock<Throttle> = OnceLock::new();
    let ip = client_ip(&app, &headers, peer.ip());
    if !START_LIMIT.get_or_init(Default::default).allow_burst(ip, 20, Duration::from_secs(60)) {
        return answer(StatusCode::TOO_MANY_REQUESTS, "请求通行密钥登录过于频繁，请稍后再试");
    }
    if !app.db.has_passkeys() {
        return answer(StatusCode::PRECONDITION_FAILED, "没有注册通行密钥");
    }
    let origin = match resolve_origin(&app, &headers) {
        Ok(o) => o,
        Err(err) => return fail(err),
    };
    let allow = match app.db.passkey_cred_ids() {
        Ok(v) => v,
        Err(err) => return fail(err),
    };
    let rp_id = origin.rp_id.clone();
    let challenge = app.challenges.issue(Purpose::Login, origin);
    Json(serde_json::json!({
        "challenge": challenge,
        "rp_id": rp_id,
        "allow_credentials": allow,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct PasskeyLoginFinishBody {
    pub credential_id: String,
    pub authenticator_data: String,
    pub client_data_json: String,
    pub signature: String,
}

fn verify_assertion(app: &App, body: &PasskeyLoginFinishBody) -> Result<(PasskeyRecord, i64)> {
    let cred_raw = decode_b64url(&body.credential_id).context(Shown("凭据 ID 格式无效".into()))?;
    let cred_b64 = URL_SAFE_NO_PAD.encode(&cred_raw);
    let cd_raw = decode_b64url(&body.client_data_json).context(Shown("clientDataJSON 编码无效".into()))?;
    let auth_data = decode_b64url(&body.authenticator_data).context(Shown("authenticatorData 编码无效".into()))?;
    let sig = decode_b64url(&body.signature).context(Shown("签名编码无效".into()))?;

    let (rp_id, cd_hash) = check_client_data(&cd_raw, &app.challenges, Purpose::Login)?;
    let (_, next_count) = check_auth_data(&auth_data, &rp_id)?;

    let Some(rec) = app.db.passkey_by_cred_id(&cred_b64)? else {
        refuse!("未找到匹配的 Passkey 凭据");
    };
    let mut signed = Vec::with_capacity(auth_data.len() + cd_hash.len());
    signed.extend_from_slice(&auth_data);
    signed.extend_from_slice(&cd_hash);

    if !verify_sig(rec.alg, &rec.public_key, &signed, &sig) {
        refuse!("Passkey 签名校验失败");
    }
    if (rec.sign_count > 0 || next_count > 0) && next_count <= rec.sign_count {
        warn!(
            "passkey {} ({}) sign_count did not advance ({} -> {}), rejecting possible cloned authenticator",
            rec.id, rec.name, rec.sign_count, next_count
        );
        refuse!("安全密钥签名计数器异常，疑似克隆凭据，已拒绝登录");
    }
    Ok((rec, next_count))
}

pub async fn passkey_login_finish(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PasskeyLoginFinishBody>,
) -> Response {
    let ip = client_ip(&app, &headers, peer.ip());
    if app.throttle.locked(ip) {
        return answer(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，稍后再试");
    }
    let (rec, next_count) = match verify_assertion(&app, &body) {
        Ok(v) => v,
        Err(err) => {
            app.throttle.record_failure(ip);
            let msg = err.downcast_ref::<Shown>().map_or("Passkey 验证失败", |s| s.0.as_str());
            return answer(StatusCode::UNAUTHORIZED, msg);
        }
    };
    let (tok, exp) = fresh_session_pair();
    match app
        .db
        .create_passkey_session(&sha256(&tok), exp, rec.id, &rec.public_key, next_count)
    {
        Ok(true) => {
            app.throttle.clear(ip);
            crate::notify::signed_in(&app, &format!("Passkey ({})", rec.name), ip);
            with_cookies(
                Json(serde_json::json!({ "ok": true })),
                [make_session_cookie(&app, &headers, &tok)],
            )
        }
        Ok(false) => answer(StatusCode::UNAUTHORIZED, "Passkey 已变化，请重新登录"),
        Err(err) => fail(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn es256_cbor_registration_login_clone_check_and_pool_isolation() {
        use ring::rand::SystemRandom;
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

        let app = std::sync::Arc::new(App::for_test(crate::db::Db::open(":memory:").unwrap()));
        let peer = ConnectInfo("198.51.100.7:40000".parse().unwrap());
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let pub_raw = kp.public_key().as_ref();
        let (x, y) = (&pub_raw[1..33], &pub_raw[33..65]);

        let mut hdrs = HeaderMap::new();
        hdrs.insert(header::HOST, "probe.example.com".parse().unwrap());
        assert_eq!(
            passkey_register_start(Admin(app.clone()), hdrs.clone()).await.status(),
            StatusCode::BAD_REQUEST
        );
        app.db.set("site_url", "https://probe.example.com").unwrap();

        let start = passkey_register_start(Admin(app.clone()), hdrs.clone()).await;
        assert_eq!(start.status(), StatusCode::OK);
        let start_val: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(start.into_body(), 4096).await.unwrap()).unwrap();
        let reg_ch = start_val["challenge"].as_str().unwrap();

        let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        cose.extend_from_slice(x);
        cose.extend_from_slice(&[0x22, 0x58, 0x20]);
        cose.extend_from_slice(y);

        let cred_raw = b"cred-es256-01";
        let cred_b64 = URL_SAFE_NO_PAD.encode(cred_raw);
        let rp_hash = Sha256::digest(b"probe.example.com");
        let mut ad = Vec::new();
        ad.extend_from_slice(&rp_hash);
        ad.push(0x45);
        ad.extend_from_slice(&1u32.to_be_bytes());
        ad.extend_from_slice(&[0u8; 16]);
        ad.extend_from_slice(&(cred_raw.len() as u16).to_be_bytes());
        ad.extend_from_slice(cred_raw);
        ad.extend_from_slice(&cose);

        let mut att = vec![0xa1, 0x68];
        att.extend_from_slice(b"authData");
        att.extend_from_slice(&[0x58, ad.len() as u8]);
        att.extend_from_slice(&ad);

        let cd = serde_json::json!({
            "type": "webauthn.create",
            "challenge": reg_ch,
            "origin": "https://probe.example.com",
        })
        .to_string();
        let fin = passkey_register_finish(
            Admin(app.clone()),
            Json(PasskeyRegisterFinishBody {
                name: "Key".into(),
                credential_id: cred_b64.clone(),
                client_data_json: URL_SAFE_NO_PAD.encode(cd.as_bytes()),
                attestation_object: Some(URL_SAFE_NO_PAD.encode(&att)),
                public_key: None,
                public_key_alg: None,
                authenticator_data: None,
            }),
        )
        .await;
        assert_eq!(fin.status(), StatusCode::OK);

        // Login with incremented signCount
        let ls = passkey_login_start(State(app.clone()), peer, hdrs.clone()).await;
        let lch = serde_json::from_slice::<serde_json::Value>(
            &axum::body::to_bytes(ls.into_body(), 4096).await.unwrap(),
        )
        .unwrap()["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
        let lcd = serde_json::json!({"type": "webauthn.get", "challenge": lch, "origin": "https://probe.example.com"}).to_string();
        let mut assert_ad = Vec::new();
        assert_ad.extend_from_slice(&rp_hash);
        assert_ad.push(0x05);
        assert_ad.extend_from_slice(&2u32.to_be_bytes());
        let mut msg = assert_ad.clone();
        msg.extend_from_slice(&Sha256::digest(lcd.as_bytes()));
        let sig = kp.sign(&rng, &msg).unwrap();

        let lf = passkey_login_finish(
            State(app.clone()),
            peer,
            hdrs.clone(),
            Json(PasskeyLoginFinishBody {
                credential_id: cred_b64.clone(),
                authenticator_data: URL_SAFE_NO_PAD.encode(&assert_ad),
                client_data_json: URL_SAFE_NO_PAD.encode(lcd.as_bytes()),
                signature: URL_SAFE_NO_PAD.encode(sig.as_ref()),
            }),
        )
        .await;
        assert_eq!(lf.status(), StatusCode::OK);

        // Cloned / rolled-back signCount rejected
        let ls2 = passkey_login_start(State(app.clone()), peer, hdrs.clone()).await;
        let lch2 = serde_json::from_slice::<serde_json::Value>(
            &axum::body::to_bytes(ls2.into_body(), 4096).await.unwrap(),
        )
        .unwrap()["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
        let lcd2 = serde_json::json!({"type": "webauthn.get", "challenge": lch2, "origin": "https://probe.example.com"}).to_string();
        let mut msg2 = assert_ad.clone();
        msg2.extend_from_slice(&Sha256::digest(lcd2.as_bytes()));
        let sig2 = kp.sign(&rng, &msg2).unwrap();
        let clone_res = passkey_login_finish(
            State(app),
            peer,
            hdrs,
            Json(PasskeyLoginFinishBody {
                credential_id: cred_b64,
                authenticator_data: URL_SAFE_NO_PAD.encode(&assert_ad),
                client_data_json: URL_SAFE_NO_PAD.encode(lcd2.as_bytes()),
                signature: URL_SAFE_NO_PAD.encode(sig2.as_ref()),
            }),
        )
        .await;
        assert_eq!(clone_res.status(), StatusCode::UNAUTHORIZED);

        // Register challenge pool is isolated from login challenge floods
        let ch = Challenges::default();
        let mk_orig = || ExpectedOrigin { rp_id: "localhost".into(), origin: "http://localhost".into() };
        let reg = ch.issue(Purpose::Register, mk_orig());
        for _ in 0..=LOGIN_CAP {
            ch.issue(Purpose::Login, mk_orig());
        }
        assert!(ch.consume(&reg, Purpose::Register).is_some());
        assert!(ch.consume(&reg, Purpose::Register).is_none());
    }
}
