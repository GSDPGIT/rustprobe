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

/// Shared input defaults for REST, GitOps and direct record creation. Node's
/// Rust Default remains deliberately private, unlike its REST public flag.
pub(crate) mod defaults {
    pub fn enabled() -> bool { true }
    pub fn currency() -> String { "USD".to_owned() }
    pub fn cycle() -> String { "monthly".to_owned() }
    pub fn mode() -> String { "sum".to_owned() }
    pub fn reset_day() -> u32 { 1 }
    pub fn base() -> u32 { 1024 }
    pub fn protocol() -> String { "tcp".to_owned() }
    pub fn push_interval() -> i64 { 300 }
    pub fn push_grace() -> i64 { 60 }
    pub fn alert_after() -> i64 { 3 }
}

fn decode_optional_expiry<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

// Generate the SELECT list and positional decoder from the JSON model. An
// explicit column name handles aliases; custom expressions consume one cell.
macro_rules! column {
    ($field:ident) => { stringify!($field) };
    ($field:ident as $sql:ident) => { stringify!($sql) };
}

// Expand the column list once for every fixed query. No SELECT formatting
// on a list refresh, and no second column order to maintain in a lookup.
macro_rules! projections {
    ($model:ident, $columns:expr, $table:ident, { $($key:ident: $tail:literal,)+ }) => {
        impl $model {
            $(pub(super) const $key: &'static str =
                concat!("SELECT ", $columns, " FROM ", stringify!($table), " ", $tail);)+
        }
    };
}

macro_rules! node_projection {
    ($cells:ident, $keys:ident; $(
        $(#[$attr:meta])* $name:ident: $ty:ty $(as $col:ident)? $(=> $read:expr)?,
    )+) => {
        /// Stored configuration, billing metadata and last reported host facts.
        #[derive(Serialize, Deserialize, Debug, Clone, Default)]
        pub struct Node {
            #[serde(default)]
            pub id: i64,
            $(
                $(#[$attr])*
                pub $name: $ty,
            )+
        }

        projections!(Node, concat!("id", $(", ", column!($name $(as $col)?)),+), node, {
            ORDERED: "ORDER BY sort, id",
            BY_ID: "WHERE id = ?1",
        });

        pub(super) fn map_node_row(row: &Row<'_>, $keys: &Keyring) -> Node {
            let mut $cells = StrictCursor(row, 0);
            let node = Node {
                id: $cells.next().unwrap_or_default(),
                $($name: node_projection!(@cell $cells $(, $read)?),)+
            };
            debug_assert_eq!($cells.1, row.as_ref().column_count());
            node
        }
    };
    (@cell $cells:ident) => { $cells.next().unwrap_or_default() };
    (@cell $cells:ident, $read:expr) => { $read };
}

// Only the fields listed here are bulk-editable. Keeping assignments beside
// their bind parameters prevents column drift when adding a setting.
macro_rules! node_changes {
    ($($(#[$attr:meta])* $field:ident: $ty:ty $(as $col:ident)? $(=> $read:expr)?,)+) => {
        #[derive(Deserialize, Default, PartialEq)]
        #[serde(default)]
        pub struct NodePatch {
            /// Omission preserves the expiry; an explicit null clears it.
            #[serde(default, deserialize_with = "decode_optional_expiry")]
            pub expires_at: Option<Option<String>>,
            $(pub $field: Option<$ty>,)+
        }

        impl NodePatch {
            pub(super) fn apply(&self, tx: &rusqlite::Transaction<'_>, ids: &[i64]) -> anyhow::Result<bool> {
                let mut statement = tx.prepare_cached(concat!(
                    "UPDATE node SET expires_at = CASE WHEN ? THEN ? ELSE expires_at END",
                    $(", ", column!($field $(as $col)?), " = COALESCE(?, ", column!($field $(as $col)?), ")"),+,
                    " WHERE id = ?"
                ))?;
                let expiry = self.expires_at.as_ref().and_then(Option::as_deref);
                for id in ids {
                    let changed = statement.execute(rusqlite::params![
                        self.expires_at.is_some(), expiry, $(self.$field,)+ id
                    ])?;
                    if changed == 0 {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    };
}

// Keep column and JSON order while deriving the bulk-edit allowlist from
// the same declarations. Expiry has its own explicit-null handling above.
macro_rules! node_layout {
    ($row:ident, $vault:ident; $(bulk { $($edit:tt)* } stored { $($other:tt)* })+) => {
        node_projection! { $row, $vault; $($($edit)* $($other)*)+ }
        node_changes! { $($($edit)*)+ }
    };
}

node_layout! {
    row, vault;
    bulk {
        name: String,
        #[serde(default = "defaults::enabled")] public: bool => row.next().unwrap_or(true),
    }
    stored {
        #[serde(default)] sort: i64,
    }
    bulk {
        #[serde(default)] price: f64,
        #[serde(default = "defaults::currency")] currency: String,
        #[serde(default = "defaults::cycle")] billing_cycle: String,
    }
    stored {
        expires_at: Option<String>,
    }
    bulk {
        #[serde(default)] remark: String,
        #[serde(default)] public_remark: String,
        #[serde(default)] traffic_limit: i64,
        #[serde(default = "defaults::base")] traffic_base: u32 => if row.next::<i64>().ok() == Some(1000) { 1000 } else { 1024 },
        #[serde(default = "defaults::mode")] traffic_mode: String,
        #[serde(default = "defaults::reset_day")] traffic_reset_day: u32 => row.next::<i64>().unwrap_or_default() as u32,
        #[serde(default)] traffic_reset_time: u32 => row.next::<i64>().unwrap_or_default() as u32,
        #[serde(default)] billing_timezone: String,
    }
    stored {
        #[serde(default)] hostname: String,
        #[serde(default)] os: String,
        #[serde(default)] kernel: String,
        #[serde(default)] arch: String,
        #[serde(default)] virt: String,
        #[serde(default)] cpu_name: String,
        #[serde(default)] cpu_cores: i64,
        #[serde(default)] mem_total: i64,
        #[serde(default)] swap_total: i64,
        #[serde(default)] disk_total: i64,
        #[serde(default)] agent_version: String,
        #[serde(default)] ip: String,
        #[serde(default)] ip_other: String,
        #[serde(default)] ipv4: String,
        #[serde(default)] ipv6: String,
        #[serde(default)] country: String,
    }
    bulk {
        #[serde(default)] country_pin: String,
    }
    stored {
        #[serde(default)] ip_rir_country: String,
    }
    bulk {
        #[serde(default)] group: String as group_name,
        #[serde(default)] ipv4_pin: String,
        #[serde(default)] ipv6_pin: String,
    }
    stored {
        #[serde(default)] last_seen: i64,
    }
    bulk {
        #[serde(default)] notify: bool => row.flag().unwrap_or_default(),
    }
    stored {
        #[serde(default)] down_since: i64,
        #[serde(default)] token: String => vault.open(&row.next::<String>().unwrap_or_default()),
    }
    bulk {
        #[serde(default)] mute_until: i64,
        #[serde(default)] watch_targets: String,
        #[serde(default)] probe_extra: i64,
    }
    stored {
        #[serde(default, skip_deserializing)] rbl_hits: String,
        #[serde(default, skip_deserializing)] rbl_checked_at: i64,
    }
}

// The four manually adjustable counters have the same names as their
// published values. Day totals and the next reset are server-owned.
macro_rules! traffic_model {
    ($($field:ident),+) => {
        #[derive(Deserialize, Default)]
        pub struct TrafficPatch {
            $(pub $field: Option<i64>,)+
        }

        impl TrafficPatch {
            pub fn has_negative(&self) -> bool {
                $(self.$field.is_some_and(|n| n < 0))||+
            }
        }

        #[derive(Serialize, Debug, Clone, Default, PartialEq)]
        pub struct Traffic {
            $(pub $field: i64,)+
            pub month_start: String,
            pub day_rx: i64,
            pub day_tx: i64,
            #[serde(skip)]
            pub next_reset: i64,
        }
    };
}

traffic_model!(total_rx, total_tx, month_rx, month_tx);

impl Traffic {
    /// Keep the billed amount and the corresponding alert label in sync.
    pub fn monthly_meter(&self, mode: &str) -> (i64, &'static str) {
        let (rx, tx) = (self.month_rx, self.month_tx);
        match mode {
            "up" => (tx, "仅上行"),
            "down" => (rx, "仅下行"),
            "max" => (rx.max(tx), "取较大值"),
            _ => (rx.saturating_add(tx), "上下行相加"),
        }
    }
}

// Nodes and the edit baseline are request fields, not SQLite columns. Keep
// their JSON positions while deriving the ordered projection and its reader.
macro_rules! probe_task {
    (
        before_nodes: { $($(#[$head_attr:meta])* $head:ident: $head_ty:ty,)+ }
        after_nodes: { $($(#[$tail_attr:meta])* $tail:ident: $tail_ty:ty,)+ }
    ) => {
        #[derive(Serialize, Deserialize, Debug, Clone)]
        pub struct PingTask {
            #[serde(default)]
            pub id: i64,
            $($(#[$head_attr])* pub $head: $head_ty,)+
            #[serde(default)]
            pub nodes: Vec<i64>,
            $($(#[$tail_attr])* pub $tail: $tail_ty,)+
            #[serde(default, skip_serializing)]
            pub base: Option<Vec<i64>>,
        }

        impl PingTask {
            pub(super) const LIST: &'static str = concat!(
                "SELECT id",
                $(", ", stringify!($head),)+
                $(", ", stringify!($tail),)+
                " FROM ping_task ORDER BY sort, id"
            );

            pub(super) fn decode(row: &Row<'_>) -> rusqlite::Result<Self> {
                let mut fields = StrictCursor(row, 0);
                Ok(Self {
                    id: fields.next()?,
                    $($head: fields.next()?,)+
                    nodes: Vec::new(),
                    $($tail: fields.next()?,)+
                    base: None,
                })
            }
        }

        impl Default for PingTask {
            fn default() -> Self {
                Self {
                    id: 0,
                    $($head: Default::default(),)+
                    nodes: Vec::new(),
                    $($tail: probe_task!(@default $tail),)+
                    base: None,
                }
            }
        }
    };
    (@default kind) => { defaults::protocol() };
    (@default $other:ident) => { Default::default() };
}

probe_task! {
    before_nodes: {
        name: String,
        target: String,
        #[serde(default)] interval: i64,
    }
    after_nodes: {
        #[serde(default)] auto_join: bool,
        #[serde(default = "defaults::protocol")] kind: String,
        #[serde(default)] expect_code: i64,
        #[serde(default)] expect_keyword: String,
        #[serde(default, skip_deserializing)] last_cert_days: Option<i64>,
        #[serde(default, skip_deserializing)] last_status: Option<i64>,
        #[serde(default, skip_deserializing)] last_jitter: Option<i64>,
        #[serde(default)] card_pin: bool,
        #[serde(default)] chain: String,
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

// Projection order is the wire order. Generate the SELECT and decoder from
// the same list so a newly inserted column cannot shift later values.
macro_rules! read_model {
    ($(#[$extra:meta])* $name:ident from $table:ident ($row:ident) $queries:tt {
        $($field:ident: $ty:ty $(=> $convert:expr)?,)+
    }) => {
        $(#[$extra])*
        #[derive(Debug, Clone)]
        pub struct $name {
            pub id: i64,
            $(pub $field: $ty,)+
        }

        projections!($name, concat!("id", $(", ", stringify!($field),)+), $table, $queries);

        impl $name {
            pub(super) fn decode(record: &Row<'_>) -> rusqlite::Result<Self> {
                let mut $row = StrictCursor(record, 0);
                Ok(Self {
                    id: $row.next()?,
                    $($field: read_model!(@cell $row $(, $convert)?),)+
                })
            }
        }
    };
    (@cell $row:ident) => { $row.next()? };
    (@cell $row:ident, $convert:expr) => { $convert };
}

// Only public projections opt into serialization. Internal records never do.
read_model! {
    #[derive(Serialize, PartialEq, Eq)]
    PasskeyInfo from passkey (row) {
        ORDERED: "ORDER BY id",
    } {
        name: String,
        created_at: i64,
        last_used: i64,
    }
}

read_model! {
    PasskeyRecord from passkey (row) {
        BY_CREDENTIAL: "WHERE cred_id = ?1",
    } {
        name: String,
        alg: i64,
        public_key: Vec<u8>,
        sign_count: i64,
    }
}

read_model! {
    #[derive(Serialize)]
    ApiKeyInfo from api_key (row) {
        RECENT: "ORDER BY id DESC",
    } {
        name: String,
        prefix: String,
        scopes: String,
        created_at: i64,
        last_used_at: i64,
    }
}

read_model! {
    #[derive(Serialize, PartialEq, Eq)]
    PanelUserRow from panel_user (row) {
        ORDERED: "ORDER BY id",
    } {
        username: String,
        role: String,
        allowed_groups: String,
        created_at: i64,
        last_login_at: i64,
    }
}

read_model! {
    PanelUserRecord from panel_user (row) {
        BY_USER: "WHERE username = ?1",
    } {
        username: String,
        password_hash: String,
        role: String,
        allowed_groups: String,
    }
}

read_model! {
    #[derive(Serialize)]
    CertificateCheck from ping_task (row) {
        HTTP: "WHERE kind = 'http' ORDER BY sort, id",
    } {
        name: String,
        last_cert_days: Option<i64>,
    }
}

read_model! {
    #[derive(Serialize)]
    AlertLogRow from alert_log (row) {
        RECENT: "ORDER BY id DESC LIMIT ?1",
        BY_ID: "WHERE id = ?1",
    } {
        created_at: i64,
        event: String,
        node_name: String,
        channel_id: i64,
        channel_name: String,
        channel_kind: String,
        title: String,
        message: String,
        status: String,
        http_code: i64,
        error_msg: String,
    }
}

pub struct AlertLogInput<'a> {
    pub event: &'a str, pub node_name: &'a str, pub channel_id: i64, pub channel_name: &'a str,
    pub channel_kind: &'a str, pub title: &'a str, pub message: &'a str, pub status: &'a str,
    pub http_code: i64, pub error_msg: &'a str,
}

read_model! {
    #[derive(Serialize)]
    StatusPageRow from status_page (row) {
        ORDERED: "ORDER BY id",
        BY_SLUG: "WHERE slug = ?1",
        BY_DOMAIN: "WHERE custom_domain = ?1 LIMIT 1",
    } {
        slug: String,
        title: String,
        subtitle: String,
        logo_url: String,
        groups: String,
        node_ids: Vec<i64> => parse_id_csv(&row.next::<String>()?),
        show_hardware: bool => row.flag()?,
        show_matrix: bool => row.flag()?,
        custom_domain: String,
        created_at: i64,
    }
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
pub struct CreatedApiKey { pub id: i64, pub name: String, pub prefix: String, pub scopes: String, pub key: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta { pub expires_at: i64, pub user_id: i64, pub username: String, pub role: String, pub allowed_groups: String }

#[derive(Debug, Clone, Default)]
pub struct PanelUserInput { pub username: String, pub password_hash: Option<String>, pub role: String, pub allowed_groups: String }

read_model! {
    #[derive(Serialize)]
    DomainWatchRow from domain_watch (row) {
        ORDERED: "ORDER BY id",
        BY_ID: "WHERE id = ?1",
    } {
        name: String,
        domain: String,
        port: u16 => row.next::<i64>()?.clamp(1, 65535) as u16,
        expect_dns: String,
        interval_secs: i64,
        domain_days: Option<i64>,
        cert_days: Option<i64>,
        chain_ok: Option<bool> => row.optional_flag()?,
        dns_ok: Option<bool> => row.optional_flag()?,
        resolved_ips: String,
        last_error: String,
        last_check_at: i64,
        alert_days: i64,
        created_at: i64,
    }
}

#[derive(Debug, Clone, Default)]
pub struct DomainWatchInput { pub name: String, pub domain: String, pub port: u16, pub expect_dns: String, pub interval_secs: i64, pub alert_days: i64 }

#[derive(Debug, Clone, Default)]
pub struct DomainWatchCheckResult {
    pub domain_days: Option<i64>, pub cert_days: Option<i64>, pub chain_ok: bool, pub dns_ok: bool,
    pub resolved_ips: String, pub last_error: String, pub checked_at: i64,
}

#[derive(Serialize, Debug, Clone)]
pub struct PushCheckRow {
    pub id: i64, pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")] pub token: String,
    #[serde(skip_serializing_if = "String::is_empty")] pub push_url: String,
    pub group_name: String, pub interval_secs: i64, pub grace_secs: i64, pub last_push_at: i64,
    pub last_status: String, pub last_ping_ms: Option<i64>, pub last_msg: String, pub down_since: i64,
    pub notify: bool, pub created_at: i64, pub public: bool, pub node_id: Option<i64>,
    pub chain: String, pub fail_streak: i64, pub alert_after: i64,
}

// GitOps binds by name and accepts the two short interval aliases. REST
// binds by numeric ID only. Neither input includes a stored check-in token.
macro_rules! push_input {
    ($name:ident, $link:ident: $ty:ty $(, aliases $every:literal, $grace:literal)?) => {
        #[derive(Debug, Clone, Deserialize, Serialize)]
        pub struct $name {
            pub name: String,
            #[serde(default)]
            pub group_name: String,
            #[serde(default = "defaults::push_interval" $(, alias = $every)?)]
            pub interval_secs: i64,
            #[serde(default = "defaults::push_grace" $(, alias = $grace)?)]
            pub grace_secs: i64,
            #[serde(default = "defaults::enabled")]
            pub notify: bool,
            #[serde(default)]
            pub public: bool,
            #[serde(default)]
            pub $link: $ty,
            #[serde(default)]
            pub chain: String,
            #[serde(default = "defaults::alert_after")]
            pub alert_after: i64,
        }
    };
}

push_input!(PushCheckInput, node_id: Option<i64>);
push_input!(GitOpsPushCheck, node_name: String, aliases "interval_s", "grace_s");

impl Default for PushCheckInput {
    fn default() -> Self {
        Self {
            name: String::new(),
            group_name: String::new(),
            interval_secs: defaults::push_interval(),
            grace_secs: defaults::push_grace(),
            notify: defaults::enabled(),
            public: false,
            node_id: None,
            chain: String::new(),
            alert_after: defaults::alert_after(),
        }
    }
}

impl PushCheckInput {
    pub(crate) fn bounded(mut self) -> Self {
        self.interval_secs = self.interval_secs.clamp(15, 30 * 86_400);
        self.grace_secs = self.grace_secs.clamp(5, 86_400);
        self.alert_after = self.alert_after.clamp(1, 20);
        self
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

fn distinct_ids(ids: impl Iterator<Item = i64>) -> impl Iterator<Item = i64> {
    let mut seen = HashSet::new();
    ids.filter(move |&id| id > 0 && seen.insert(id))
}

pub(super) fn parse_id_csv(raw: &str) -> Vec<i64> {
    distinct_ids(raw.split(',').filter_map(|part| part.trim().parse().ok())).collect()
}

pub(super) fn format_id_csv(ids: &[i64]) -> String {
    use std::fmt::Write;
    let mut csv = String::new();
    for id in distinct_ids(ids.iter().copied()) {
        if !csv.is_empty() {
            csv.push(',');
        }
        write!(csv, "{id}").expect("writing into String");
    }
    csv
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

    fn optional_flag(&mut self) -> rusqlite::Result<Option<bool>> {
        Ok(self.next::<Option<i64>>()?.map(|v| v != 0))
    }

    fn flag(&mut self) -> rusqlite::Result<bool> {
        Ok(self.next::<i64>()? != 0)
    }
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

pub(super) fn map_push_check_row(row: &Row<'_>, keyring: &Keyring, reveal_token: bool) -> rusqlite::Result<PushCheckRow> {
    let mut r = StrictCursor(row, 0);
    let (id, name, sealed) = (r.next()?, r.next()?, r.next::<String>()?);
    let token = if reveal_token { keyring.open(&sealed) } else { String::new() };
    let push_url = if token.is_empty() { String::new() } else { format!("/api/push/{token}") };
    Ok(PushCheckRow {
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
