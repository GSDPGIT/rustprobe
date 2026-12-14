//! Async alert queue, multi-channel HTTP delivery with retries, incident fan-out,
//! and test / log retry HTTP endpoints.

use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{TimeZone, Utc};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Semaphore};
use tracing::{debug, warn};

use super::channels::{
    build_target, legacy_targets, parse_custom_headers, read_nonempty, read_toggle,
    render_template, resolve_targets, sign_dingtalk_url, sign_feishu, Target,
};
use super::sweep::build_fleet_digest;
use crate::api::{reply, answer, fail, Admin};
use crate::db::AlertLogInput;
use crate::calendar_zone::Zone;
use crate::{App, Shared};

pub const QUEUE: usize = 64;
const MAX_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(10);

const EVENT_NAMES: &[&str] = &[
    "offline", "online", "traffic", "expiry", "renew", "cpu", "cpu_ok", "mem", "mem_ok", "disk",
    "disk_ok", "loss", "loss_ok", "cert", "container", "smart", "service", "service_ok", "oom",
    "ssh", "rbl", "homelab", "homelab_ok", "domain", "domain_ok", "push", "push_ok", "digest",
    "login", "test",
];

#[derive(Debug, Clone, Default)]
pub struct Note {
    pub event: &'static str,
    pub node: String,
    pub groups: Vec<String>,
    pub title: String,
    pub message: String,
    pub time: i64,
}

struct SendErr {
    retryable: bool,
    http_code: i64,
    detail: String,
    shown: String,
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub(super) fn db_blocking<R>(op: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(op),
        _ => op(),
    }
}

pub(super) fn site_title(app: &App) -> String {
    read_nonempty(app, "site_name").unwrap_or_else(|| "RustProbe".into())
}

pub(super) fn format_clock(ts: i64, zone: Zone) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|dt| zone.local(dt).format("%m-%d %H:%M %:z").to_string())
        .unwrap_or_default()
}

fn severity_palette(event: &str, title: &str) -> (&'static str, u32) {
    if title.starts_with("🟢") {
        return ("green", 0x10B981);
    }
    match event {
        "offline" | "container" | "smart" | "service" | "oom" | "homelab" | "ssh" | "rbl"
        | "domain" | "push" => ("red", 0xEF4444),
        "online" | "cpu_ok" | "mem_ok" | "disk_ok" | "loss_ok" | "service_ok" | "homelab_ok"
        | "domain_ok" | "push_ok" | "test" => ("green", 0x10B981),
        "traffic" | "expiry" | "cpu" | "mem" | "disk" | "loss" | "cert" => ("orange", 0xF59E0B),
        _ => ("blue", 0x3B82F6),
    }
}

async fn send_to_target(app: &App, target: &Target, note: &Note) -> Result<u16, SendErr> {
    let site = site_title(app);
    let zone = app.db.hub_zone();
    let clock = || format_clock(note.time, zone.clone());
    let heading = format!("[{site}] {}", note.title);
    let (card_tpl, embed_color) = severity_palette(note.event, &note.title);

    let req = match target {
        Target::Telegram {
            token, chat, text, ..
        } => http_client()
            .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
            .json(&json!({
                "chat_id": chat,
                "text": render_template(text, note, &site, zone, false),
            })),
        Target::Bark { url, secret, .. } => {
            let mut body = json!({
                "title": heading,
                "body": note.message,
                "group": "RustProbe",
                "sound": "minuet",
            });
            if !secret.is_empty() {
                body["device_key"] = json!(secret);
            }
            http_client().post(url).json(&body)
        }
        Target::Feishu { url, secret, .. } => {
            let mut body = json!({
                "msg_type": "interactive",
                "card": {
                    "header": {
                        "title": { "tag": "plain_text", "content": heading },
                        "template": card_tpl,
                    },
                    "elements": [{
                        "tag": "div",
                        "text": {
                            "tag": "lark_md",
                            "content": format!("{}\n\n🕒 {}", note.message, clock()),
                        }
                    }]
                }
            });
            if !secret.is_empty() {
                let ts = Utc::now().timestamp();
                body["timestamp"] = json!(ts.to_string());
                body["sign"] = json!(sign_feishu(ts, secret));
            }
            http_client().post(url).json(&body)
        }
        Target::Dingtalk { url, secret, .. } => {
            let endpoint = if secret.is_empty() {
                url.clone()
            } else {
                sign_dingtalk_url(url, Utc::now().timestamp_millis(), secret)
            };
            let md = format!(
                "### {}\n\n{}\n\n> {}",
                heading,
                note.message.replace('\n', "\n\n"),
                clock()
            );
            http_client().post(endpoint).json(&json!({
                "msgtype": "markdown",
                "markdown": { "title": heading, "text": md }
            }))
        }
        Target::Wecom { url, .. } => {
            let md = format!(
                "**{}**\n{}\n> <font color=\"comment\">{}</font>",
                heading, note.message, clock()
            );
            http_client()
                .post(url)
                .json(&json!({ "msgtype": "markdown", "markdown": { "content": md } }))
        }
        Target::Discord { url, .. } => http_client().post(url).json(&json!({
            "embeds": [{
                "title": heading,
                "description": note.message,
                "color": embed_color,
                "footer": { "text": format!("RustProbe · {}", clock()) }
            }]
        })),
        Target::Webhook {
            url, headers, body, ..
        } => {
            let mut hdr_map = HeaderMap::new();
            hdr_map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            let custom = parse_custom_headers(headers).map_err(|msg| SendErr {
                retryable: false,
                http_code: 0,
                shown: msg.clone(),
                detail: msg,
            })?;
            for (k, v) in custom {
                hdr_map.insert(k, v);
            }
            http_client()
                .post(url)
                .headers(hdr_map)
                .body(render_template(body, note, &site, zone, true))
        }
    };

    let mut resp = req.send().await.map_err(|err| SendErr {
        retryable: true,
        http_code: 0,
        shown: if err.is_timeout() { "请求超时" } else { "连不上对方服务器" }.into(),
        detail: format!("{:#}", anyhow::Error::from(err.without_url())),
    })?;
    let status = resp.status();
    let code = status.as_u16();
    let snippet = resp.chunk().await.ok().flatten().unwrap_or_default();

    if status.is_success() {
        if matches!(target, Target::Feishu { .. } | Target::Dingtalk { .. } | Target::Wecom { .. }) {
            check_receipt(&snippet, code)?;
        }
        return Ok(code);
    }

    let hint = match (target.is_telegram(), code) {
        (_, 300..=399) => "地址发生了跳转，请填写跳转后的地址",
        (true, 401 | 404) => "Bot Token 不对",
        (true, 400) => "Chat ID 不对，或者 bot 还没有加入这个会话",
        (true, 403) => "bot 被这个会话移除或屏蔽了",
        (_, 401 | 403) => "对方拒绝了鉴权，检查 URL 或请求头里的凭据",
        (_, 404) => "地址不存在，检查 URL",
        (_, 429) => "发送太频繁，被对方限流",
        (_, 500..) => "对方服务器出错",
        _ => "对方拒收了这条消息，检查请求体格式",
    };
    let preview: String = String::from_utf8_lossy(&snippet).chars().take(300).collect();
    Err(SendErr {
        retryable: status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS,
        http_code: i64::from(code),
        shown: format!("{hint}（HTTP {code}）"),
        detail: format!("{status}: {}", preview.trim()),
    })
}

fn check_receipt(body: &[u8], code: u16) -> Result<(), SendErr> {
    let Ok(data) = serde_json::from_slice::<Value>(body) else { return Ok(()) };
    let result = ["code", "errcode"].into_iter().find_map(|key| data[key].as_i64());
    let Some(error) = result.filter(|&v| v != 0) else { return Ok(()) };
    let text = data.get("msg").or_else(|| data.get("errmsg")).and_then(Value::as_str);
    Err(SendErr {
        retryable: false,
        http_code: i64::from(code),
        shown: format!("机器人接口返回错误码 {error}，请检查 Webhook 地址或加签密钥"),
        detail: format!("errcode {error}: {}", text.unwrap_or("unknown error")),
    })
}

fn log_attempt(app: &App, target: &Target, note: &Note, outcome: &Result<u16, SendErr>) {
    let (status, http_code, error_msg) = match outcome {
        Ok(c) => ("ok", i64::from(*c), ""),
        Err(e) => ("failed", e.http_code, e.shown.as_str()),
    };
    let row = AlertLogInput {
        event: note.event,
        node_name: &note.node,
        channel_id: target.id(),
        channel_name: target.name(),
        channel_kind: target.kind(),
        title: &note.title,
        message: &note.message,
        status,
        http_code,
        error_msg,
    };
    if let Err(err) = db_blocking(|| app.db.insert_alert_log(&row)) {
        warn!("recording alert_log failed: {err:#}");
    }
}

pub fn send(app: &App, mut note: Note) {
    note.time = Utc::now().timestamp();
    if let Err(mpsc::error::TrySendError::Full(dropped)) = app.notes.try_send(note) {
        warn!("notification queue is full; dropped {:?}", dropped.title);
    }
}

pub(crate) fn push_transition(app: &App, mon: &crate::db::PushCheckRow) {
    if !mon.notify || app.db.get("notify_push").as_deref() == Some("off") {
        return;
    }
    let name = &mon.name;
    let (event, title, body) = if mon.down_since == 0 {
        (
            "push_ok",
            format!("🟢 被动心跳已恢复：{name}"),
            format!("监控项「{name}」已重新上报正常心跳。"),
        )
    } else {
        let streak = mon.fail_streak;
        let body = if mon.last_msg.is_empty() {
            format!("监控项「{name}」连续 {streak} 次报告执行失败。")
        } else {
            format!("监控项「{name}」连续 {streak} 次报告异常：{}", mon.last_msg)
        };
        ("push", format!("🔴 被动心跳上报异常：{name}"), body)
    };
    emit(app, event, name, &mon.group_name, title, body);
}

pub fn emit(
    app: &App,
    event: &'static str,
    node: &str,
    group: &str,
    title: String,
    message: String,
) {
    let groups = match group.trim() {
        "" => Vec::new(),
        name => vec![name.to_owned()],
    };
    let note = Note {
        event,
        node: node.to_owned(),
        groups,
        title,
        message,
        ..Default::default()
    };
    send(app, note);
}

pub fn signed_in(app: &App, method: &str, ip: IpAddr) {
    if read_toggle(app, "notify_login", true) {
        emit(app, "login", "", "", "🔑 面板登录".into(), format!("{method} · 来自 {ip}"));
    }
}

async fn deliver_one(hub: Shared, target: Target, note: Arc<Note>) {
    static HTTP_SLOTS: Semaphore = Semaphore::const_new(16);
    for attempt in 1..=MAX_ATTEMPTS {
        let Ok(slot) = HTTP_SLOTS.acquire().await else { return };
        let result = send_to_target(&hub, &target, &note).await;
        drop(slot);
        if let Err(error) = &result {
            if error.retryable && attempt < MAX_ATTEMPTS {
                debug!("{} alert {:?}, attempt {attempt}: {}", target.name(), note.title, error.detail);
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }
            warn!("{} alert {:?} not delivered: {}", target.name(), note.title, error.detail);
        }
        log_attempt(&hub, &target, &note, &result);
        return;
    }
}

pub async fn deliver(app: Shared, mut inbox: mpsc::Receiver<Note>) {
    static WORK_SLOTS: Semaphore = Semaphore::const_new(64);

    let (push_tx, mut push_rx) = mpsc::channel::<(String, String)>(64);
    let push_hub = app.clone();
    tokio::spawn(async move {
        while let Some((title, body)) = push_rx.recv().await {
            let _ = crate::webpush::broadcast_scope(&push_hub, "admin", &title, &body, "/admin").await;
        }
    });

    while let Some(note) = inbox.recv().await {
        let note = Arc::new(note);
        let push_heading = format!("[{}] {}", site_title(&app), note.title);
        if push_tx.try_send((push_heading, note.message.clone())).is_err() {
            warn!("Web Push queue is full; dropped an administrator notification");
        }
        for target in resolve_targets(&app, &note) {
            let Ok(permit) = WORK_SLOTS.try_acquire() else {
                warn!("{} alert {:?} dropped: delivery concurrency limit reached", target.name(), note.title);
                let err = Err(SendErr {
                    retryable: false,
                    http_code: 0,
                    detail: "delivery concurrency limit reached".into(),
                    shown: "告警并发队列已满，已丢弃（可在告警日志中手动重试）".into(),
                });
                log_attempt(&app, &target, &note, &err);
                continue;
            };
            let hub = app.clone();
            let note = Arc::clone(&note);
            tokio::spawn(async move {
                let _guard = permit;
                deliver_one(hub, target, note).await;
            });
        }
    }
}

pub fn fanout_incident(
    app: Shared,
    page_slug: String,
    title: String,
    status: String,
    severity: String,
    body: String,
) {
    const MAX_CONCURRENT: usize = 16;
    static FANOUT_HTTP: Semaphore = Semaphore::const_new(MAX_CONCURRENT);
    const REQ_TIMEOUT: Duration = Duration::from_secs(10);

    tokio::spawn(async move {
        let filter = (!page_slug.is_empty()).then_some(page_slug.as_str());
        if let (Ok(subs), Ok(client)) = (app.db.status_subscribers(filter), crate::egress::public_client()) {
            let payload = Bytes::from(json!({
                "event": "incident",
                "page_slug": page_slug,
                "title": title,
                "status": status,
                "severity": severity,
                "body": body,
                "ts": Utc::now().timestamp(),
            }).to_string());
            let urls = subs
                .into_iter()
                .filter(|s| s.kind == "webhook")
                .filter_map(|s| crate::egress::public_https_url(&s.target))
                .take(crate::db::Db::MAX_STATUS_SUBSCRIBERS_GLOBAL as usize);
            let mut tasks = tokio::task::JoinSet::new();
            for url in urls {
                if tasks.len() == MAX_CONCURRENT {
                    tasks.join_next().await;
                }
                let req = client.post(url).header(CONTENT_TYPE, "application/json").body(payload.clone());
                tasks.spawn(async move {
                    let Ok(_permit) = FANOUT_HTTP.acquire().await else { return };
                    let _ = tokio::time::timeout(REQ_TIMEOUT, req.send()).await;
                });
            }
            while tasks.join_next().await.is_some() {}
        }
        if !page_slug.is_empty() {
            let link = format!("/s/{page_slug}");
            let text = if body.is_empty() { &title } else { &body };
            let summary = format!("[{status}] {text}");
            let scope = format!("status:{page_slug}");
            let _ = crate::webpush::broadcast_scope(&app, &scope, &title, &summary, &link).await;
        }
    });
}

async fn send_direct_batch(
    app: &App,
    targets: &[Target],
    note: &Note,
    empty: &str,
    success: impl FnOnce() -> Response,
) -> Response {
    if targets.is_empty() {
        return answer(StatusCode::BAD_REQUEST, empty);
    }
    let mut errs = Vec::new();
    for t in targets {
        let res = send_to_target(app, t, note).await;
        log_attempt(app, t, note, &res);
        if let Err(e) = res {
            warn!("{} direct alert failed: {}", t.name(), e.detail);
            errs.push(format!("{}：{}", t.name(), e.shown));
        }
    }
    if errs.is_empty() {
        success()
    } else {
        answer(StatusCode::BAD_GATEWAY, errs.join("；"))
    }
}

fn test_note(message: String) -> Note {
    Note {
        event: "test",
        title: "✅ 测试通知".into(),
        message,
        time: Utc::now().timestamp(),
        ..Default::default()
    }
}

const NO_TARGETS: &str = "还没有配置通知渠道";

pub async fn test(Admin(app): Admin) -> Response {
    let note = test_note("收到这条说明通知渠道可用".into());
    let targets = resolve_targets(&app, &note);
    send_direct_batch(&app, &targets, &note, NO_TARGETS, || {
        Json(json!({ "sent": targets.iter().map(Target::name).collect::<Vec<_>>() })).into_response()
    }).await
}

pub async fn test_channel(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let row = match app.db.notify_channel(id) {
        Ok(Some(r)) => r,
        Ok(None) => return answer(StatusCode::NOT_FOUND, "通知通道不存在"),
        Err(err) => return fail(err),
    };
    let Some(target) = build_target(&app, &row) else {
        return answer(StatusCode::BAD_REQUEST, "该通知通道配置不完整");
    };
    let note = test_note(format!("通道「{}」连接正常", row.name));
    send_direct_batch(&app, &[target], &note, NO_TARGETS, || {
        Json(json!({ "ok": true, "sent": [row.name] })).into_response()
    }).await
}

pub async fn digest_test(Admin(app): Admin) -> Response {
    let mut note = match db_blocking(|| build_fleet_digest(&app, Utc::now())) {
        Ok(n) => n,
        Err(err) => return fail(err),
    };
    let mut targets = resolve_targets(&app, &note);
    if targets.is_empty() {
        let event = std::mem::replace(&mut note.event, "test");
        targets = resolve_targets(&app, &note);
        note.event = event;
    }
    send_direct_batch(&app, &targets, &note, NO_TARGETS, reply::ok).await
}

pub async fn list_logs(Admin(app): Admin) -> Response {
    reply::field("logs", db_blocking(|| app.db.alert_logs(500)))
}

pub async fn clear_logs(Admin(app): Admin) -> Response {
    reply::acknowledge(db_blocking(|| app.db.clear_alert_logs()))
}

pub async fn retry_log(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let row = match db_blocking(|| app.db.alert_log(id)) {
        Ok(Some(l)) => l,
        Ok(None) => return answer(StatusCode::NOT_FOUND, "告警记录不存在"),
        Err(err) => return fail(err),
    };
    let ev = EVENT_NAMES
        .iter()
        .copied()
        .find(|&k| k == row.event)
        .unwrap_or("retry");
    let note = Note {
        event: ev,
        node: row.node_name,
        groups: Vec::new(),
        title: row.title,
        message: row.message,
        time: Utc::now().timestamp(),
    };
    let targets: Vec<Target> = if row.channel_id > 0 {
        match db_blocking(|| app.db.notify_channel(row.channel_id)) {
            Ok(Some(ch)) => build_target(&app, &ch).into_iter().collect(),
            Ok(None) => return answer(StatusCode::BAD_REQUEST, "原通知通道已被删除"),
            Err(err) => return fail(err),
        }
    } else {
        let mut matched: Vec<Target> = legacy_targets(&app)
            .into_iter()
            .filter(|t| t.kind() == row.channel_kind)
            .collect();
        if matched.is_empty() {
            matched = resolve_targets(&app, &note);
        }
        matched
    };
    send_direct_batch(&app, &targets, &note, "没有找到可重试的通知渠道", reply::ok).await
}
