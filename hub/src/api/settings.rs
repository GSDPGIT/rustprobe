//! Panel sessions and hub-wide settings read/write endpoints.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};

use super::guard::{bad, decode_ed25519_pubkey, fail, Admin};
use super::nodes::{register_left, unresolved_zones, zone_missing_or};
use crate::auth::{
    client_ip, current_session, hash_password, save_panel_settings, issued_at, with_cookies,
};
use crate::db;
use crate::zone::Zone;
use crate::{App, Shared};

const PUBLIC_SETTING_KEYS: &[&str] = &[
    "site_name",
    "site_url",
    "ops_pubkey",
    "public_page",
    "github_client_id",
    "github_allowed_users",
    "oidc_name",
    "oidc_issuer",
    "oidc_auth_url",
    "oidc_token_url",
    "oidc_userinfo_url",
    "oidc_client_id",
    "oidc_admin_subjects",
    "retention_days",
    "theme",
    "github_proxy",
    "update_notice",
    "favicon",
    "touch_icon",
    "origin_cdn_only",
    "timezone",
    "tsdb_compact",
    "rbl_enable",
    "backup_schedule",
    "backup_hour",
    "backup_target",
    "backup_s3_endpoint",
    "backup_s3_region",
    "backup_s3_bucket",
    "backup_s3_access_key",
    "backup_s3_prefix",
    "backup_webdav_url",
    "backup_webdav_user",
    "backup_telegram_chat_id",
];

const WRITE_ONLY_SECRETS: &[&str] = &[
    "github_client_secret",
    "oidc_client_secret",
    "backup_s3_secret_key",
    "backup_webdav_password",
    "backup_telegram_token",
    "backup_passphrase",
];

pub async fn sessions(_: Admin, State(app): State<Shared>, headers: HeaderMap) -> Response {
    let active_hash = current_session(&headers);
    match app.db.sessions() {
        Ok(rows) => {
            let list: Vec<Value> = rows
                .into_iter()
                .map(|(hash, expires_at)| {
                    json!({
                        "current": active_hash.as_deref() == Some(hash.as_str()),
                        "created_at": issued_at(expires_at),
                        "id": hash,
                    })
                })
                .collect();
            Json(list).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn delete_session(_: Admin, State(app): State<Shared>, Path(id): Path<String>) -> Response {
    match app.db.drop_session(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => fail(err),
    }
}

pub async fn settings(
    _: Admin,
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<Value> {
    let mut map = serde_json::Map::new();
    map.insert("your_address".to_owned(), json!(client_ip(&app, &headers, peer.ip()).to_string()));
    map.insert("proxy_ip_secret_configured".to_owned(), json!(app.proxy_ip_secret.is_some()));

    for &key in PUBLIC_SETTING_KEYS {
        map.insert(key.to_owned(), json!(app.db.get(key).unwrap_or_default()));
    }
    map.insert("retention_days".to_owned(), json!(app.db.retention_days().to_string()));

    for (key, default_val) in [
        ("tsdb_compact", "on"),
        ("rbl_enable", "off"),
        ("backup_schedule", "off"),
        ("backup_hour", "3"),
        ("backup_target", "s3"),
    ] {
        if map.get(key).and_then(Value::as_str).is_none_or(str::is_empty) {
            map.insert(key.to_owned(), json!(default_val));
        }
    }

    map.insert(
        "backup_last_at".to_owned(),
        json!(app.db.get("backup_last_at").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0)),
    );
    let receipt = app
        .db
        .get("backup_last_receipt")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let last_ok_ts = receipt
        .as_ref()
        .and_then(|v| v["uploaded_at"].as_i64())
        .or_else(|| app.db.get("backup_last_success_at").and_then(|v| v.parse::<i64>().ok()))
        .unwrap_or(0);
    map.insert("backup_last_success_at".to_owned(), json!(last_ok_ts));
    map.insert("backup_last_status".to_owned(), json!(app.db.get("backup_last_status").unwrap_or_default()));
    if let Some(rec) = receipt {
        for (out_key, field) in [
            ("backup_last_filename", "filename"),
            ("backup_last_sha256", "sha256"),
            ("backup_last_target", "target"),
        ] {
            map.insert(out_key.to_owned(), json!(rec[field].as_str().unwrap_or_default()));
        }
    }

    for secret in [
        "backup_s3_secret_key",
        "backup_webdav_password",
        "backup_telegram_token",
        "backup_passphrase",
    ] {
        map.insert(
            format!("{secret}_set"),
            json!(app.db.get(secret).is_some_and(|v| !v.is_empty())),
        );
    }
    map.insert(
        "github_secret_set".to_owned(),
        json!(app.db.get("github_client_secret").is_some_and(|v| !v.is_empty())),
    );
    map.insert(
        "oidc_client_secret_set".to_owned(),
        json!(app.db.get("oidc_client_secret").is_some_and(|v| !v.is_empty())),
    );
    map.insert("register_key".to_owned(), json!(app.db.get("register_key").unwrap_or_default()));
    map.insert("register_left".to_owned(), json!(register_left(&app)));
    map.insert("timezone_system".to_owned(), json!(Zone::system_name()));
    map.insert(
        "timezone_offset".to_owned(),
        json!(app.db.hub_zone().offset(Utc::now()).local_minus_utc()),
    );
    map.insert("timezones".to_owned(), json!(Zone::names()));
    let missing_zones: Vec<String> = unresolved_zones(&app).into_iter().map(|(z, _)| z).collect();
    map.insert("timezones_unresolved".to_owned(), json!(missing_zones));

    crate::notify::settings(&app, &mut map);
    Json(Value::Object(map))
}

fn is_valid_site_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|h| !h.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && (url.path().is_empty() || url.path() == "/")
        && url.query().is_none()
        && url.fragment().is_none()
}

fn validate_setting(app: &App, key: &str, raw: &Value) -> Option<String> {
    let Some(val) = raw.as_str() else {
        return Some(format!("设置 {key} 的值格式不对"));
    };
    match key {
        "theme" if !crate::frontend::selectable(app, val) => Some("主题没有安装".to_owned()),
        "retention_days"
            if !val.parse::<i64>().is_ok_and(|d| (1..=db::MAX_RETENTION_DAYS).contains(&d)) =>
        {
            Some(format!("历史保留天数要在 1 到 {} 之间", db::MAX_RETENTION_DAYS))
        }
        "github_proxy"
            if !(val.trim().is_empty() || crate::egress::public_https_url(val.trim()).is_some()) =>
        {
            Some("GitHub 代理必须是合法的公网 https:// 地址：agent 程序经它下载，再安装到每个节点".to_owned())
        }
        "site_url" if !is_valid_site_url(val) => {
            Some("站点公网地址要填 http:// 或 https:// 加域名/端口，不能带路径或参数".to_owned())
        }
        "ops_pubkey" if !(val.trim().is_empty() || decode_ed25519_pubkey(val).is_some()) => {
            Some("运维签名公钥必须是 32 字节 Ed25519 公钥（64 位十六进制或 Base64）".to_owned())
        }
        "oidc_issuer" if !(val.trim().is_empty() || crate::auth::oidc_issuer_url(val.trim()).is_some()) => {
            Some("OIDC 发行者必须是无参数的公网 HTTPS URL".to_owned())
        }
        "oidc_admin_subjects" if val.len() > 8192 || val.chars().any(char::is_control) => {
            Some("OIDC 管理员 sub 名单无效".to_owned())
        }
        "oidc_auth_url" | "oidc_token_url" | "oidc_userinfo_url"
            if !(val.trim().is_empty() || crate::egress::public_https_url(val.trim()).is_some()) =>
        {
            Some("OIDC 端点地址必须是合法的公网 https:// URL".to_owned())
        }
        "oidc_name" if val.chars().count() > 32 || val.chars().any(char::is_control) => {
            Some("OIDC 登录按钮名称最多 32 个字，不能含控制字符".to_owned())
        }
        "favicon" | "touch_icon" if !val.is_empty() => {
            crate::frontend::site_icon(val).err().map(Into::into)
        }
        "admin_password" if val.len() < 12 => Some("密码至少 12 位".to_owned()),
        "admin_password" => None,
        "origin_cdn_only" if !matches!(val, "" | "on" | "off") => {
            Some("代理客户端地址信任开关取值只能是 on 或 off".to_owned())
        }
        "tsdb_compact" if !matches!(val, "" | "on" | "off") => {
            Some("Gorilla 时序压缩开关取值只能是 on 或 off".to_owned())
        }
        "rbl_enable" if !matches!(val, "" | "on" | "off") => {
            Some("全局 RBL 巡检开关取值只能是 on 或 off".to_owned())
        }
        "backup_passphrase" if !val.trim().is_empty() => {
            crate::backup_remote::validate_passphrase(val).err().map(|e| e.to_string())
        }
        "backup_schedule" if !matches!(val, "" | "off" | "daily" | "weekly") => {
            Some("自动备份计划只能是 off、daily 或 weekly".to_owned())
        }
        "backup_hour" if !(val.is_empty() || val.parse::<u32>().is_ok_and(|h| h <= 23)) => {
            Some("自动备份执行整点要在 0 到 23 之间".to_owned())
        }
        "backup_target" if !matches!(val, "" | "s3" | "webdav" | "telegram") => {
            Some("异地备份目标只能是 s3、webdav 或 telegram".to_owned())
        }
        "backup_s3_endpoint" | "backup_webdav_url"
            if !(val.trim().is_empty() || crate::egress::public_https_url(val.trim()).is_some()) =>
        {
            Some("远端存储端点地址必须是合法的公网 https:// URL".to_owned())
        }
        "timezone" if Zone::parse(val).is_none() && app.db.get("timezone").as_deref() != Some(val) => {
            Some(zone_missing_or("时区要填 IANA 时区名，如 Asia/Shanghai；留空跟随系统").to_owned())
        }
        k if k.starts_with("notify_") || matches!(k, "digest_schedule" | "digest_hour") => {
            crate::notify::setting_error(k, val)
        }
        k if PUBLIC_SETTING_KEYS.contains(&k) || WRITE_ONLY_SECRETS.contains(&k) => None,
        _ => Some(format!("没有这个设置项：{key}")),
    }
}

pub async fn save_settings(
    _: Admin,
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(entries) = payload.as_object() else {
        return bad("设置格式不对");
    };
    for (key, value) in entries {
        if let Some(err_msg) = validate_setting(&app, key, value) {
            return bad(&err_msg);
        }
    }

    let mut edits = Vec::with_capacity(entries.len());
    let mut digest = None;
    for (key, value) in entries {
        let text = value.as_str().unwrap_or_default();
        let normalized = match key.as_str() {
            "admin_password" => {
                let password = text.to_owned();
                match tokio::task::spawn_blocking(move || hash_password(&password)).await {
                    Ok(Ok(hash)) => digest = Some(hash),
                    Ok(Err(err)) => return fail(err),
                    Err(err) => return fail(err),
                }
                continue;
            }
            "site_url" => text.trim().trim_end_matches('/'),
            "ops_pubkey" => text.trim(),
            _ => crate::notify::stored(key, text),
        };
        edits.push((key.as_str(), normalized));
    }
    let replacement_cookie = match save_panel_settings(&app, &headers, &edits, digest.as_deref()) {
        Ok(cookie) => cookie,
        Err(err) => return fail(err),
    };
    with_cookies(Json(json!({ "ok": true })), [replacement_cookie])
}
