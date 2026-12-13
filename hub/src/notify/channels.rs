//! Notification settings validation, channel definitions, HMAC signing,
//! template rendering, and `/api/notify-channels` CRUD handlers.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine as _;
use reqwest::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{json, Value};

use super::dispatch::{format_clock, Note};
use crate::api::{answer, fail, Admin};
use crate::db::{NotifyChannelInput, NotifyChannelRow};
use crate::zone::Zone;
use crate::App;

pub const DEFAULT_BODY: &str =
    r#"{"event":"{{event}}","node":"{{node}}","title":"{{title}}","message":"{{message}}"}"#;
pub const DEFAULT_TEXT: &str = "{{title}}\n{{message}}";

pub(super) const FLAP_GRACE_SECS: i64 = 1_800;

const NUMERIC_RULES: [(&str, i64, i64, i64, &str); 11] = [
    ("notify_grace", 1, FLAP_GRACE_SECS / 60, 3, "离线宽限期"),
    ("notify_traffic", 0, 100, 80, "流量提醒"),
    ("notify_expiry", 0, 365, 7, "到期提醒"),
    ("notify_cpu", 0, 100, 0, "CPU 告警阈值"),
    ("notify_mem", 0, 100, 0, "内存告警阈值"),
    ("notify_disk", 0, 100, 0, "磁盘告警阈值"),
    ("notify_loss", 0, 100, 0, "丢包告警阈值"),
    ("notify_loss_mins", 0, 30, 0, "丢包防抖时长"),
    ("notify_metric_mins", 0, 30, 0, "负载防抖时长"),
    ("notify_cert", 0, 365, 14, "证书到期提醒"),
    ("digest_hour", 0, 23, 9, "简报推送时间"),
];

const TOGGLE_RULES: [(&str, bool, &str); 10] = [
    ("notify_login", true, "登录提醒只能是 on 或 off"),
    ("notify_container", false, "容器异常提醒只能是 on 或 off"),
    ("notify_smart", true, "硬盘 S.M.A.R.T. 提醒只能是 on 或 off"),
    ("notify_service", true, "守护服务提醒只能是 on 或 off"),
    ("notify_oom", true, "OOM 击杀提醒只能是 on 或 off"),
    ("notify_ssh", true, "SSH 爆破提醒只能是 on 或 off"),
    ("notify_rbl", true, "RBL 黑名单提醒只能是 on 或 off"),
    ("notify_domain", true, "域名与证书提醒只能是 on 或 off"),
    ("notify_push", true, "心跳看门狗提醒只能是 on 或 off"),
    ("notify_homelab", true, "Homelab 硬件提醒只能是 on 或 off"),
];

const SECRET_KEYS: [&str; 3] = [
    "notify_telegram_token",
    "notify_webhook_url",
    "notify_webhook_headers",
];

const SUPPORTED_KINDS: [&str; 7] = [
    "telegram",
    "bark",
    "feishu",
    "dingtalk",
    "wecom",
    "discord",
    "webhook",
];

pub(super) fn read_int(app: &App, key: &str) -> i64 {
    let Some((_, lo, hi, fallback, _)) = NUMERIC_RULES.iter().copied().find(|(k, ..)| *k == key) else {
        return 0;
    };
    app.db
        .get(key)
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| (lo..=hi).contains(n))
        .unwrap_or(fallback)
}

pub(super) fn read_nonempty(app: &App, key: &str) -> Option<String> {
    app.db.get(key).filter(|s| !s.is_empty())
}

pub(super) fn read_toggle(app: &App, key: &str, default_on: bool) -> bool {
    match app.db.get(key).as_deref() {
        Some("on") => true,
        Some("off") => false,
        _ => default_on,
    }
}

pub(super) fn read_template(app: &App, key: &str, fallback: &str) -> String {
    read_nonempty(app, key).unwrap_or_else(|| fallback.to_owned())
}

pub fn settings(app: &App, out: &mut serde_json::Map<String, Value>) {
    for (key, ..) in NUMERIC_RULES {
        out.insert(key.to_owned(), json!(read_int(app, key).to_string()));
    }
    for (key, default_on, _) in TOGGLE_RULES {
        let state = if read_toggle(app, key, default_on) { "on" } else { "off" };
        out.insert(key.to_owned(), json!(state));
    }
    let sched = app
        .db
        .get("digest_schedule")
        .filter(|v| matches!(v.as_str(), "off" | "daily" | "weekly"))
        .unwrap_or_else(|| "off".to_owned());
    out.insert("digest_schedule".into(), json!(sched));
    out.insert("notify_groups".into(), json!(app.db.get("notify_groups").unwrap_or_default()));
    out.insert(
        "notify_telegram_chat".into(),
        json!(app.db.get("notify_telegram_chat").unwrap_or_default()),
    );
    out.insert(
        "notify_telegram_text".into(),
        json!(read_template(app, "notify_telegram_text", DEFAULT_TEXT)),
    );
    out.insert(
        "notify_webhook_body".into(),
        json!(read_template(app, "notify_webhook_body", DEFAULT_BODY)),
    );
    for key in SECRET_KEYS {
        out.insert(format!("{key}_set"), json!(read_nonempty(app, key).is_some()));
    }
}

pub fn stored<'a>(key: &str, val: &'a str) -> &'a str {
    if key == "notify_telegram_text" && val == DEFAULT_TEXT {
        ""
    } else {
        val
    }
}

pub fn unpin_default_text(app: &App) -> anyhow::Result<()> {
    if app.db.get("notify_telegram_text").as_deref() == Some(DEFAULT_TEXT) {
        app.db.set("notify_telegram_text", "")?;
    }
    Ok(())
}

pub fn setting_error(key: &str, value: &str) -> Option<String> {
    if let Some((_, lo, hi, _, label)) = NUMERIC_RULES.iter().find(|(k, ..)| *k == key) {
        let valid = value.parse::<i64>().is_ok_and(|n| (*lo..=*hi).contains(&n));
        return (!valid).then(|| format!("{label}要填 {lo} 到 {hi} 之间的整数"));
    }
    if let Some((_, _, err_msg)) = TOGGLE_RULES.iter().find(|(k, ..)| *k == key) {
        return (!matches!(value, "on" | "off")).then(|| (*err_msg).to_owned());
    }
    let is_alnum_ext = |s: &str, extra: &[u8]| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
    };
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());

    match key {
        "notify_groups" => (value.len() > 512 || value.chars().any(char::is_control))
            .then(|| "告警生效分组列表过长或包含非法控制字符".to_owned()),
        "digest_schedule" => (!matches!(value, "off" | "daily" | "weekly"))
            .then(|| "定期简报周期只能是 off、daily 或 weekly".to_owned()),
        "notify_webhook_headers" => parse_custom_headers(value).err(),
        "notify_telegram_token"
        | "notify_telegram_chat"
        | "notify_webhook_url"
        | "notify_telegram_text"
        | "notify_webhook_body"
            if value.is_empty() =>
        {
            None
        }
        "notify_telegram_text" => None,
        "notify_telegram_token" => (!value
            .split_once(':')
            .is_some_and(|(id, tok)| is_digits(id) && is_alnum_ext(tok, b"_-")))
        .then(|| "Telegram Bot Token 的格式应为 123456:ABC-DEF".to_owned()),
        "notify_telegram_chat" => {
            let ok = match value.strip_prefix('@') {
                Some(handle) => is_alnum_ext(handle, b"_"),
                None => is_digits(value.strip_prefix('-').unwrap_or(value)),
            };
            (!ok).then(|| "Telegram Chat ID 要填数字 ID 或 @用户名".to_owned())
        }
        "notify_webhook_url" => (!reqwest::Url::parse(value)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
        .then(|| "Webhook URL 必须以 http:// 或 https:// 开头".to_owned()),
        "notify_webhook_body" => {
            let probe = Note {
                event: "test",
                node: r#"a"b\c"#.into(),
                title: "{{message}}".into(),
                message: "line\nline".into(),
                ..Default::default()
            };
            let rendered = render_template(value, &probe, r#"s"i\te"#, Zone::System, true);
            serde_json::from_str::<Value>(&rendered)
                .is_err()
                .then(|| "Webhook 请求体填入内容后必须是合法的 JSON，占位符要放在引号里".to_owned())
        }
        _ => Some(format!("没有这个设置项：{key}")),
    }
}

pub(super) fn parse_custom_headers(raw: &str) -> Result<Vec<(HeaderName, HeaderValue)>, String> {
    let mut pairs = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((k, v)) = line.split_once(':') else {
            return Err("Webhook 请求头每行要写成「名称: 值」".into());
        };
        let name = HeaderName::try_from(k.trim())
            .map_err(|_| format!("Webhook 请求头名称 {:?} 不合法", k.trim()))?;
        let val = HeaderValue::try_from(v.trim())
            .map_err(|_| format!("Webhook 请求头 {name} 的值不合法"))?;
        pairs.push((name, val));
    }
    Ok(pairs)
}

pub(super) fn render_template(
    tpl: &str,
    note: &Note,
    site: &str,
    zone: Zone,
    escape_json: bool,
) -> String {
    let ts_text = format_clock(note.time, zone);
    let vars = [
        ("{{event}}", note.event),
        ("{{node}}", note.node.as_str()),
        ("{{title}}", note.title.as_str()),
        ("{{message}}", note.message.as_str()),
        ("{{site}}", site),
        ("{{time}}", ts_text.as_str()),
    ];
    let mut out = String::with_capacity(tpl.len());
    let mut cur = tpl;
    while let Some(pos) = cur.find("{{") {
        out.push_str(&cur[..pos]);
        cur = &cur[pos..];
        if let Some((token, replacement)) = vars.iter().find(|(k, _)| cur.starts_with(k)) {
            if escape_json {
                let encoded = Value::from(*replacement).to_string();
                out.push_str(&encoded[1..encoded.len() - 1]);
            } else {
                out.push_str(replacement);
            }
            cur = &cur[token.len()..];
        } else {
            out.push_str("{{");
            cur = &cur[2..];
        }
    }
    out.push_str(cur);
    out
}

pub(super) enum Target {
    Telegram {
        id: i64,
        label: String,
        token: String,
        chat: String,
        text: String,
    },
    Bark {
        id: i64,
        label: String,
        url: String,
        secret: String,
    },
    Feishu {
        id: i64,
        label: String,
        url: String,
        secret: String,
    },
    Dingtalk {
        id: i64,
        label: String,
        url: String,
        secret: String,
    },
    Wecom {
        id: i64,
        label: String,
        url: String,
    },
    Discord {
        id: i64,
        label: String,
        url: String,
    },
    Webhook {
        id: i64,
        label: String,
        url: String,
        headers: String,
        body: String,
    },
}

impl Target {
    pub(super) fn id(&self) -> i64 {
        match self {
            Self::Telegram { id, .. }
            | Self::Bark { id, .. }
            | Self::Feishu { id, .. }
            | Self::Dingtalk { id, .. }
            | Self::Wecom { id, .. }
            | Self::Discord { id, .. }
            | Self::Webhook { id, .. } => *id,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Telegram { .. } => "telegram",
            Self::Bark { .. } => "bark",
            Self::Feishu { .. } => "feishu",
            Self::Dingtalk { .. } => "dingtalk",
            Self::Wecom { .. } => "wecom",
            Self::Discord { .. } => "discord",
            Self::Webhook { .. } => "webhook",
        }
    }

    pub(super) fn name(&self) -> &str {
        match self {
            Self::Telegram { label, .. }
            | Self::Bark { label, .. }
            | Self::Feishu { label, .. }
            | Self::Dingtalk { label, .. }
            | Self::Wecom { label, .. }
            | Self::Discord { label, .. }
            | Self::Webhook { label, .. } => label.as_str(),
        }
    }

    pub(super) fn is_telegram(&self) -> bool {
        matches!(self, Self::Telegram { .. })
    }
}

fn event_bucket(ev: &str) -> &'static str {
    match ev {
        "offline" | "online" | "push" | "push_ok" => "offline",
        "traffic" => "traffic",
        "expiry" | "renew" => "expiry",
        "cpu" | "cpu_ok" | "mem" | "mem_ok" | "disk" | "disk_ok" | "loss" | "loss_ok" => "load",
        "cert" | "domain" | "domain_ok" => "cert",
        "container" | "smart" | "oom" | "homelab" | "homelab_ok" => "hardware",
        "service" | "service_ok" => "service",
        "ssh" | "rbl" => "security",
        "digest" => "digest",
        "login" => "login",
        _ => "other",
    }
}

pub(super) fn channel_matches(row: &NotifyChannelRow, note: &Note) -> bool {
    if !row.enabled {
        return false;
    }
    if note.event == "test" {
        return true;
    }
    if !row.events.trim().is_empty() {
        let bucket = event_bucket(note.event);
        let stem = note.event.strip_suffix("_ok");
        let matched_ev = row
            .events
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|want| {
                want.eq_ignore_ascii_case(note.event)
                    || want.eq_ignore_ascii_case(bucket)
                    || stem.is_some_and(|base| want.eq_ignore_ascii_case(base))
            });
        if !matched_ev {
            return false;
        }
    }
    let grp_filter: Vec<&str> = row
        .groups
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !grp_filter.is_empty() && !note.node.is_empty() {
        let hit = note.groups.iter().any(|g| {
            !g.is_empty() && grp_filter.iter().any(|allowed| allowed.eq_ignore_ascii_case(g))
        });
        if !hit {
            return false;
        }
    }
    true
}

pub(super) fn build_target(app: &App, row: &NotifyChannelRow) -> Option<Target> {
    let label = if row.name.trim().is_empty() {
        row.kind.clone()
    } else {
        row.name.clone()
    };
    let target = row.target.trim().to_owned();
    let secret = row.secret.trim().to_owned();
    match row.kind.as_str() {
        "telegram" => (!target.is_empty() && !secret.is_empty()).then(|| Target::Telegram {
            id: row.id,
            label,
            token: secret,
            chat: target,
            text: read_template(app, "notify_telegram_text", DEFAULT_TEXT),
        }),
        "bark" => Some(Target::Bark {
            id: row.id,
            label,
            url: target,
            secret,
        }),
        "feishu" => Some(Target::Feishu {
            id: row.id,
            label,
            url: target,
            secret,
        }),
        "dingtalk" => Some(Target::Dingtalk {
            id: row.id,
            label,
            url: target,
            secret,
        }),
        "wecom" => Some(Target::Wecom {
            id: row.id,
            label,
            url: target,
        }),
        "discord" => Some(Target::Discord {
            id: row.id,
            label,
            url: target,
        }),
        "webhook" => Some(Target::Webhook {
            id: row.id,
            label,
            url: target,
            headers: row.secret.clone(),
            body: read_template(app, "notify_webhook_body", DEFAULT_BODY),
        }),
        _ => None,
    }
}

pub(super) fn legacy_targets(app: &App) -> Vec<Target> {
    let mut list = Vec::new();
    if let (Some(token), Some(chat)) = (
        read_nonempty(app, "notify_telegram_token"),
        read_nonempty(app, "notify_telegram_chat"),
    ) {
        list.push(Target::Telegram {
            id: 0,
            label: "Telegram".into(),
            token,
            chat,
            text: read_template(app, "notify_telegram_text", DEFAULT_TEXT),
        });
    }
    if let Some(url) = read_nonempty(app, "notify_webhook_url") {
        list.push(Target::Webhook {
            id: 0,
            label: "Webhook".into(),
            url,
            headers: app.db.get("notify_webhook_headers").unwrap_or_default(),
            body: read_template(app, "notify_webhook_body", DEFAULT_BODY),
        });
    }
    list
}

pub(super) fn has_any_channel(app: &App) -> bool {
    if !legacy_targets(app).is_empty() {
        return true;
    }
    if app.db.webpush_subs("admin").is_ok_and(|s| !s.is_empty()) {
        return true;
    }
    app.db
        .notify_channels()
        .is_ok_and(|rows| rows.iter().any(|r| r.enabled && build_target(app, r).is_some()))
}

pub(super) fn resolve_targets(app: &App, note: &Note) -> Vec<Target> {
    let mut list = legacy_targets(app);
    if let Ok(rows) = app.db.notify_channels() {
        for row in rows {
            if channel_matches(&row, note) {
                if let Some(t) = build_target(app, &row) {
                    list.push(t);
                }
            }
        }
    }
    list
}

pub(super) fn sign_feishu(ts: i64, secret: &str) -> String {
    let key_material = format!("{ts}\n{secret}");
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key_material.as_bytes());
    B64_STD.encode(ring::hmac::sign(&key, b"").as_ref())
}

pub(super) fn sign_dingtalk_url(base_url: &str, ts_ms: i64, secret: &str) -> String {
    let payload = format!("{ts_ms}\n{secret}");
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let sig = B64_STD.encode(ring::hmac::sign(&key, payload.as_bytes()).as_ref());
    let mut pct = String::with_capacity(sig.len() * 2);
    for b in sig.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            pct.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(pct, "%{b:02X}");
        }
    }
    let joiner = if base_url.contains('?') { '&' } else { '?' };
    format!("{base_url}{joiner}timestamp={ts_ms}&sign={pct}")
}

#[derive(Deserialize)]
pub struct ChannelWriteBody {
    pub name: String,
    pub kind: String,
    pub target: String,
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub clear_secret: bool,
    #[serde(default)]
    pub groups: String,
    #[serde(default)]
    pub events: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

fn validate_channel(
    body: &ChannelWriteBody,
    already_has_secret: bool,
) -> Result<NotifyChannelInput, &'static str> {
    let name = crate::db::reported_text(body.name.trim(), 64);
    if name.is_empty() {
        return Err("通知通道名称不能为空");
    }
    let kind = body.kind.trim().to_ascii_lowercase();
    if !SUPPORTED_KINDS.contains(&kind.as_str()) {
        return Err("不支持的通知通道类型");
    }
    let target = body.target.trim().to_owned();
    if target.is_empty() {
        return Err("通知目标地址或 Chat ID 不能为空");
    }
    let trimmed_secret = body.secret.trim();
    if kind == "telegram" {
        if setting_error("notify_telegram_chat", &target).is_some() {
            return Err("Telegram Chat ID 要填数字 ID 或 @用户名");
        }
        let keeps_secret = !trimmed_secret.is_empty() || (already_has_secret && !body.clear_secret);
        if !keeps_secret {
            return Err("Telegram 通道必须填写 Bot Token");
        }
        if !trimmed_secret.is_empty() && setting_error("notify_telegram_token", trimmed_secret).is_some()
        {
            return Err("Telegram Bot Token 的格式应为 123456:ABC-DEF");
        }
    } else {
        let ok_url =
            reqwest::Url::parse(&target).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
        if !ok_url {
            return Err("通知目标 URL 必须以 http:// 或 https:// 开头");
        }
        if kind == "webhook" && !trimmed_secret.is_empty() && parse_custom_headers(trimmed_secret).is_err()
        {
            return Err("Webhook 请求头每行要写成「名称: 值」");
        }
    }
    Ok(NotifyChannelInput {
        name,
        kind,
        target,
        secret: body.secret.clone(),
        clear_secret: body.clear_secret,
        groups: crate::db::reported_text(body.groups.trim(), 512),
        events: crate::db::reported_text(body.events.trim(), 256),
        enabled: body.enabled,
    })
}

fn channel_to_json(row: &NotifyChannelRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "kind": row.kind,
        "target": row.target,
        "secret_set": !row.secret.is_empty(),
        "groups": row.groups,
        "events": row.events,
        "enabled": row.enabled,
        "created_at": row.created_at,
    })
}

pub async fn list_channels(Admin(app): Admin) -> Response {
    match app.db.notify_channels() {
        Ok(rows) => {
            let views: Vec<Value> = rows.iter().map(channel_to_json).collect();
            Json(json!({ "channels": views })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn save_channel(
    Admin(app): Admin,
    target: Option<Path<i64>>,
    body: Json<ChannelWriteBody>,
) -> Response {
    let existing = match target {
        Some(Path(id)) => match app.db.notify_channel(id) {
            Ok(Some(row)) => Some((id, !row.secret.is_empty())),
            Ok(None) => return answer(StatusCode::NOT_FOUND, "通知通道不存在"),
            Err(err) => return fail(err),
        },
        None => None,
    };
    let input = match validate_channel(&body.0, existing.is_some_and(|(_, has_secret)| has_secret)) {
        Ok(input) => input,
        Err(msg) => return answer(StatusCode::BAD_REQUEST, msg),
    };
    if let Some((id, _)) = existing {
        return crate::api::updated(app.db.update_notify_channel(id, &input), id, "通知通道不存在");
    }
    match app.db.create_notify_channel(&input) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn delete_channel(
    Admin(app): Admin,
    Path(id): Path<i64>,
) -> Response {
    crate::api::changed(app.db.delete_notify_channel(id), Some("通知通道不存在"))
}
