//! RFC 6238 TOTP two-factor authentication (HMAC-SHA1, 6 digits, 30s period)
//! with single-use recovery codes and replay prevention.

use anyhow::Result;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;

use super::session::{constant_eq, percent_encode, sha256};
use crate::api::{answer, fail, Admin};
use crate::App;

pub const TOTP_SECRET: &str = "totp_secret";
pub const TOTP_RECOVERY: &str = "totp_recovery_hashes";
pub const TOTP_LAST_STEP: &str = "totp_last_step";

const B32_CHARS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const RECOVERY_CHARS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub fn totp_enabled(app: &App) -> bool {
    app.db.get(TOTP_SECRET).is_some_and(|s| !s.is_empty())
}

pub(super) fn encode_base32(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 8).div_ceil(5));
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &byte in input {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32_CHARS[((acc >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32_CHARS[((acc << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub(super) fn decode_base32(raw: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 5 / 8);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in raw.bytes() {
        if matches!(b, b' ' | b'-' | b'=' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        let val = match b.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => u32::from(c - b'A'),
            c @ b'2'..=b'7' => u32::from(c - b'2' + 26),
            _ => return None,
        };
        acc = (acc << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn hotp_code(secret: &[u8], counter: u64) -> u32 {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let mac = ring::hmac::sign(&key, &counter.to_be_bytes());
    let digest = mac.as_ref();
    let off = (digest[19] & 0x0f) as usize;
    let num = u32::from_be_bytes([
        digest[off] & 0x7f,
        digest[off + 1],
        digest[off + 2],
        digest[off + 3],
    ]);
    num % 1_000_000
}

pub(super) fn verify_totp_step(
    secret: &[u8],
    raw_code: &str,
    now_secs: i64,
    last_step: Option<u64>,
) -> Option<u64> {
    let digits: String = raw_code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = digits.parse().ok()?;
    let cur = now_secs.max(0) as u64 / 30;
    let mut hit = None;
    for shift in [-1i64, 0, 1] {
        if let Some(step) = cur.checked_add_signed(shift) {
            if hotp_code(secret, step) == want && last_step.is_none_or(|prev| step > prev) {
                hit = Some(step);
            }
        }
    }
    hit
}

fn mint_recovery_codes() -> (Vec<String>, String) {
    let mut display = Vec::with_capacity(8);
    let mut digests = Vec::with_capacity(8);
    for _ in 0..8 {
        let bytes = rand::random::<[u8; 16]>();
        let mut pretty = String::with_capacity(19);
        let mut flat = String::with_capacity(16);
        for (i, &b) in bytes.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                pretty.push('-');
            }
            let c = RECOVERY_CHARS[(b & 0x1f) as usize] as char;
            pretty.push(c);
            flat.push(c);
        }
        digests.push(sha256(&flat));
        display.push(pretty);
    }
    (display, digests.join(","))
}

pub(super) fn consume_recovery_code(app: &App, raw: &str) -> Result<bool> {
    let norm: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if !matches!(norm.len(), 8 | 16) || !norm.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(false);
    }
    let _lock = crate::db::lock(&app.totp_step_lock);
    let Some(csv) = app.db.get(TOTP_RECOVERY).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let needle = sha256(&norm);
    let mut kept = Vec::new();
    let mut found = false;
    for entry in csv.split(',').filter(|s| !s.is_empty()) {
        if !found && constant_eq(entry.as_bytes(), needle.as_bytes()) {
            found = true;
        } else {
            kept.push(entry);
        }
    }
    if found {
        app.db.set(TOTP_RECOVERY, &kept.join(","))?;
    }
    Ok(found)
}

pub async fn totp_setup(Admin(app): Admin) -> Response {
    let secret = encode_base32(&rand::random::<[u8; 20]>());
    let issuer = app
        .db
        .get("site_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "RustProbe".to_owned());
    let enc_issuer = percent_encode(&issuer);
    let uri = format!(
        "otpauth://totp/{enc_issuer}:admin?secret={secret}&issuer={enc_issuer}&algorithm=SHA1&digits=6&period=30"
    );
    Json(serde_json::json!({ "secret": secret, "otpauth_url": uri })).into_response()
}

#[derive(Deserialize)]
pub struct TotpEnableBody {
    pub secret: String,
    pub code: String,
}

pub async fn totp_enable(
    Admin(app): Admin,
    Json(body): Json<TotpEnableBody>,
) -> Response {
    let Some(secret_bytes) = decode_base32(&body.secret).filter(|b| (10..=64).contains(&b.len())) else {
        return answer(StatusCode::BAD_REQUEST, "TOTP 密钥格式不正确");
    };
    if verify_totp_step(&secret_bytes, &body.code, Utc::now().timestamp(), None).is_none() {
        return answer(StatusCode::BAD_REQUEST, "动态口令校验未通过，请确认设备时间同步后重试");
    }
    let canon = encode_base32(&secret_bytes);
    let (codes, hashes) = mint_recovery_codes();
    let _lock = crate::db::lock(&app.totp_step_lock);
    let saved = app
        .db
        .set(TOTP_SECRET, &canon)
        .and_then(|()| app.db.set(TOTP_RECOVERY, &hashes))
        .and_then(|()| app.db.set(TOTP_LAST_STEP, ""));
    match saved {
        Ok(()) => Json(serde_json::json!({ "ok": true, "recovery_codes": codes })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn totp_disable(Admin(app): Admin) -> Response {
    let _lock = crate::db::lock(&app.totp_step_lock);
    let cleared = app
        .db
        .set(TOTP_SECRET, "")
        .and_then(|()| app.db.set(TOTP_RECOVERY, ""))
        .and_then(|()| app.db.set(TOTP_LAST_STEP, ""));
    match cleared {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => fail(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_vectors_base32_and_recovery_codes() {
        let seed = b"12345678901234567890";
        let b32 = encode_base32(seed);
        assert_eq!(b32, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(decode_base32(&b32).unwrap(), seed);

        for (ts, want) in [
            (59i64, 287_082u32),
            (1_111_111_109, 81_804),
            (1_234_567_890, 5_924),
            (2_000_000_000, 279_037),
        ] {
            assert_eq!(hotp_code(seed, ts as u64 / 30), want);
            let s = format!("{want:06}");
            let step = verify_totp_step(seed, &s, ts, None).unwrap();
            assert!(verify_totp_step(seed, &s, ts, Some(step)).is_none(), "replay blocked");
            assert!(verify_totp_step(seed, &s, ts + 29, None).is_some());
            assert!(verify_totp_step(seed, &s, ts + 90, None).is_none());
        }

        let app = App::for_test(crate::db::Db::open(":memory:").unwrap());
        app.db.set(TOTP_RECOVERY, &sha256("ABCD2345")).unwrap();
        assert!(consume_recovery_code(&app, "abcd-2345").unwrap());
        assert!(!consume_recovery_code(&app, "abcd-2345").unwrap());
    }
}
