//! Async alert queue, multi-channel HTTP delivery with retries, incident fan-out,
//! and test / log retry HTTP endpoints.

use crate::api::endpoint::*;
use std::{
    net::IpAddr,
    sync::{Arc, LazyLock},
    time::Duration,
};
use crate::db::db_blocking;
use axum::body::Bytes;
use chrono::DateTime;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use tokio::sync::{mpsc, Semaphore};

use super::channels::{
    build_target, legacy_targets, parse_custom_headers, read_nonempty, AlertPolicy,
    render_template, resolve_targets, sign_dingtalk_url, sign_feishu, Delivery, Target,
};
use super::sweep::build_fleet_digest;
use crate::api::{reply, answer, fail, Admin};
use crate::db::AlertLogInput;
use crate::calendar_zone::Zone;

pub(crate) const QUEUE: usize = 64;
const MAX_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(10);
const RECEIPT_LIMIT: usize = 16 * 1024;

// Delivery, event selectors and log replay must agree on each event.
// The fallback retains the original "retry" label for unknown log entries.
type Palette = (&'static str, u32);
const GREEN: Palette = ("green", 0x10B981);
const BLUE: Palette = ("blue", 0x3B82F6);
const RED: Palette = ("red", 0xEF4444);
const ORANGE: Palette = ("orange", 0xF59E0B);

pub(super) struct Event {
    name: &'static str,
    pub bucket: &'static str,
    palette: Palette,
}

macro_rules! catalog {
    ($($bucket:literal { $($name:literal: $color:ident),+ })+) => {
        pub(super) fn event(key: &str) -> Event {
            match key {
                $($($name => Event { name: $name, bucket: $bucket, palette: $color },)+)+
                _ => Event { name: "retry", bucket: "other", palette: BLUE },
            }
        }
    };
}

catalog! {
    "offline" { "offline": RED, "online": GREEN, "push": RED, "push_ok": GREEN }
    "traffic" { "traffic": ORANGE }
    "expiry" { "expiry": ORANGE, "renew": BLUE }
    "load" {
        "cpu": ORANGE, "cpu_ok": GREEN, "mem": ORANGE, "mem_ok": GREEN,
        "disk": ORANGE, "disk_ok": GREEN, "loss": ORANGE, "loss_ok": GREEN
    }
    "cert" { "cert": ORANGE, "domain": RED, "domain_ok": GREEN }
    "hardware" { "container": RED, "smart": RED, "oom": RED, "homelab": RED, "homelab_ok": GREEN }
    "service" { "service": RED, "service_ok": GREEN }
    "security" { "ssh": RED, "rbl": RED }
    "digest" { "digest": BLUE }
    "login" { "login": BLUE }
    "other" { "test": GREEN }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Note {
    pub(super) epoch: u64,
    pub(super) event: &'static str,
    pub(super) node: String,
    pub(super) groups: Vec<String>,
    pub(super) batch: Option<Arc<super::sweep::MixedBatch>>,
    pub(super) title: String,
    pub(super) message: String,
    pub(super) time: i64,
}

struct SendErr {
    retryable: bool,
    http_code: i64,
    detail: String,
    shown: String,
}

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let options = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    options.timeout(Duration::from_secs(15)).build().unwrap_or_default()
});

pub(super) fn site_title(app: &App) -> String {
    read_nonempty(app, "site_name").unwrap_or_else(|| "RustProbe".into())
}

pub(super) fn format_clock(ts: i64, zone: Zone) -> String {
    DateTime::from_timestamp(ts, 0).map_or_else(String::new, |utc| {
        zone.local(utc).format("%m-%d %H:%M %:z").to_string()
    })
}

impl Note {
    fn palette(&self) -> Palette {
        // Some recovery notices intentionally reuse the failure event.
        if self.title.starts_with("🟢") { GREEN } else { event(self.event).palette }
    }

    pub(super) fn compose(event: &'static str, title: impl Into<String>, message: String) -> Self {
        Self { event, title: title.into(), message, ..Self::default() }
    }

    pub(super) fn for_node(mut self, node: &str, group: &str) -> Self {
        self.node = node.to_owned();
        if !group.is_empty() {
            self.groups.push(group.to_owned());
        }
        self
    }

    pub(super) fn at(mut self, timestamp: i64) -> Self {
        self.time = timestamp;
        self
    }

    pub(super) fn in_epoch(mut self, epoch: u64) -> Self {
        self.epoch = epoch;
        self
    }

    pub(super) fn current(&self, app: &App) -> bool {
        self.epoch == app.db.restore_epoch()
    }

    pub(super) fn test(message: String) -> Self {
        Self::compose("test", "✅ 测试通知", message).at(crate::unix_now())
    }
}

async fn send_to_target(app: &App, target: &Target, note: &Note) -> Result<u16, SendErr> {
    let site = site_title(app);
    let zone = app.db.hub_zone();
    let clock = || format_clock(note.time, zone.clone());
    let heading = format!("[{site}] {}", note.title);
    let (card_tpl, embed_color) = note.palette();

    let req = match &target.delivery {
        Delivery::Telegram { token, chat, text } => HTTP
            .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
            .json(&json!({
                "chat_id": chat,
                "text": render_template(text, note, &site, zone, false),
            })),
        Delivery::Bark { url, secret } => {
            let mut body = json!({
                "title": heading,
                "body": note.message,
                "group": "RustProbe",
                "sound": "minuet",
            });
            if !secret.is_empty() {
                body["device_key"] = json!(secret);
            }
            HTTP.post(url).json(&body)
        }
        Delivery::Feishu { url, secret } => {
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
                let ts = crate::unix_now();
                body["timestamp"] = json!(ts.to_string());
                body["sign"] = json!(sign_feishu(ts, secret));
            }
            HTTP.post(url).json(&body)
        }
        Delivery::Dingtalk { url, secret } => {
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
            HTTP.post(endpoint).json(&json!({
                "msgtype": "markdown",
                "markdown": { "title": heading, "text": md }
            }))
        }
        Delivery::Wecom { url } => {
            let md = format!(
                "**{}**\n{}\n> <font color=\"comment\">{}</font>",
                heading, note.message, clock()
            );
            HTTP
                .post(url)
                .json(&json!({ "msgtype": "markdown", "markdown": { "content": md } }))
        }
        Delivery::Discord { url } => HTTP.post(url).json(&json!({
            "embeds": [{
                "title": heading,
                "description": note.message,
                "color": embed_color,
                "footer": { "text": format!("RustProbe · {}", clock()) }
            }]
        })),
        Delivery::Webhook { url, headers, body } => {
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
            HTTP
                .post(url)
                .headers(hdr_map)
                .body(render_template(body, note, &site, zone, true))
        }
    };

    let resp = req.send().await.map_err(|err| SendErr {
        retryable: true,
        http_code: 0,
        shown: if err.is_timeout() { "请求超时" } else { "连不上对方服务器" }.into(),
        detail: format!("{:#}", anyhow::Error::from(err.without_url())),
    })?;
    let status = resp.status();
    if !status.is_success() {
        return target.delivery.receipt(status, &[]);
    }
    if target.delivery.checks_receipt() {
        let body = read_bounded_receipt(resp, status.as_u16()).await?;
        return target.delivery.receipt(status, &body);
    }
    Ok(status.as_u16())
}

async fn read_bounded_receipt(mut resp: reqwest::Response, code: u16) -> Result<Vec<u8>, SendErr> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| receipt_anomaly(code, "stream read failed"))? {
        if chunk.len() > RECEIPT_LIMIT.saturating_sub(buf.len()) {
            return Err(receipt_anomaly(code, "response exceeded 16 KiB limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn receipt_anomaly(code: u16, reason: &'static str) -> SendErr {
    SendErr {
        retryable: false,
        http_code: i64::from(code),
        shown: "机器人接口返回异常回执，请核查渠道状态（未自动重试以避免重复通知）".into(),
        detail: format!("receipt anomaly ({reason}, http {code})"),
    }
}

impl Delivery {
    fn checks_receipt(&self) -> bool {
        matches!(self, Self::Feishu { .. } | Self::Dingtalk { .. } | Self::Wecom { .. })
    }

    fn receipt(&self, status: StatusCode, body: &[u8]) -> Result<u16, SendErr> {
        let code = status.as_u16();
        if !status.is_success() {
            let hint = self.error_hint(code);
            return Err(SendErr {
                retryable: status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS,
                http_code: i64::from(code),
                shown: format!("{hint}（HTTP {code}）"),
                detail: format!("http status {code}"),
            });
        }
        if self.checks_receipt() {
            check_receipt(body, code)?;
        }
        Ok(code)
    }

    fn error_hint(&self, code: u16) -> &'static str {
        match code {
            300..=399 => "地址发生了跳转，请填写跳转后的地址",
            401 | 404 if matches!(self, Self::Telegram { .. }) => "Bot Token 不对",
            400 if matches!(self, Self::Telegram { .. }) => "Chat ID 不对，或者 bot 还没有加入这个会话",
            403 if matches!(self, Self::Telegram { .. }) => "bot 被这个会话移除或屏蔽了",
            401 | 403 => "对方拒绝了鉴权，检查 URL 或请求头里的凭据",
            404 => "地址不存在，检查 URL",
            429 => "发送太频繁，被对方限流",
            500.. => "对方服务器出错",
            _ => "对方拒收了这条消息，检查请求体格式",
        }
    }
}

scenarios!(@group check {
    ambiguous_bot_receipts_never_report_delivery_or_trigger_an_automatic_retry {
        let routes = [
            Delivery::Wecom { url: String::new() },
            Delivery::Dingtalk { url: String::new(), secret: String::new() },
            Delivery::Feishu { url: String::new(), secret: String::new() },
        ];
        for route in routes {
            for raw in [
                r#"{}"#,
                r#"[0]"#,
                r#"{"message":"private text"}"#,
                r#"{"errcode":null}"#,
                r#"{"code":false}"#,
                r#"{"code":0,"errcode":501}"#,
                r#"{"code":0,"StatusCode":123}"#,
                r#"{"code":0,"errcode":"private text"}"#,
                r#"{"errcode":501,"errcode":0}"#,
                r#"{"errcode":"501","errmsg":"private text"}"#,
            ] {
                let Err(failure) = route.receipt(StatusCode::OK, raw.as_bytes()) else {
                    panic!("accepted ambiguous {} receipt {raw}", route.kind());
                };
                assert!(!failure.retryable);
                assert_eq!(failure.http_code, 200);
                assert!(!failure.detail.contains("private text") && !failure.shown.contains("private text"));
            }
            for raw in [r#"{"code":0}"#, r#"{"errcode":"0"}"#, r#"{"code":0,"StatusCode":0}"#] {
                assert_eq!(route.receipt(StatusCode::OK, raw.as_bytes()).ok(), Some(200));
            }
        }
    }

    notification_receipts_keep_retry_and_provider_semantics {
        let route = Delivery::Wecom { url: String::new() };
        let receipt = |status| route.receipt(status, br#"{"errcode":42,"errmsg":"secret-token-leak"}"#).err().unwrap();
        let biz = receipt(StatusCode::OK);
        assert!(!biz.retryable);
        assert!(!biz.detail.contains("secret-token-leak"));
        let denied = receipt(StatusCode::FORBIDDEN);
        assert!(!denied.retryable);
        assert!(!denied.detail.contains("secret-token-leak"));
        assert!(receipt(StatusCode::TOO_MANY_REQUESTS).retryable);
        assert!(receipt(StatusCode::BAD_GATEWAY).retryable);
        // Truncated or non-JSON provider receipt must fail as non-retryable anomaly, never Ok
        let malformed = route.receipt(StatusCode::OK, br#"{"errcode":"#).err().unwrap();
        assert!(!malformed.retryable);
        assert!(malformed.detail.contains("receipt anomaly"));
        // Valid multi-chunk JSON assembled in full passes when errcode == 0
        let mut assembled = Vec::new();
        assembled.extend_from_slice(br#"{"errco"#);
        assembled.extend_from_slice(br#"de":0,"errmsg":"ok"}"#);
        assert_eq!(route.receipt(StatusCode::OK, &assembled).ok(), Some(200));
        // Generic webhook stays purely HTTP-status-driven even on non-JSON body
        let hook = Delivery::Webhook { url: String::new(), headers: String::new(), body: String::new() };
        assert_eq!(hook.receipt(StatusCode::OK, b"plain ok").ok(), Some(200));
        assert_eq!(event("service_ok").bucket, "service");
        assert_eq!(event("service_ok").palette, GREEN);
        assert_eq!(event("unlisted").name, "retry");
    }
});

fn check_receipt(body: &[u8], code: u16) -> Result<(), SendErr> {
    // Deserialize known fields directly so duplicate codes cannot silently
    // overwrite a rejection. Missing and explicitly null are different.
    #[derive(serde::Deserialize)]
    struct Receipt {
        #[serde(default, deserialize_with = "read_code")]
        code: Option<i64>,
        #[serde(default, deserialize_with = "read_code")]
        errcode: Option<i64>,
        #[serde(default, deserialize_with = "read_code", rename = "StatusCode")]
        status: Option<i64>,
    }
    fn read_code<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<i64>, D::Error> {
        let value = <Value as serde::Deserialize>::deserialize(de)?;
        let number = value.as_i64().or_else(|| {
            let s = value.as_str()?;
            s.parse::<i64>().ok().filter(|n| n.to_string() == s)
        });
        number.map(Some).ok_or_else(|| serde::de::Error::custom("invalid receipt code"))
    }
    if body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(receipt_anomaly(code, "non-object json payload"));
    }
    let receipt: Receipt = serde_json::from_slice(body)
        .map_err(|_| receipt_anomaly(code, "invalid json receipt"))?;
    let mut results = [receipt.code, receipt.errcode, receipt.status].into_iter().flatten().peekable();
    if results.peek().is_none() {
        return Err(receipt_anomaly(code, "missing receipt code"));
    }
    let Some(error) = results.find(|&n| n != 0) else { return Ok(()) };
    Err(SendErr {
        retryable: false,
        http_code: i64::from(code),
        shown: format!("机器人接口返回错误码 {error}，请检查 Webhook 地址或加签密钥"),
        detail: format!("provider business error code={error}"),
    })
}

fn log_attempt(app: &App, target: &Target, note: &Note, outcome: &Result<u16, SendErr>) {
    let (status, http_code, error_msg) = match outcome {
        Ok(c) => ("ok", i64::from(*c), ""),
        Err(e) => ("failed", e.http_code, e.shown.as_str()),
    };
    let row = AlertLogInput {
        route_tag: &target.route_tag(app),
        event: note.event,
        node_name: &note.node,
        channel_id: target.id,
        channel_name: &target.label,
        channel_kind: target.delivery.kind(),
        title: &note.title,
        message: &note.message,
        status,
        http_code,
        error_msg,
    };
    if let Err(err) = db_blocking(|| app.db.record_delivery(&row, note.epoch)) {
        warn!("recording alert_log failed: {err:#}");
    }
}

pub fn send(app: &App, note: Note) -> bool {
    send_bound(app, note.in_epoch(app.db.restore_epoch()))
}

pub(super) fn send_bound(app: &App, note: Note) -> bool {
    if !note.current(app) { return false; }
    match app.notes.try_send(note.at(crate::unix_now())) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(dropped)) => {
            crate::api::integrations::record_notify_dropped("queue_full");
            warn!("notification queue is full; dropped {:?}", dropped.title);
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

pub(crate) fn push_transition(app: &App, mon: &crate::db::PushCheckRow) {
    if !mon.notify || !app.db.read_settings(crate::notify::AlertPolicy::notify_push) {
        return;
    }
    let name = &mon.name;
    let (event, title, body) = match mon.down_since {
        0 => (
            "push_ok",
            format!("🟢 被动心跳已恢复：{name}"),
            format!("监控项「{name}」已重新上报正常心跳。"),
        ),
        _ => {
            let streak = mon.fail_streak;
            let problem = match mon.last_msg.as_str() {
                "" => format!("监控项「{name}」连续 {streak} 次报告执行失败。"),
                msg => format!("监控项「{name}」连续 {streak} 次报告异常：{msg}"),
            };
            ("push", format!("🔴 被动心跳上报异常：{name}"), problem)
        }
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
    let alert = Note::compose(event, title, message).for_node(node, group.trim());
    send(app, alert);
}

pub fn signed_in(app: &App, method: &str, ip: IpAddr) {
    if app.db.read_settings(AlertPolicy::notify_login) {
        emit(app, "login", "", "", "🔑 面板登录".into(), format!("{method} · 来自 {ip}"));
    }
}

async fn deliver_one(hub: Shared, target: Target, note: Arc<Note>, _work: tokio::sync::SemaphorePermit<'static>) {
    deliver_attempts(&hub, &target, &note, || send_to_target(&hub, &target, &note)).await;
}

async fn deliver_attempts<F: std::future::Future<Output = Result<u16, SendErr>>>(
    hub: &App, target: &Target, note: &Note, mut send: impl FnMut() -> F,
) {
    static HTTP_SLOTS: Semaphore = Semaphore::const_new(16);
    for attempt in 1..=MAX_ATTEMPTS {
        let Ok(slot) = HTTP_SLOTS.acquire().await else { return };
        if !note.current(hub) { return; }
        let selected = db_blocking(|| super::channels::still_selected(hub, target, note));
        if !note.current(hub) { return; }
        let result = if selected {
            send().await
        } else {
            Err(SendErr {
                retryable: false,
                http_code: 0,
                detail: "delivery configuration changed or unavailable".into(),
                shown: "无法确认原通道配置及订阅范围仍然有效，已停止自动投递".into(),
            })
        };
        drop(slot);
        if !note.current(hub) { return; }
        if let Err(error) = &result {
            if error.retryable && attempt < MAX_ATTEMPTS {
                debug!("{} alert {:?}, attempt {attempt}: {}", target.label, note.title, error.detail);
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }
            warn!("{} alert {:?} not delivered: {}", target.label, note.title, error.detail);
        }
        log_attempt(hub, target, note, &result);
        return;
    }
}

scenarios!(@group paused {
    waiting_incident_skips_retracted_and_superseded_notices {
        let app = App::isolated();
        let subscriber = app.db.create_status_subscriber_from_client("", None, "webhook",
            "https://example.invalid/status", "192.0.2.2".parse()?)?;
        for retract in [true, false] {
            let mut event = crate::db::IncidentInput { title: "Outage".into(), ..Default::default() };
            let published = app.db.save_incident(None, &event)?.unwrap();
            let slots = Semaphore::new(0);
            let mut sent = 0;
            let pending = dispatch_incident_request(&app, &published, subscriber, &slots, async { sent += 1; });
            let edit = async {
                let replacement = if retract {
                    app.db.delete_incident(published.id, None).unwrap();
                    None
                } else {
                    event.title = "Recovered".into();
                    app.db.save_incident(Some(published.id), &event).unwrap()
                };
                slots.add_permits(1);
                replacement
            };
            let (_, replacement) = tokio::join!(biased; pending, edit);
            assert_eq!(sent, 0);
            if let Some(fresh) = replacement {
                dispatch_incident_request(&app, &fresh, subscriber, &slots, async { sent += 1; }).await;
                assert_eq!(sent, 1);
            }
        }
    }

    queued_incident_does_not_send_after_unsubscribe_and_new_subscription {
        let app = App::isolated();
        let endpoint = "https://example.invalid/notifications";
        let ip: IpAddr = "192.0.2.2".parse()?;
        let register = || app.db.create_status_subscriber_from_client("", None, "webhook", endpoint, ip);
        let original = register()?;
        let published = app.db.save_incident(None, &crate::db::IncidentInput::default())?.unwrap();
        let slots = Semaphore::new(0);
        let mut sent = 0;
        let pending = dispatch_incident_request(&app, &published, original, &slots, async { sent += 1; });
        let change = async {
            app.db.delete_status_subscriber(original, None).unwrap();
            let fresh = register().unwrap();
            slots.add_permits(1);
            fresh
        };
        let (_, fresh) = tokio::join!(biased; pending, change);
        assert_ne!(original, fresh);
        assert_eq!(sent, 0);
        let next = app.db.save_incident(Some(published.id), &crate::db::IncidentInput::default())?.unwrap();
        dispatch_incident_request(&app, &next, fresh, &slots, async { sent += 1; }).await;
        assert_eq!(sent, 1);
        app.db.bump_restore_epoch();
        dispatch_incident_request(&app, &next, fresh, &slots, async { sent += 1; }).await;
        assert_eq!(sent, 1);
    }

    queued_alert_cannot_be_routed_to_channels_of_a_restored_database {
        let mut app = App::isolated();
        let (tx, mut inbox) = mpsc::channel(2);
        app.notes = tx;
        assert!(send(&app, Note::test("before restore".into())));
        app.db.bump_restore_epoch();
        app.db.set("notify_webhook_url", "https://example.invalid/new")?;
        assert!(send(&app, Note::test("after restore".into())));
        for expected in [0, 1] {
            let note = Arc::new(inbox.try_recv()?);
            assert_eq!(super::channels::deliveries(&app, &note).len(), expected);
        }
    }

    late_receipt_cannot_create_history_in_a_replacement_database {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/one")?;
        let target = legacy_targets(&app).pop().unwrap();
        let old = Note::test("old".into());
        let epoch = app.db.bump_restore_epoch();
        log_attempt(&app, &target, &old, &Ok(200));
        assert!(app.db.alert_logs(1)?.is_empty());
        log_attempt(&app, &target, &Note::test("new".into()).in_epoch(epoch), &Ok(200));
        assert_eq!(app.db.alert_logs(1)?[0].id, 1);
    }

    automatic_retry_and_delayed_receipts_do_not_cross_restore {
        for retry in [true, false] {
            let app = App::isolated();
            app.db.set("notify_webhook_url", "https://example.invalid/old")?;
            let target = legacy_targets(&app).pop().unwrap();
            let note = Note::test("old".into());
            let mut calls = 0;
            deliver_attempts(&app, &target, &note, || {
                calls += 1;
                app.db.bump_restore_epoch();
                std::future::ready(if retry {
                    Err(SendErr { retryable: true, http_code: 503, detail: "busy".into(), shown: "busy".into() })
                } else { Ok(200) })
            }).await;
            assert_eq!(calls, 1);
            assert!(app.db.alert_logs(500)?.is_empty(), "stored old receipt, retry={retry}");
        }
    }

    clear_is_bounded_to_visible_records_of_an_oversized_restored_log {
        let app = App::isolated();
        app.db.execute_for_test("WITH RECURSIVE seed(n) AS
            (VALUES(1) UNION ALL SELECT n+1 FROM seed WHERE n < 503)
            INSERT INTO alert_log(id, created_at, event) SELECT n*3, n, 'old' FROM seed");
        let shown = app.db.alert_logs(500)?;
        assert_eq!(shown.len(), 500);
        purge_history(&app, shown.last().unwrap().id, shown[0].id, &log_revision(&app)).unwrap();
        let remaining = app.db.alert_logs(500)?;
        assert_eq!(remaining.iter().map(|row| row.id).collect::<Vec<_>>(), [9, 6, 3]);
    }

    clearing_confirmed_history_keeps_deliveries_arriving_after_the_list {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        let target = legacy_targets(&app).pop().unwrap();
        let record = |title: &str| log_attempt(&app, &target, &Note::test(title.into()), &Ok(200));
        record("first");
        record("second");
        let through = app.db.alert_logs(500)?[0].id;
        let rev = log_revision(&app);
        record("late");
        purge_history(&app, 1, through, &rev).unwrap();
        let rows = app.db.alert_logs(500)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].message, "late");
        assert!(purge_history(&app, 1, through, &rev).is_err());
        assert!(purge_history(&app, 1, i64::MAX, &rev).is_err());
        assert!(purge_history(&app, 0, rows[0].id, &rev).is_err());
        assert_eq!(app.db.alert_logs(1)?[0].message, "late");
    }

    restored_database_invalidates_log_actions_even_when_ids_overlap {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        let target = legacy_targets(&app).pop().unwrap();
        log_attempt(&app, &target, &Note::test("fixture".into()), &Ok(200));
        let rev = log_revision(&app);
        app.db.bump_restore_epoch();
        let other_hub = log_revision(&App::isolated());
        for old in ["", &rev, &other_hub] {
            assert!(prepare_reviewed_retry(&app, 1, old).is_err());
            assert!(purge_history(&app, 1, 1, old).is_err());
        }
        let current = log_revision(&app);
        assert!(prepare_reviewed_retry(&app, 1, &current).is_ok());
        purge_history(&app, 1, 1, &current).unwrap();
        assert!(app.db.alert_logs(1)?.is_empty());
    }

    concurrent_manual_retries_share_one_slot_per_hub_and_log_entry {
        let app = App::isolated();
        let other = App::isolated();
        for hub in [&app, &other] {
            hub.db.set("notify_webhook_url", "https://example.invalid/a")?;
            let target = legacy_targets(hub).pop().unwrap();
            for title in ["first", "second"] {
                log_attempt(hub, &target, &Note::test(title.into()), &Ok(200));
            }
        }
        let in_flight = prepare_retry(&app, 1).unwrap();
        assert!(prepare_retry(&app, 2).is_ok());
        assert!(prepare_retry(&other, 1).is_ok());
        for _ in 0..32 {
            let duplicate = prepare_retry(&app, 1);
            assert_eq!(duplicate.err().map(|e| e.status()), Some(StatusCode::CONFLICT));
        }
        drop(in_flight);
        assert!(prepare_retry(&app, 1).is_ok());
        app.db.set("notify_webhook_url", "")?;
        assert!(prepare_retry(&app, 1).is_err());
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        assert!(prepare_retry(&app, 1).is_ok());
    }

    stale_retry_after_clear_cannot_select_an_unrelated_new_log {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        let target = legacy_targets(&app).pop().unwrap();
        log_attempt(&app, &target, &Note::test("first".into()), &Ok(200));
        let original = app.db.alert_logs(1)?[0].id;
        purge_history(&app, original, original, &log_revision(&app)).unwrap();
        log_attempt(&app, &target, &Note::test("second".into()), &Ok(200));
        assert!(prepare_retry(&app, original).is_err());
        assert!(app.db.alert_logs(1)?[0].id > original);
    }

    logged_delivery_cannot_be_replayed_to_a_new_recipient_or_scope {
        for change in ["address", "headers", "groups", "same scope", "rename", "template"] {
            let app = App::isolated();
            let mut input = crate::db::NotifyChannelInput {
                name: "team".into(), kind: "webhook".into(), target: "https://example.invalid/team".into(),
                secret: "X-Team: east".into(), groups: "east,west".into(), enabled: true, ..Default::default()
            };
            let id = app.db.create_notify_channel(&input)?;
            let note = Note::compose("offline", "outage", "old".into()).for_node("node", "east");
            let target = resolve_targets(&app, &note).pop().unwrap();
            match change {
                "address" => input.target = "https://example.invalid/new".into(),
                "headers" => input.secret = "X-Team: west".into(),
                "groups" => input.groups = "west".into(),
                "same scope" => input.groups = " WEST,east,West ".into(),
                "rename" => input.name = "display only".into(),
                "template" => app.db.set("notify_webhook_body", "{}")?,
                _ => unreachable!(),
            }
            app.db.update_notify_channel(id, &input)?;
            // A delayed result must bind to the target used when sending.
            log_attempt(&app, &target, &note, &Ok(200));
            let row = &app.db.alert_logs(1)?[0];
            let json = serde_json::to_string(row)?;
            assert!(!json.contains("example.invalid") && !json.contains("X-Team"));
            assert_eq!(serde_json::to_value(row)?["route_recorded"], true);
            assert!(!json.contains(&row.route_tag) && !json.contains("route_tag"));
            let allowed = matches!(change, "same scope" | "rename");
            assert_eq!(prepare_retry(&app, row.id).is_ok(), allowed, "{change}");
        }
    }

    logged_default_channel_cannot_be_retargeted {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        let target = legacy_targets(&app).pop().unwrap();
        log_attempt(&app, &target, &Note::test("fixture".into()), &Ok(200));
        let row = &app.db.alert_logs(1)?[0];
        assert!(prepare_retry(&app, row.id).is_ok());
        app.db.set("notify_webhook_url", "https://example.invalid/b")?;
        assert!(prepare_retry(&app, row.id).is_err());
    }

    logs_without_original_route_remain_readable_but_cannot_be_replayed {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        app.db.execute_for_test("INSERT INTO alert_log(created_at,event,channel_kind,message)
            VALUES (1,'offline','webhook','old')");
        let row = &app.db.alert_logs(1)?[0];
        assert_eq!(row.message, "old");
        assert!(prepare_retry(&app, row.id).is_err());
    }

    automatic_retry_stops_when_its_channel_or_scope_was_replaced {
        for change in ["disabled", "deleted", "groups", "events", "address", "unchanged", "same groups"] {
            let app = App::isolated();
            let mut input = crate::db::NotifyChannelInput {
                name: "team".into(), kind: "webhook".into(), target: "https://example.invalid/a".into(),
                groups: "east,west".into(), enabled: true, ..Default::default()
            };
            let id = app.db.create_notify_channel(&input)?;
            let note = Note::compose("offline", "outage", "old".into()).for_node("node", "east");
            let target = resolve_targets(&app, &note).pop().unwrap();
            let mut attempts = 0;
            deliver_attempts(&app, &target, &note, || {
                attempts += 1;
                if attempts == 1 {
                    match change {
                        "disabled" => input.enabled = false,
                        "deleted" => assert!(app.db.delete_notify_channel(id).unwrap()),
                        "groups" => input.groups = "east".into(),
                        "same groups" => input.groups = "West, East, east".into(),
                        "events" => input.events = "traffic".into(),
                        "address" => input.target = "https://example.invalid/b".into(),
                        _ => {}
                    }
                    if change != "deleted" { app.db.update_notify_channel(id, &input).unwrap(); }
                    return std::future::ready(Err(SendErr {
                        retryable: true, http_code: 503, detail: "busy".into(), shown: "busy".into(),
                    }));
                }
                std::future::ready(Ok(200))
            }).await;
            let same = matches!(change, "unchanged" | "same groups");
            assert_eq!(attempts, if same { 2 } else { 1 }, "{change}");
            let rows = app.db.alert_logs(10)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].status, if same { "ok" } else { "failed" });
        }
    }

    queued_legacy_target_is_rechecked_before_first_network_attempt {
        let app = App::isolated();
        app.db.set("notify_webhook_url", "https://example.invalid/a")?;
        let target = legacy_targets(&app).pop().unwrap();
        app.db.set("notify_webhook_url", "")?;
        let mut attempts = 0;
        deliver_attempts(&app, &target, &Note::default(), || {
            attempts += 1;
            std::future::ready(Ok(200))
        }).await;
        assert_eq!(attempts, 0);
        assert_eq!(app.db.alert_logs(10)?[0].status, "failed");
    }
});

pub(crate) async fn deliver(app: Shared, mut inbox: mpsc::Receiver<Note>) {
    static WORK_SLOTS: Semaphore = Semaphore::const_new(64);

    // Web Push is the unrestricted admin view. Group-scoped channels get
    // their own summaries, including for dropped-delivery log entries.
    let (push_tx, mut queue) = mpsc::channel::<(String, Arc<Note>)>(QUEUE);
    let push_hub = app.clone();
    tokio::spawn(async move {
        while let Some((title, event)) = queue.recv().await {
            if !event.current(&push_hub) { continue; }
            let _ = crate::webpush::broadcast_scope(&push_hub, event.epoch, "admin", &title, &event.message, "/admin").await;
        }
    });

    while let Some(note) = inbox.recv().await.map(Arc::new) {
        if !note.current(&app) { continue; }
        let push_heading = format!("[{}] {}", site_title(&app), note.title);
        if push_tx.try_send((push_heading, Arc::clone(&note))).is_err() {
            crate::api::integrations::record_notify_dropped("webpush_full");
            warn!("Web Push queue is full; dropped an administrator notification");
        }
        for (target, note) in super::channels::deliveries(&app, &note) {
            let Ok(permit) = WORK_SLOTS.try_acquire() else {
                crate::api::integrations::record_notify_dropped("concurrency_limit");
                warn!("{} alert {:?} dropped: delivery concurrency limit reached", target.label, note.title);
                let err = Err(SendErr {
                    retryable: false,
                    http_code: 0,
                    detail: "delivery concurrency limit reached".into(),
                    shown: "告警并发队列已满，已丢弃（可在告警日志中手动重试）".into(),
                });
                log_attempt(&app, &target, &note, &err);
                continue;
            };
            tokio::spawn(deliver_one(app.clone(), target, note, permit));
        }
    }
}

async fn dispatch_incident_request(
    hub: &App, publication: &crate::db::PublishedIncident, id: i64, slots: &Semaphore, send: impl std::future::Future,
) {
    let Ok(_permit) = slots.acquire().await else { return };
    let epoch = publication.epoch;
    match db_blocking(|| -> anyhow::Result<bool> {
        Ok(hub.db.incident_webhook_active(id, epoch)? && publication.current(&hub.db)?)
    }) {
        Ok(true) => {}
        Ok(false) => return,
        Err(err) => {
            warn!("checking incident subscriber {id} failed: {err:#}");
            return;
        }
    }
    if hub.db.restore_epoch() != epoch { return; }
    let _ = tokio::time::timeout(Duration::from_secs(10), send).await;
}

pub fn fanout_incident(app: Shared, publication: Arc<crate::db::PublishedIncident>, event: crate::db::IncidentInput) {
    const MAX_CONCURRENT: usize = 16;
    static FANOUT_HTTP: Semaphore = Semaphore::const_new(MAX_CONCURRENT);

    tokio::spawn(async move {
        let epoch = publication.epoch;
        if epoch != app.db.restore_epoch() { return; }
        let crate::db::IncidentInput { page_slug, title, status, severity, body, .. } = event;
        if let (Ok(subs), Ok(client)) = (publication.webhooks(&app.db, &page_slug), crate::egress::public_client()) {
            let payload = Bytes::from(json!({
                "event": "incident",
                "page_slug": page_slug,
                "title": title,
                "status": status,
                "severity": severity,
                "body": body,
                "ts": crate::unix_now(),
            }).to_string());
            let urls = subs
                .into_iter()
                .filter_map(|s| crate::egress::public_https_url(&s.target).map(|url| (s.id, url)))
                .take(crate::db::Db::MAX_STATUS_SUBSCRIBERS_GLOBAL as usize);
            let mut tasks = tokio::task::JoinSet::new();
            for (id, url) in urls {
                if tasks.len() == MAX_CONCURRENT {
                    tasks.join_next().await;
                }
                if app.db.restore_epoch() != epoch { return; }
                let req = client.post(url).header(CONTENT_TYPE, "application/json").body(payload.clone());
                let hub = app.clone();
                let publication = publication.clone();
                tasks.spawn(async move {
                    dispatch_incident_request(&hub, &publication, id, &FANOUT_HTTP, req.send()).await;
                });
            }
            while tasks.join_next().await.is_some() {}
        }
        if !page_slug.is_empty() {
            let link = format!("/s/{page_slug}");
            let text = if body.is_empty() { &title } else { &body };
            let summary = format!("[{status}] {text}");
            if let Ok(devices) = publication.devices(&app.db, &page_slug) {
                crate::webpush::broadcast_to(&app, epoch, devices, &title, &summary, &link, Some(publication)).await;
            }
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
        if !note.current(app) {
            return answer(StatusCode::CONFLICT, "数据库已恢复，请重新核对投递结果");
        }
        let res = send_to_target(app, t, note).await;
        log_attempt(app, t, note, &res);
        if !note.current(app) {
            return answer(StatusCode::CONFLICT, "投递期间数据库已恢复，请核对接收方，避免重复发送");
        }
        if let Err(e) = res {
            warn!("{} direct alert failed: {}", t.label, e.detail);
            errs.push(format!("{}：{}", t.label, e.shown));
        }
    }
    match errs.len() {
        0 => success(),
        _ => answer(StatusCode::BAD_GATEWAY, errs.join("；")),
    }
}

const NO_TARGETS: &str = "还没有配置通知渠道";

pub async fn test(Admin(app): Admin) -> Response {
    let note = Note::test("收到这条说明通知渠道可用".into()).in_epoch(app.db.restore_epoch());
    let targets = resolve_targets(&app, &note);
    send_direct_batch(&app, &targets, &note, NO_TARGETS, || {
        Json(json!({ "sent": targets.iter().map(|target| &target.label).collect::<Vec<_>>() })).into_response()
    }).await
}

pub async fn test_channel((Admin(app), Path(id)): AdminPath) -> ApiResult {
    let epoch = app.db.restore_epoch();
    let row = reply::required(app.db.notify_channel(id), StatusCode::NOT_FOUND, "通知通道不存在")?;
    let target = build_target(&app, &row)
        .ok_or_else(|| answer(StatusCode::BAD_REQUEST, "该通知通道配置不完整"))?;
    let note = Note::test(format!("通道「{}」连接正常", row.name)).in_epoch(epoch);
    Ok(send_direct_batch(&app, &[target], &note, NO_TARGETS, || {
        Json(json!({ "ok": true, "sent": [row.name] })).into_response()
    }).await)
}

pub async fn digest_test(Admin(app): Admin) -> ApiResult {
    let epoch = app.db.restore_epoch();
    let mut note = db_blocking(|| build_fleet_digest(&app, Utc::now())).map_err(fail)?.in_epoch(epoch);
    let mut targets = resolve_targets(&app, &note);
    if targets.is_empty() {
        let event = std::mem::replace(&mut note.event, "test");
        targets = resolve_targets(&app, &note);
        note.event = event;
    }
    Ok(send_direct_batch(&app, &targets, &note, NO_TARGETS, reply::ok).await)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct LogAction {
    revision: String,
    oldest: i64,
    through: i64,
}

pub async fn list_logs(Admin(app): Admin) -> ApiResult {
    let revision = log_revision(&app);
    let logs = db_blocking(|| app.db.alert_logs(500)).map_err(fail)?;
    if revision != log_revision(&app) {
        return Err(stale_history());
    }
    Ok(Json(json!({ "logs": logs, "revision": revision })).into_response())
}

fn log_revision(app: &App) -> String {
    format!("{:016x}-{}", app.alert_log_instance, app.db.restore_epoch())
}

fn stale_history() -> Response {
    answer(StatusCode::CONFLICT, "告警日志已变化，请刷新后重新确认")
}

fn purge_history(app: &App, oldest: i64, through: i64, revision: &str) -> ApiResult<()> {
    let epoch = app.db.restore_epoch();
    if revision != log_revision(app)
        || !db_blocking(|| app.db.clear_alert_logs_in(oldest, through, epoch)).map_err(fail)? {
        return Err(stale_history());
    }
    Ok(())
}

fn prepare_reviewed_retry<'a>(app: &'a App, id: i64, revision: &str) -> ApiResult<(RetryLease<'a>, Target, Note)> {
    if revision != log_revision(app) { return Err(stale_history()) }
    let job = prepare_retry(app, id)?;
    if revision != log_revision(app) { return Err(stale_history()) }
    Ok(job)
}

pub async fn clear_logs(Admin(app): Admin, Query(action): Query<LogAction>) -> ApiResult {
    purge_history(&app, action.oldest, action.through, &action.revision)?;
    Ok(reply::ok())
}

pub async fn retry_log((Admin(app), Path(id)): AdminPath, Query(action): Query<LogAction>) -> ApiResult {
    // A disconnected HTTP client must not release the log entry while the
    // provider may still be accepting the request. Finish recording the result.
    tokio::spawn(async move {
        let (_lease, target, note) = prepare_reviewed_retry(&app, id, &action.revision)?;
        Ok(send_direct_batch(&app, &[target], &note, "没有找到可重试的通知渠道", reply::ok).await)
    }).await.map_err(fail)?
}

struct RetryLease<'a>(&'a App, i64);

impl Drop for RetryLease<'_> {
    fn drop(&mut self) {
        crate::db::lock(&self.0.active_alert_retries).remove(&self.1);
    }
}

fn prepare_retry(app: &App, id: i64) -> ApiResult<(RetryLease<'_>, Target, Note)> {
    if !crate::db::lock(&app.active_alert_retries).insert(id) {
        return Err(answer(StatusCode::CONFLICT, "此条告警正在重试，请等待投递结果"));
    }
    let lease = RetryLease(app, id);
    let epoch = app.db.restore_epoch();
    let logged = db_blocking(|| app.db.alert_log(id));
    let row = reply::required(logged, StatusCode::NOT_FOUND, "告警记录不存在")?;
    if row.route_tag.is_empty() {
        return Err(answer(StatusCode::CONFLICT, "旧日志缺少原投递配置记录，无法核实接收方，已停止重试"));
    }
    let mut note = Note::compose(event(&row.event).name, row.title, row.message).at(crate::unix_now()).in_epoch(epoch);
    note.node = row.node_name;
    let target = retry_target(app, row.channel_id, &row.channel_kind, &note)?;
    if target.route_tag(app) != row.route_tag {
        return Err(answer(StatusCode::CONFLICT, "原通道的投递配置或分组已改变，已停止重试"));
    }
    Ok((lease, target, note))
}

// A retry reuses one already scoped log body. Never re-route it through
// the current fan-out list, which could include unrelated recipients.
pub(super) fn retry_target(app: &App, id: i64, kind: &str, note: &Note) -> ApiResult<Target> {
    let target = if id > 0 {
        let original = db_blocking(|| app.db.notify_channel(id));
        let channel = reply::required(original, StatusCode::BAD_REQUEST, "原通知通道已被删除")?;
        if channel.kind != kind || !super::channels::accepts_event(&channel, note) {
            return Err(answer(StatusCode::BAD_REQUEST, "原通知通道已停用、类型已改变或不再接收该事件"));
        }
        build_target(app, &channel)
    } else if id == 0 {
        legacy_targets(app).into_iter().find(|t| t.delivery.kind() == kind)
    } else {
        None
    };
    target.ok_or_else(|| answer(StatusCode::BAD_REQUEST, "原通知通道已移除或配置不完整"))
}
