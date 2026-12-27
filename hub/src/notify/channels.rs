//! Notification settings validation, channel definitions, HMAC signing,
//! template rendering, and `/api/notify-channels` CRUD handlers.

use crate::api::endpoint::*;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine as _;
use reqwest::header::{HeaderName, HeaderValue};
use std::sync::Arc;

use super::dispatch::{format_clock, Note};
use crate::api::{reply, answer, Admin};
use crate::db::{NotifyChannelInput, NotifyChannelRow};
use crate::calendar_zone::Zone;

pub(super) const DEFAULT_BODY: &str =
    r#"{"event":"{{event}}","node":"{{node}}","title":"{{title}}","message":"{{message}}"}"#;
pub(super) const DEFAULT_TEXT: &str = "{{title}}\n{{message}}";

pub(super) const FLAP_GRACE_SECS: i64 = 1_800;

type Settings = std::collections::HashMap<String, String>;

fn bounded(value: &str, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
    value.parse().ok().filter(|v| range.contains(v))
}

// A single declaration defines the wire key, the typed sweep field, the
// validation error, and the string value returned to the settings form.
macro_rules! alert_policy {
    (limits { $($num:ident: $range:expr, $default:expr, $label:literal;)+ }
     switches { $($flag:ident: $enabled:literal, $caption:literal;)+ }) => {
        pub(crate) struct AlertPolicy {
            $(pub $num: i64,)+
            $(pub $flag: bool,)+
        }

        impl AlertPolicy {
            $(pub(super) fn $num(values: &Settings) -> i64 {
                values.get(stringify!($num)).and_then(|v| bounded(v, $range)).unwrap_or($default)
            })+
            $(pub(crate) fn $flag(values: &Settings) -> bool {
                match values.get(stringify!($flag)).map(String::as_str) {
                    Some("on") => true,
                    Some("off") => false,
                    _ => $enabled,
                }
            })+

            pub(super) fn from(values: &Settings) -> Self {
                Self {
                    $($num: Self::$num(values),)+
                    $($flag: Self::$flag(values),)+
                }
            }

            fn export(&self, out: &mut serde_json::Map<String, Value>) {
                $(out.insert(stringify!($num).into(), Value::String(self.$num.to_string()));)+
                $(out.insert(stringify!($flag).into(), json!(if self.$flag { "on" } else { "off" }));)+
            }
        }

        fn policy_error(key: &str, value: &str) -> Option<String> {
            match key {
                $(stringify!($num) => bounded(value, $range).is_none().then(|| {
                    format!("{}要填 {} 到 {} 之间的整数", $label, ($range).start(), ($range).end())
                }),)+
                $(stringify!($flag) => (!matches!(value, "on" | "off"))
                    .then(|| concat!($caption, "只能是 on 或 off").to_owned()),)+
                _ => Some(format!("没有这个设置项：{key}")),
            }
        }
    };
}

alert_policy! {
    limits {
        notify_grace: 1..=FLAP_GRACE_SECS / 60, 3, "离线宽限期";
        notify_traffic: 0..=100, 80, "流量提醒";
        notify_expiry: 0..=365, 7, "到期提醒";
        notify_cpu: 0..=100, 0, "CPU 告警阈值";
        notify_mem: 0..=100, 0, "内存告警阈值";
        notify_disk: 0..=100, 0, "磁盘告警阈值";
        notify_loss: 0..=100, 0, "丢包告警阈值";
        notify_loss_mins: 0..=30, 0, "丢包防抖时长";
        notify_metric_mins: 0..=30, 0, "负载防抖时长";
        notify_cert: 0..=365, 14, "证书到期提醒";
        digest_hour: 0..=23, 9, "简报推送时间";
    }
    switches {
        notify_login: true, "登录提醒";
        notify_container: false, "容器异常提醒";
        notify_smart: true, "硬盘 S.M.A.R.T. 提醒";
        notify_service: true, "守护服务提醒";
        notify_oom: true, "OOM 击杀提醒";
        notify_ssh: true, "SSH 爆破提醒";
        notify_rbl: true, "RBL 黑名单提醒";
        notify_domain: true, "域名与证书提醒";
        notify_push: true, "心跳看门狗提醒";
        notify_homelab: true, "Homelab 硬件提醒";
    }
}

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

pub(super) fn read_nonempty(app: &App, key: &str) -> Option<String> {
    app.db.get(key).filter(|s| !s.is_empty())
}

pub(super) fn read_template(app: &App, key: &str, fallback: &str) -> String {
    read_nonempty(app, key).unwrap_or_else(|| fallback.to_owned())
}

pub fn settings(values: &Settings, out: &mut serde_json::Map<String, Value>) {
    AlertPolicy::from(values).export(out);
    let text = |key: &str| values.get(key).map(String::as_str).filter(|s| !s.is_empty());
    let schedule = text("digest_schedule").filter(|v| matches!(*v, "daily" | "weekly")).unwrap_or("off");
    for (key, fallback) in [
        ("notify_groups", ""),
        ("notify_telegram_chat", ""),
        ("notify_telegram_text", DEFAULT_TEXT),
        ("notify_webhook_body", DEFAULT_BODY),
    ] {
        out.insert(key.into(), json!(text(key).unwrap_or(fallback)));
    }
    out.insert("digest_schedule".into(), json!(schedule));
    for key in SECRET_KEYS {
        out.insert(format!("{key}_set"), json!(text(key).is_some()));
    }
}

pub fn stored<'a>(key: &str, val: &'a str) -> &'a str {
    if key == "notify_telegram_text" && val == DEFAULT_TEXT {
        ""
    } else {
        val
    }
}

pub(crate) fn unpin_default_text(app: &App) -> anyhow::Result<()> {
    let key = "notify_telegram_text";
    match app.db.get(key).as_deref() {
        Some(DEFAULT_TEXT) => app.db.set(key, ""),
        _ => Ok(()),
    }
}

fn webhook_url(raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn telegram_name(value: &str, allow_dash: bool) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || (allow_dash && b == b'-'))
}

fn telegram_chat(value: &str) -> Result<(), &'static str> {
    let valid = value.strip_prefix('@').map_or_else(
        || digits(value.strip_prefix('-').unwrap_or(value)),
        |name| telegram_name(name, false),
    );
    valid.then_some(()).ok_or("Telegram Chat ID 要填数字 ID 或 @用户名")
}

fn telegram_token(value: &str) -> Result<(), &'static str> {
    value.split_once(':')
        .filter(|(id, token)| digits(id) && telegram_name(token, true))
        .map(drop)
        .ok_or("Telegram Bot Token 的格式应为 123456:ABC-DEF")
}

pub(super) fn template_probe(message: &str) -> Note {
    Note::compose("test", "{{message}}", message.into()).for_node(r#"a"b\c"#, "")
}

fn valid_body(template: &str) -> bool {
    let probe = template_probe("line\nline");
    let rendered = render_template(template, &probe, r#"s"i\te"#, Zone::default(), true);
    serde_json::from_str::<Value>(&rendered).is_ok()
}

pub(crate) fn setting_error(key: &str, value: &str) -> Option<String> {
    let problem = match (key, value) {
        ("notify_groups", groups) => (groups.len() > 512 || groups.chars().any(char::is_control))
            .then_some("告警生效分组列表过长或包含非法控制字符"),
        ("digest_schedule", schedule) => (!matches!(schedule, "off" | "daily" | "weekly"))
            .then_some("定期简报周期只能是 off、daily 或 weekly"),
        ("notify_webhook_headers", headers) => return parse_custom_headers(headers).err(),
        ("notify_telegram_token" | "notify_telegram_chat" | "notify_webhook_url" | "notify_webhook_body", "")
        | ("notify_telegram_text", _) => None,
        ("notify_telegram_token", token) => telegram_token(token).err(),
        ("notify_telegram_chat", chat) => telegram_chat(chat).err(),
        ("notify_webhook_url", url) => (!webhook_url(url)).then_some("Webhook URL 必须以 http:// 或 https:// 开头"),
        ("notify_webhook_body", body) => (!valid_body(body))
            .then_some("Webhook 请求体填入内容后必须是合法的 JSON，占位符要放在引号里"),
        _ => return policy_error(key, value),
    };
    problem.map(str::to_owned)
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
    // Each token is read from the original template exactly once. Unknown
    // tokens and incomplete delimiters remain literal, including nested "{{".
    let clock = format_clock(note.time, zone);
    let field = |name: &str| match name {
        "event" => Some(note.event),
        "node" => Some(note.node.as_str()),
        "title" => Some(note.title.as_str()),
        "message" => Some(note.message.as_str()),
        "site" => Some(site),
        "time" => Some(clock.as_str()),
        _ => None,
    };
    let mut pieces = tpl.split("{{");
    let mut output = String::with_capacity(tpl.len());
    output.push_str(pieces.next().unwrap_or_default());
    for piece in pieces {
        let replacement = piece.split_once("}}").and_then(|(key, rest)| Some((field(key)?, rest)));
        match replacement {
            Some((text, rest)) => {
                if escape_json {
                    let quoted = Value::from(text).to_string();
                    output.push_str(&quoted[1..quoted.len() - 1]);
                } else {
                    output.push_str(text);
                }
                output.push_str(rest);
            }
            None => {
                output.push_str("{{");
                output.push_str(piece);
            }
        }
    }
    output
}

pub(super) struct Target {
    pub id: i64,
    pub label: String,
    pub delivery: Delivery,
    scope: String,
}

#[derive(PartialEq)]
pub(super) enum Delivery {
    Telegram { token: String, chat: String, text: String },
    Bark { url: String, secret: String },
    Feishu { url: String, secret: String },
    Dingtalk { url: String, secret: String },
    Wecom { url: String },
    Discord { url: String },
    Webhook { url: String, headers: String, body: String },
}

impl Target {
    pub(super) fn route_tag(&self, app: &App) -> String {
        let kind = self.delivery.kind();
        let groups = group_scope(&self.scope);
        let tag = |fields: &[&str]| app.db.alert_route_tag(self.id, fields, &groups);
        match &self.delivery {
            Delivery::Telegram { token, chat, text } => tag(&[kind, token, chat, text]),
            Delivery::Bark { url, secret } | Delivery::Feishu { url, secret }
            | Delivery::Dingtalk { url, secret } => tag(&[kind, url, secret]),
            Delivery::Wecom { url } | Delivery::Discord { url } => tag(&[kind, url]),
            Delivery::Webhook { url, headers, body } => tag(&[kind, url, headers, body]),
        }
    }
}

impl Delivery {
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

    fn legacy(self, label: &str) -> Target {
        Target { id: 0, label: label.to_owned(), delivery: self, scope: String::new() }
    }
}

pub(super) fn accepts_event(row: &NotifyChannelRow, note: &Note) -> bool {
    if !row.enabled || note.event == "test" {
        return row.enabled;
    }
    if !row.events.trim().is_empty() {
        let bucket = super::dispatch::event(note.event).bucket;
        let stem = note.event.strip_suffix("_ok");
        let accepts = |key: &str| {
            key.eq_ignore_ascii_case(note.event)
                || key.eq_ignore_ascii_case(bucket)
                || stem.is_some_and(|base| key.eq_ignore_ascii_case(base))
        };
        if !crate::csv_items(&row.events).any(accepts) {
            return false;
        }
    }
    true
}

pub(super) fn channel_matches(row: &NotifyChannelRow, note: &Note) -> bool {
    if !accepts_event(row, note) {
        return false;
    }
    let mut groups = crate::csv_items(&row.groups).peekable();
    note.event == "test" || note.node.is_empty() || groups.peek().is_none()
        || groups.any(|allowed| note.groups.iter().any(|g| allowed.eq_ignore_ascii_case(g)))
}

pub(super) fn build_target(app: &App, row: &NotifyChannelRow) -> Option<Target> {
    let url = row.target.trim().to_owned();
    let secret = row.secret.trim();
    let delivery = match row.kind.as_str() {
        "telegram" if !url.is_empty() && !secret.is_empty() => Delivery::Telegram {
            token: secret.to_owned(),
            chat: url,
            text: read_template(app, "notify_telegram_text", DEFAULT_TEXT),
        },
        "bark" => Delivery::Bark { url, secret: secret.to_owned() },
        "feishu" => Delivery::Feishu { url, secret: secret.to_owned() },
        "dingtalk" => Delivery::Dingtalk { url, secret: secret.to_owned() },
        "wecom" => Delivery::Wecom { url },
        "discord" => Delivery::Discord { url },
        "webhook" => Delivery::Webhook {
            url,
            headers: row.secret.clone(),
            body: read_template(app, "notify_webhook_body", DEFAULT_BODY),
        },
        _ => return None,
    };
    let label = if row.name.trim().is_empty() { &row.kind } else { &row.name };
    Some(Target { id: row.id, label: label.clone(), delivery, scope: row.groups.clone() })
}

pub(super) fn legacy_targets(app: &App) -> Vec<Target> {
    app.db.read_settings(|values| {
        let text = |key: &str| values.get(key).filter(|v| !v.is_empty());
        let telegram = text("notify_telegram_token").zip(text("notify_telegram_chat"))
            .map(|(token, chat)| Delivery::Telegram {
                token: token.clone(),
                chat: chat.clone(),
                text: text("notify_telegram_text").map_or(DEFAULT_TEXT, String::as_str).to_owned(),
            }.legacy("Telegram"));
        let webhook = text("notify_webhook_url").map(|url| Delivery::Webhook {
            url: url.clone(),
            headers: text("notify_webhook_headers").cloned().unwrap_or_default(),
            body: text("notify_webhook_body").map_or(DEFAULT_BODY, String::as_str).to_owned(),
        }.legacy("Webhook"));
        telegram.into_iter().chain(webhook).collect()
    })
}

pub(super) fn has_any_channel(app: &App) -> bool {
    let legacy = app.db.read_settings(|values| {
        let configured = |key: &str| values.get(key).is_some_and(|s| !s.is_empty());
        configured("notify_webhook_url") || (configured("notify_telegram_token") && configured("notify_telegram_chat"))
    });
    legacy || app.db.webpush_subs("admin").is_ok_and(|s| !s.is_empty())
        || app.db.notify_channels().is_ok_and(|rows| {
            rows.iter().any(|r| r.enabled && build_target(app, r).is_some())
        })
}

pub(super) fn resolve_targets(app: &App, note: &Note) -> Vec<Target> {
    let mut list = legacy_targets(app);
    if let Ok(rows) = app.db.notify_channels() {
        list.extend(rows.into_iter().filter(|row| channel_matches(row, note))
            .filter_map(|row| build_target(app, &row)));
    }
    list
}

fn group_scope(raw: &str) -> Vec<String> {
    let mut groups = crate::csv_items(raw).map(str::to_ascii_lowercase).collect::<Vec<_>>();
    groups.sort_unstable();
    groups.dedup();
    groups
}

// The queued body is already scoped. Matching just one group again could
// re-send details from a group which has since been removed.
pub(super) fn still_selected(app: &App, target: &Target, note: &Note) -> bool {
    if target.id == 0 {
        return legacy_targets(app).iter().any(|t| t.delivery == target.delivery);
    }
    let Ok(Some(row)) = app.db.notify_channel(target.id) else { return false };
    accepts_event(&row, note)
        && (target.scope == row.groups || group_scope(&target.scope) == group_scope(&row.groups))
        && build_target(app, &row).is_some_and(|current| current.delivery == target.delivery)
}

pub(super) fn deliveries(app: &App, note: &Arc<Note>) -> Vec<(Target, Arc<Note>)> {
    if !note.current(app) { return Vec::new(); }
    // Only the immutable alert body is shared. Credentials, templates,
    // delivery attempts and logs are still specific to each target.
    let mut scoped = std::collections::HashMap::new();
    resolve_targets(app, note).into_iter().filter_map(|target| {
        if let Some(batch) = &note.batch {
            let groups = group_scope(&target.scope);
            if !groups.is_empty() {
                let body = scoped.entry(groups).or_insert_with_key(|groups| {
                    batch.scoped(note.event, groups).map(|n| Arc::new(n.at(note.time).in_epoch(note.epoch)))
                });
                return Some((target, Arc::clone(body.as_ref()?)));
            }
        }
        Some((target, Arc::clone(note)))
    }).collect()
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
    let pct = crate::egress::percent_encode(&sig);
    let joiner = if base_url.contains('?') { '&' } else { '?' };
    format!("{base_url}{joiner}timestamp={ts_ms}&sign={pct}")
}

fn validate_channel(
    body: NotifyChannelInput,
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
        telegram_chat(&target)?;
        match trimmed_secret {
            "" if body.clear_secret || !already_has_secret => return Err("Telegram 通道必须填写 Bot Token"),
            "" => {}
            token => telegram_token(token)?,
        }
    } else {
        if !webhook_url(&target) {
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
        groups: crate::db::reported_text(body.groups.trim(), 512),
        events: crate::db::reported_text(body.events.trim(), 256),
        ..body
    })
}

pub async fn list_channels(Admin(app): Admin) -> Response {
    reply::field("channels", app.db.notify_channels())
}

pub async fn save_channel(
    (Admin(app), target): AdminEdit,
    Json(edit): Json<NotifyChannelInput>,
) -> ApiResult {
    let existing = target.map(|Path(id)| {
        let row = reply::required(app.db.notify_channel(id), StatusCode::NOT_FOUND, "通知通道不存在")?;
        Ok::<_, Response>((id, !row.secret.is_empty()))
    }).transpose()?;
    let input = validate_channel(edit, existing.is_some_and(|(_, secret)| secret))
        .map_err(|msg| answer(StatusCode::BAD_REQUEST, msg))?;
    Ok(match existing {
        Some((id, _)) => crate::api::updated(app.db.update_notify_channel(id, &input), id, "通知通道不存在"),
        None => reply::field("id", app.db.create_notify_channel(&input)),
    })
}

pub async fn delete_channel(
    (Admin(app), Path(id)): AdminPath,
) -> Response {
    crate::api::changed(app.db.delete_notify_channel(id), Some("通知通道不存在"))
}
