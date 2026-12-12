//! Data models, patch payloads, and SQLite row mappers for the Hub storage layer.

use std::collections::HashSet;

use rusqlite::Row;
use serde::{Deserialize, Serialize};

use crate::crypto::Keyring;

/// Outcome of an anonymous agent self-registration request.
pub enum Registration {
    Closed,
    WrongKey,
    Full,
    Created,
}

/// 30-day uptime percentage (`0.0..=100.0`) and 30 daily health bars (`0..=100`, or `255` pre-creation).
pub type NodeSla = (Option<f64>, Option<[u8; 30]>);

/// Chart query window boundaries and resolution tier.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub since: i64,
    pub step: i64,
    pub hourly: bool,
}

#[cfg(test)]
impl Span {
    pub fn minutes(since: i64, step: i64) -> Self {
        Self { since, step, hourly: false }
    }
}

fn default_true() -> bool { true }
fn default_usd() -> String { "USD".to_owned() }
fn default_monthly() -> String { "monthly".to_owned() }
fn default_sum() -> String { "sum".to_owned() }
fn default_reset_day() -> u32 { 1 }
fn default_binary_base() -> u32 { 1024 }
fn default_tcp_kind() -> String { "tcp".to_owned() }

fn decode_optional_expiry<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

/// Stored configuration, billing metadata, and last reported host facts of one managed server.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Node {
    #[serde(default)] pub id: i64,
    pub name: String,
    #[serde(default = "default_true")] pub public: bool,
    #[serde(default)] pub sort: i64,
    #[serde(default)] pub price: f64,
    #[serde(default = "default_usd")] pub currency: String,
    #[serde(default = "default_monthly")] pub billing_cycle: String,
    #[serde(default)] pub expires_at: Option<String>,
    #[serde(default)] pub remark: String,
    #[serde(default)] pub public_remark: String,
    #[serde(default)] pub traffic_limit: i64,
    #[serde(default = "default_binary_base")] pub traffic_base: u32,
    #[serde(default = "default_sum")] pub traffic_mode: String,
    #[serde(default = "default_reset_day")] pub traffic_reset_day: u32,
    #[serde(default)] pub traffic_reset_time: u32,
    #[serde(default)] pub billing_timezone: String,
    #[serde(default)] pub hostname: String,
    #[serde(default)] pub os: String,
    #[serde(default)] pub kernel: String,
    #[serde(default)] pub arch: String,
    #[serde(default)] pub virt: String,
    #[serde(default)] pub cpu_name: String,
    #[serde(default)] pub cpu_cores: i64,
    #[serde(default)] pub mem_total: i64,
    #[serde(default)] pub swap_total: i64,
    #[serde(default)] pub disk_total: i64,
    #[serde(default)] pub agent_version: String,
    #[serde(default)] pub ip: String,
    #[serde(default)] pub ip_other: String,
    #[serde(default)] pub ipv4: String,
    #[serde(default)] pub ipv6: String,
    #[serde(default)] pub country: String,
    #[serde(default)] pub country_pin: String,
    #[serde(default)] pub ip_rir_country: String,
    #[serde(default)] pub group: String,
    #[serde(default)] pub ipv4_pin: String,
    #[serde(default)] pub ipv6_pin: String,
    #[serde(default)] pub last_seen: i64,
    #[serde(default)] pub notify: bool,
    #[serde(default)] pub down_since: i64,
    #[serde(default)] pub token: String,
    #[serde(default)] pub mute_until: i64,
    #[serde(default)] pub watch_targets: String,
    #[serde(default)] pub probe_extra: i64,
    #[serde(default, skip_deserializing)] pub rbl_hits: String,
    #[serde(default, skip_deserializing)] pub rbl_checked_at: i64,
}

/// Partial update applied to one or more nodes. Omitted fields remain intact; explicit `null` clears `expires_at`.
#[derive(Deserialize, Default)]
pub struct NodePatch {
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub public: Option<bool>,
    #[serde(default)] pub price: Option<f64>,
    #[serde(default)] pub currency: Option<String>,
    #[serde(default)] pub billing_cycle: Option<String>,
    #[serde(default, deserialize_with = "decode_optional_expiry")] pub expires_at: Option<Option<String>>,
    #[serde(default)] pub remark: Option<String>,
    #[serde(default)] pub public_remark: Option<String>,
    #[serde(default)] pub traffic_limit: Option<i64>,
    #[serde(default)] pub traffic_base: Option<u32>,
    #[serde(default)] pub traffic_mode: Option<String>,
    #[serde(default)] pub traffic_reset_day: Option<u32>,
    #[serde(default)] pub traffic_reset_time: Option<u32>,
    #[serde(default)] pub billing_timezone: Option<String>,
    #[serde(default)] pub notify: Option<bool>,
    #[serde(default)] pub country_pin: Option<String>,
    #[serde(default)] pub ipv4_pin: Option<String>,
    #[serde(default)] pub ipv6_pin: Option<String>,
    #[serde(default)] pub group: Option<String>,
    #[serde(default)] pub mute_until: Option<i64>,
    #[serde(default)] pub watch_targets: Option<String>,
    #[serde(default)] pub probe_extra: Option<i64>,
}

/// Manual counter adjustment from the admin console.
#[derive(Deserialize, Default)]
pub struct TrafficPatch {
    pub total_rx: Option<i64>,
    pub total_tx: Option<i64>,
    pub month_rx: Option<i64>,
    pub month_tx: Option<i64>,
}

/// Per-node cumulative, billing-period, and daily byte counters.
#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Traffic {
    pub total_rx: i64,
    pub total_tx: i64,
    pub month_rx: i64,
    pub month_tx: i64,
    pub month_start: String,
    pub day_rx: i64,
    pub day_tx: i64,
    #[serde(skip)]
    pub next_reset: i64,
}

impl Traffic {
    /// Returns metered billing-cycle bytes according to the node's `traffic_mode`.
    pub fn month_used(&self, traffic_mode: &str) -> i64 {
        match traffic_mode {
            "up" => self.month_tx,
            "down" => self.month_rx,
            "max" => self.month_rx.max(self.month_tx),
            _ => self.month_rx.saturating_add(self.month_tx),
        }
    }
}

/// Scheduled latency/HTTP/ICMP probe task distributed to assigned agents.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PingTask {
    #[serde(default)] pub id: i64,
    pub name: String,
    pub target: String,
    #[serde(default)] pub interval: i64,
    #[serde(default)] pub nodes: Vec<i64>,
    #[serde(default)] pub auto_join: bool,
    #[serde(default = "default_tcp_kind")] pub kind: String,
    #[serde(default)] pub expect_code: i64,
    #[serde(default)] pub expect_keyword: String,
    #[serde(default, skip_deserializing)] pub last_cert_days: Option<i64>,
    #[serde(default, skip_deserializing)] pub last_status: Option<i64>,
    #[serde(default, skip_deserializing)] pub last_jitter: Option<i64>,
    #[serde(default)] pub card_pin: bool,
    #[serde(default)] pub chain: String,
    #[serde(default, skip_serializing)] pub base: Option<Vec<i64>>,
}

impl Default for PingTask {
    fn default() -> Self {
        Self {
            id: 0, name: String::new(), target: String::new(), interval: 0, nodes: Vec::new(),
            auto_join: false, kind: default_tcp_kind(), expect_code: 0, expect_keyword: String::new(),
            last_cert_days: None, last_status: None, last_jitter: None,
            card_pin: false, chain: String::new(), base: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NotifyChannelRow {
    pub id: i64, pub name: String, pub kind: String, pub target: String, pub secret: String,
    pub groups: String, pub events: String, pub enabled: bool, pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct NotifyChannelInput {
    pub name: String, pub kind: String, pub target: String, pub secret: String,
    pub clear_secret: bool, pub groups: String, pub events: String, pub enabled: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PasskeyInfo { pub id: i64, pub name: String, pub created_at: i64, pub last_used: i64 }

#[derive(Debug, Clone)]
pub struct PasskeyRecord { pub id: i64, pub name: String, pub alg: i64, pub public_key: Vec<u8>, pub sign_count: i64 }

#[derive(Serialize, Debug, Clone)]
pub struct AlertLogRow {
    pub id: i64, pub created_at: i64, pub event: String, pub node_name: String,
    pub channel_id: i64, pub channel_name: String, pub channel_kind: String,
    pub title: String, pub message: String, pub status: String, pub http_code: i64, pub error_msg: String,
}

pub struct AlertLogInput<'a> {
    pub event: &'a str, pub node_name: &'a str, pub channel_id: i64, pub channel_name: &'a str,
    pub channel_kind: &'a str, pub title: &'a str, pub message: &'a str, pub status: &'a str,
    pub http_code: i64, pub error_msg: &'a str,
}

#[derive(Serialize, Debug, Clone)]
pub struct StatusPageRow {
    pub id: i64, pub slug: String, pub title: String, pub subtitle: String, pub logo_url: String,
    pub groups: String, pub node_ids: Vec<i64>, pub show_hardware: bool, pub show_matrix: bool,
    pub custom_domain: String, pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct StatusPageInput {
    pub slug: String, pub title: String, pub subtitle: String, pub logo_url: String,
    pub groups: Option<String>, pub node_ids: Option<Vec<i64>>, pub show_hardware: bool, pub show_matrix: bool,
    pub custom_domain: String,
}

/// Public incident record (fields sorted alphabetically to keep serialized JSON canonical).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct IncidentRow {
    pub body: String, pub created_at: i64, pub id: i64, pub message: String,
    pub node_ids: Vec<i64>, pub page_slug: String, pub resolved_at: Option<i64>,
    pub severity: String, pub status: String, pub title: String, pub updated_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct IncidentInput {
    pub title: String, pub body: String, pub severity: String, pub status: String,
    pub page_slug: String, pub node_ids: Option<Vec<i64>>,
}

#[derive(Serialize, Debug, Clone)]
pub struct ApiKeyInfo { pub id: i64, pub name: String, pub prefix: String, pub scopes: String, pub created_at: i64, pub last_used_at: i64 }

#[derive(Serialize, Debug, Clone)]
pub struct CreatedApiKey { pub id: i64, pub name: String, pub prefix: String, pub scopes: String, pub key: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta { pub expires_at: i64, pub user_id: i64, pub username: String, pub role: String, pub allowed_groups: String }

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PanelUserRow { pub id: i64, pub username: String, pub role: String, pub allowed_groups: String, pub created_at: i64, pub last_login_at: i64 }

#[derive(Debug, Clone)]
pub struct PanelUserRecord { pub id: i64, pub username: String, pub password_hash: String, pub role: String, pub allowed_groups: String }

#[derive(Debug, Clone, Default)]
pub struct PanelUserInput { pub username: String, pub password_hash: Option<String>, pub role: String, pub allowed_groups: String }

#[derive(Serialize, Debug, Clone)]
pub struct DomainWatchRow {
    pub id: i64, pub name: String, pub domain: String, pub port: u16, pub expect_dns: String,
    pub interval_secs: i64, pub domain_days: Option<i64>, pub cert_days: Option<i64>,
    pub chain_ok: Option<bool>, pub dns_ok: Option<bool>, pub resolved_ips: String,
    pub last_error: String, pub last_check_at: i64, pub alert_days: i64, pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct DomainWatchInput { pub name: String, pub domain: String, pub port: u16, pub expect_dns: String, pub interval_secs: i64, pub alert_days: i64 }

#[derive(Debug, Clone, Default)]
pub struct DomainWatchCheckResult {
    pub domain_days: Option<i64>, pub cert_days: Option<i64>, pub chain_ok: bool, pub dns_ok: bool,
    pub resolved_ips: String, pub last_error: String, pub checked_at: i64,
}

#[derive(Serialize, Debug, Clone)]
pub struct PushMonitorRow {
    pub id: i64, pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")] pub token: String,
    #[serde(skip_serializing_if = "String::is_empty")] pub push_url: String,
    pub group_name: String, pub interval_secs: i64, pub grace_secs: i64, pub last_push_at: i64,
    pub last_status: String, pub last_ping_ms: Option<i64>, pub last_msg: String, pub down_since: i64,
    pub notify: bool, pub created_at: i64, pub public: bool, pub node_id: Option<i64>,
    pub chain: String, pub fail_streak: i64, pub alert_after: i64,
}

#[derive(Debug, Clone)]
pub struct PushMonitorInput {
    pub name: String, pub group_name: String, pub interval_secs: i64, pub grace_secs: i64,
    pub notify: bool, pub public: bool, pub node_id: Option<i64>, pub chain: String, pub alert_after: i64,
}

impl Default for PushMonitorInput {
    fn default() -> Self {
        Self { name: String::new(), group_name: String::new(), interval_secs: 300, grace_secs: 60, notify: true, public: false, node_id: None, chain: String::new(), alert_after: 3 }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct StatusSubscriberRow {
    pub id: i64, pub page_slug: String, pub kind: String,
    #[serde(skip_serializing)] pub target: String,
    pub target_mask: String, pub created_at: i64,
}

#[derive(Serialize, Debug, Clone)]
pub struct DdnsRuleRow {
    pub id: i64, pub node_id: i64, pub provider: String, pub zone_id: String, pub record_name: String,
    #[serde(skip_serializing)] pub token: String,
    pub token_set: bool, pub ip_mode: String, pub last_ip: String, pub last_sync_at: i64,
    pub last_error: String, pub enabled: bool, pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct DdnsRuleInput { pub node_id: i64, pub provider: String, pub zone_id: String, pub record_name: String, pub token: String, pub ip_mode: String, pub enabled: bool }

#[derive(Serialize, Debug, Clone)]
pub struct WebPushSubRow { pub id: i64, pub scope: String, pub endpoint: String, pub p256dh: String, pub auth: String, pub created_at: i64 }

#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeDiagSummary { pub icmp_ok: u32, pub tcp_http_total: u32, pub tcp_http_dead: u32, pub total: u32, pub dead: u32 }

/// Ordered column list matching `map_node_row` positional reads (46 columns).
pub(super) const NODE_SELECT_COLS: &str = "id, name, public, sort, price, currency, billing_cycle, expires_at, remark, \
    public_remark, traffic_limit, traffic_base, traffic_mode, traffic_reset_day, traffic_reset_time, billing_timezone, \
    hostname, os, kernel, arch, virt, cpu_name, cpu_cores, mem_total, swap_total, disk_total, agent_version, \
    ip, ip_other, ipv4, ipv6, country, country_pin, ip_rir_country, group_name, ipv4_pin, ipv6_pin, \
    last_seen, notify, down_since, token, mute_until, watch_targets, probe_extra, rbl_hits, rbl_checked_at";

/// Positional row decoder avoiding per-column name lookup overhead.
struct RowCursor<'a> {
    row: &'a Row<'a>,
    idx: usize,
}

impl<'a> RowCursor<'a> {
    fn new(row: &'a Row<'a>) -> Self {
        Self { row, idx: 0 }
    }

    fn text(&mut self) -> String {
        let i = self.idx;
        self.idx += 1;
        self.row.get::<_, String>(i).unwrap_or_default()
    }

    fn int(&mut self) -> i64 {
        let i = self.idx;
        self.idx += 1;
        self.row.get::<_, i64>(i).unwrap_or(0)
    }

    fn flag(&mut self, fallback: bool) -> bool {
        let i = self.idx;
        self.idx += 1;
        self.row.get::<_, bool>(i).unwrap_or(fallback)
    }

    fn float(&mut self) -> f64 {
        let i = self.idx;
        self.idx += 1;
        self.row.get::<_, f64>(i).unwrap_or(0.0)
    }

    fn opt_text(&mut self) -> Option<String> {
        let i = self.idx;
        self.idx += 1;
        self.row.get::<_, Option<String>>(i).unwrap_or(None)
    }
}

pub(super) fn map_node_row(row: &Row<'_>, keyring: &Keyring) -> Node {
    let mut c = RowCursor::new(row);
    let node = Node {
        id: c.int(),
        name: c.text(),
        public: c.flag(true),
        sort: c.int(),
        price: c.float(),
        currency: c.text(),
        billing_cycle: c.text(),
        expires_at: c.opt_text(),
        remark: c.text(),
        public_remark: c.text(),
        traffic_limit: c.int(),
        traffic_base: if c.int() == 1000 { 1000 } else { 1024 },
        traffic_mode: c.text(),
        traffic_reset_day: c.int() as u32,
        traffic_reset_time: c.int() as u32,
        billing_timezone: c.text(),
        hostname: c.text(),
        os: c.text(),
        kernel: c.text(),
        arch: c.text(),
        virt: c.text(),
        cpu_name: c.text(),
        cpu_cores: c.int(),
        mem_total: c.int(),
        swap_total: c.int(),
        disk_total: c.int(),
        agent_version: c.text(),
        ip: c.text(),
        ip_other: c.text(),
        ipv4: c.text(),
        ipv6: c.text(),
        country: c.text(),
        country_pin: c.text(),
        ip_rir_country: c.text(),
        group: c.text(),
        ipv4_pin: c.text(),
        ipv6_pin: c.text(),
        last_seen: c.int(),
        notify: c.int() != 0,
        down_since: c.int(),
        token: keyring.open(&c.text()),
        mute_until: c.int(),
        watch_targets: c.text(),
        probe_extra: c.int(),
        rbl_hits: c.text(),
        rbl_checked_at: c.int(),
    };
    debug_assert_eq!(c.idx, row.as_ref().column_count(), "map_node_row column count mismatch");
    node
}

pub(super) fn parse_id_csv(raw: &str) -> Vec<i64> {
    let mut seen = HashSet::new();
    raw.split(',')
        .filter_map(|seg| seg.trim().parse::<i64>().ok())
        .filter(|&id| id > 0 && seen.insert(id))
        .collect()
}

pub(super) fn format_id_csv(ids: &[i64]) -> String {
    let mut seen = HashSet::new();
    ids.iter()
        .copied()
        .filter(|&id| id > 0 && seen.insert(id))
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn mask_subscriber_target(target: &str) -> String {
    let trimmed = target.trim();
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        let host = parsed.host_str().unwrap_or("webhook");
        let path_head: String = parsed.path().chars().take(18).collect();
        return format!("{}://{}{}…••••", parsed.scheme(), host, path_head);
    }
    let head: String = trimmed.chars().take(16).collect();
    format!("{head}…••••")
}

struct StrictCursor<'a>(&'a Row<'a>, usize);

impl<'a> StrictCursor<'a> {
    fn next<T: rusqlite::types::FromSql>(&mut self) -> rusqlite::Result<T> {
        let i = self.1;
        self.1 += 1;
        self.0.get(i)
    }

    fn flag(&mut self) -> rusqlite::Result<bool> {
        Ok(self.next::<i64>()? != 0)
    }
}

pub(super) fn map_alert_log_row(row: &Row<'_>) -> rusqlite::Result<AlertLogRow> {
    let mut r = StrictCursor(row, 0);
    Ok(AlertLogRow {
        id: r.next()?, created_at: r.next()?, event: r.next()?, node_name: r.next()?,
        channel_id: r.next()?, channel_name: r.next()?, channel_kind: r.next()?,
        title: r.next()?, message: r.next()?, status: r.next()?, http_code: r.next()?,
        error_msg: r.next()?,
    })
}

pub(super) fn map_status_page_row(row: &Row<'_>) -> rusqlite::Result<StatusPageRow> {
    let mut r = StrictCursor(row, 0);
    Ok(StatusPageRow {
        id: r.next()?, slug: r.next()?, title: r.next()?, subtitle: r.next()?,
        logo_url: r.next()?, groups: r.next()?, node_ids: parse_id_csv(&r.next::<String>()?),
        show_hardware: r.flag()?, show_matrix: r.flag()?, custom_domain: r.next()?,
        created_at: r.next()?,
    })
}

pub(super) fn map_incident_row(row: &Row<'_>) -> rusqlite::Result<IncidentRow> {
    let mut r = StrictCursor(row, 0);
    let (id, title, body, severity, status, page_slug) = (r.next()?, r.next()?, r.next::<String>()?, r.next()?, r.next()?, r.next()?);
    let node_ids = parse_id_csv(&r.next::<String>()?);
    let (created_at, updated_at, resolved_raw) = (r.next()?, r.next()?, r.next::<i64>()?);
    Ok(IncidentRow {
        message: body.clone(), body, created_at, id, node_ids, page_slug,
        resolved_at: (resolved_raw > 0).then_some(resolved_raw),
        severity, status, title, updated_at,
    })
}

pub(super) fn map_domain_watch_row(row: &Row<'_>) -> rusqlite::Result<DomainWatchRow> {
    let mut r = StrictCursor(row, 0);
    Ok(DomainWatchRow {
        id: r.next()?, name: r.next()?, domain: r.next()?,
        port: r.next::<i64>()?.clamp(1, 65535) as u16,
        expect_dns: r.next()?, interval_secs: r.next()?, domain_days: r.next()?, cert_days: r.next()?,
        chain_ok: r.next::<Option<i64>>()?.map(|v| v != 0),
        dns_ok: r.next::<Option<i64>>()?.map(|v| v != 0),
        resolved_ips: r.next()?, last_error: r.next()?, last_check_at: r.next()?,
        alert_days: r.next()?, created_at: r.next()?,
    })
}

pub(super) fn map_push_monitor_row(row: &Row<'_>, keyring: &Keyring, reveal_token: bool) -> rusqlite::Result<PushMonitorRow> {
    let mut r = StrictCursor(row, 0);
    let (id, name, sealed) = (r.next()?, r.next()?, r.next::<String>()?);
    let token = if reveal_token { keyring.open(&sealed) } else { String::new() };
    let push_url = if token.is_empty() { String::new() } else { format!("/api/push/{token}") };
    Ok(PushMonitorRow {
        id, name, token, push_url,
        group_name: r.next()?, interval_secs: r.next()?, grace_secs: r.next()?,
        last_push_at: r.next()?, last_status: r.next()?, last_ping_ms: r.next()?,
        last_msg: r.next()?, down_since: r.next()?, notify: r.flag()?,
        created_at: r.next()?, public: r.flag()?, node_id: r.next()?,
        chain: r.next()?, fail_streak: r.next()?, alert_after: r.next::<i64>()?.max(1),
    })
}

pub(super) fn map_ddns_rule_row(row: &Row<'_>, keyring: &Keyring) -> rusqlite::Result<DdnsRuleRow> {
    let mut r = StrictCursor(row, 0);
    let (id, node_id, provider, zone_id, record_name, sealed) =
        (r.next()?, r.next()?, r.next()?, r.next()?, r.next()?, r.next::<String>()?);
    let token = keyring.open(&sealed);
    let token_set = !token.is_empty();
    Ok(DdnsRuleRow {
        id, node_id, provider, zone_id, record_name, token, token_set,
        ip_mode: r.next()?, last_ip: r.next()?, last_sync_at: r.next()?,
        last_error: r.next()?, enabled: r.flag()?, created_at: r.next()?,
    })
}

pub(super) fn push_sample_stats(
    samples: &[(bool, Option<i64>)],
) -> (f64, Option<f64>, Option<i64>, Option<i64>, Option<i64>) {
    let count = samples.len();
    let failed = samples.iter().filter(|(ok, _)| !*ok).count();
    let fail_rate = if count == 0 {
        0.0
    } else {
        (failed as f64 * 1000.0 / count as f64).round() / 10.0
    };
    let mut latencies: Vec<i64> = samples
        .iter()
        .filter_map(|&(ok, ms)| if ok { ms.filter(|&v| v >= 0) } else { None })
        .collect();
    if latencies.is_empty() {
        return (fail_rate, None, None, None, None);
    }
    latencies.sort_unstable();
    let total: i64 = latencies.iter().copied().fold(0i64, i64::saturating_add);
    let avg = (total as f64 * 10.0 / latencies.len() as f64).round() / 10.0;
    let p99_idx = latencies.len().saturating_mul(99).div_ceil(100).saturating_sub(1).min(latencies.len() - 1);
    (
        fail_rate,
        Some(avg),
        Some(latencies[p99_idx]),
        latencies.first().copied(),
        latencies.last().copied(),
    )
}

fn select_weighted_rank(sorted: &[(i64, u64)], target_rank: u64) -> i64 {
    let mut acc = 0u64;
    for &(value, weight) in sorted {
        acc = acc.saturating_add(weight);
        if acc >= target_rank {
            return value;
        }
    }
    sorted.last().map_or(0, |&(v, _)| v)
}

pub(super) fn weighted_median(sorted: &[(i64, u64)], total_weight: u64) -> f64 {
    if total_weight == 0 || sorted.is_empty() {
        return 0.0;
    }
    let lo = select_weighted_rank(sorted, total_weight.div_ceil(2));
    let hi = select_weighted_rank(sorted, total_weight / 2 + 1);
    ((lo + hi) as f64 * 50.0).round() / 100.0
}

pub(super) fn weighted_percentile(sorted: &[(i64, u64)], total_weight: u64, pct: u64) -> f64 {
    if total_weight == 0 || sorted.is_empty() {
        return 0.0;
    }
    let rank = total_weight.saturating_mul(pct).div_ceil(100).max(1);
    select_weighted_rank(sorted, rank) as f64
}
