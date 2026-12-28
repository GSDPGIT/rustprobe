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

// Badges, exported pages and the scheduled digest omit unknown SLA
// values from the mean, but never from the population.
#[derive(Default)]
pub(crate) struct FleetTotals {
    pub total: usize,
    pub online: usize,
    sum: f64,
    samples: usize,
}

impl FleetTotals {
    pub fn include(&mut self, online: bool, sla: Option<f64>) {
        self.total += 1;
        self.online += usize::from(online);
        if let Some(percent) = sla {
            self.sum += percent;
            self.samples += 1;
        }
    }

    pub fn mean(&self) -> Option<f64> {
        (self.samples != 0).then(|| self.sum / self.samples as f64)
    }

    pub fn rounded_sla(&self) -> Option<f64> {
        (self.samples > 0).then(|| (self.sum * 100.0 / self.samples as f64).round() / 100.0)
    }
}

/// History storage is selected before downsampling: a short query may
/// still have buckets wider than one hour.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub(super) since: i64,
    pub(super) step: i64,
    pub(super) hourly: bool,
}

impl Span {
    pub(super) fn needs_rollup(hours: i64) -> bool {
        hours > super::DETAIL_DAYS * 24
    }

    pub(crate) fn chart(now: i64, hours: i64, points: Option<i64>) -> Self {
        let budget = points.unwrap_or(1_440).clamp(60, 1_440);
        let hourly = Self::needs_rollup(hours);
        let resolution = if hourly { 3_600 } else { 60 };
        let seconds = hours * 3_600;
        let buckets = seconds / resolution;
        let step = resolution * ((buckets - 1) / budget + 1);
        let since = (now - seconds).div_euclid(step) * step;
        Self { since, step, hourly }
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
    pub fn watch_port() -> u16 { 443 }
    pub fn watch_interval() -> i64 { 3600 }
    pub fn alert_days() -> i64 { 14 }
    pub fn provider() -> String { "cloudflare".into() }
    pub fn address_mode() -> String { "ipv4".into() }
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
    // Keep the positional decoder, but never fetch credentials or local
    // addresses for a published page.
    (listed token) => { "''" };
    (listed $field:ident $(as $sql:ident)?) => { column!($field $(as $sql)?) };
    (published remark) => { "''" };
    (published ip) => { "''" };
    (published ip_other) => { "''" };
    (published ipv4) => { "''" };
    (published ipv6) => { "''" };
    (published ipv4_pin) => { "''" };
    (published ipv6_pin) => { "''" };
    (published hostname) => { "''" };
    (published watch_targets) => { "''" };
    (published $field:ident $(as $sql:ident)?) => { column!(listed $field $(as $sql)?) };
    ($field:ident) => { stringify!($field) };
    ($field:ident as $sql:ident) => { stringify!($sql) };
}

// Expand the column list once for every fixed query. No SELECT formatting
// on a list refresh, and no second column order to maintain in a lookup.
macro_rules! projections {
    ($model:ident, $columns:expr, $table:ident, { returning $op:ident: $update:literal, $($queries:tt)* }) => {
        impl $model {
            pub(super) const $op: &'static str = concat!($update, " RETURNING ", $columns);
        }
        projections!($model, $columns, $table, { $($queries)* });
    };
    ($model:ident, $columns:expr, $table:ident, { $($key:ident $([$extra:literal])?: $tail:literal,)+ }) => {
        impl $model {
            $(pub(super) const $key: &'static str =
                concat!("SELECT ", $columns, $($extra,)? " FROM ", stringify!($table), " ", $tail);)+
        }
    };
}

macro_rules! metered {
    ($fields:expr, $filter:literal) => {
        concat!("SELECT ", $fields, ", ", self::counter_columns!("t.day_start = ?1"),
            " FROM node n LEFT JOIN traffic t ON t.node_id = n.id", $filter, " ORDER BY sort, id")
    };
}

macro_rules! node_lists {
    ($plain:ident, $metered:ident, $fields:expr $(; $filtered:ident: $filter:literal)?) => {
        projections!(Node, $fields, node, { $plain: "ORDER BY sort, id", });
        impl Node {
            pub(super) const $metered: &'static str = metered!($fields, "");
            $(pub(super) const $filtered: &'static str = metered!($fields, $filter);)?
        }
    };
}

macro_rules! node_projection {
    ($cells:ident, $keys:ident; $id:ident: $pk:ty; $(
        $(#[$attr:meta])* $name:ident: $ty:ty $(as $col:ident)? $(=> $read:expr)?,
    )+) => {
        input_models! { @local
            /// Stored configuration, billing metadata and last reported host facts.
            pub Node + Serialize + Debug + Clone + Default {
                #[serde(default)] pub $id: $pk,
                $($(#[$attr])* pub $name: $ty,)+
            }
        }

        projections!(Node, concat!(stringify!($id), $(", ", column!($name $(as $col)?)),+), node, {
            BY_ID: "WHERE id = ?1",
        });

        // No list, including the admin fleet, needs the credential. Join a
        // single counter row only for consumers that render current usage.
        node_lists!(ORDERED, ADMIN, concat!(stringify!($id), $(", ", column!(listed $name $(as $col)?)),+));
        node_lists!(WATCH, SUMMARY, concat!(stringify!($id), $(", ", column!(published $name $(as $col)?)),+);
            PAGE: " WHERE public <> 0 AND (?2 OR id IN (SELECT value FROM json_each(?3))
                   OR lower(group_name) IN (SELECT value FROM json_each(?4)))"
        );

        impl Node {
            pub(super) const WIDTH: usize = [stringify!($id), $(stringify!($name)),+].len();

            pub(super) fn decode(row: &Row<'_>, $keys: &Keyring) -> rusqlite::Result<Self> {
                let mut $cells = StrictCursor(row, 0);
                let item = Self {
                    $id: $cells.next().unwrap_or_default(),
                    $($name: node_projection!(@cell $cells $(, $read)?),)+
                };
                debug_assert_eq!($cells.1, Self::WIDTH);
                Ok(item)
            }
        }
    };
    (@cell $cells:ident) => { $cells.next().unwrap_or_default() };
    (@cell $cells:ident, $read:expr) => { $read };
}

// Only the fields listed here are bulk-editable. Keeping assignments beside
// their bind parameters prevents column drift when adding a setting.
macro_rules! node_changes {
    ($($(#[$attr:meta])* $field:ident: $ty:ty $(as $col:ident)? $(=> $read:expr)?,)+) => {
        input_models! {
            pub NodePatch + Default + PartialEq {
                // Omission preserves expiry; explicit null clears it.
                expires_at: Option<Option<String>> => (default, deserialize_with = "decode_optional_expiry"),
                $($field: Option<$ty>,)+
            }
        }

        impl NodePatch {
            pub(super) fn apply(&self, tx: &rusqlite::Transaction<'_>, ids: &[i64]) -> anyhow::Result<bool> {
                // Bind only supplied columns. Column names come exclusively from
                // the allowlist above, in declaration order for the statement cache.
                let mut updates = Vec::new();
                let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
                if let Some(value) = &self.expires_at {
                    updates.push("expires_at = ?");
                    args.push(value);
                }
                $(if let Some(value) = &self.$field {
                    updates.push(concat!(column!($field $(as $col)?), " = ?"));
                    args.push(value);
                })+
                if updates.is_empty() {
                    updates.push("expires_at = expires_at");
                }
                let sql = format!("UPDATE node SET {} WHERE id IN (SELECT value FROM json_each(?))", updates.join(", "));
                let selection = serde_json::to_string(ids)?;
                args.push(&selection);
                let affected = tx.prepare_cached(&sql)?.execute(args.as_slice())?;
                Ok(super::covers_selection(ids, affected))
            }
        }
    };
}

// Keep column and JSON order while deriving the bulk-edit allowlist from
// the same declarations. Expiry has its own explicit-null handling above.
macro_rules! node_layout {
    ($row:ident, $vault:ident; $(bulk { $($edit:tt)* } stored { $($other:tt)* })+) => {
        node_projection! { $row, $vault; id: i64; $($($edit)* $($other)*)+ }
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

impl Node {
    // Agent enrolment supplies just a name. Use the wire defaults without
    // serializing to an intermediary JSON object and parsing it back.
    pub(crate) fn enrol(name: String) -> Self {
        Self {
            name,
            public: defaults::enabled(),
            currency: defaults::currency(),
            billing_cycle: defaults::cycle(),
            traffic_base: defaults::base(),
            traffic_mode: defaults::mode(),
            traffic_reset_day: defaults::reset_day(),
            ..Self::default()
        }
    }
}

/// One persistence decision: refresh the node and optionally seal a minute.
#[derive(Default)]
pub(crate) struct ReportWrite {
    pub seen: i64,
    pub capacities: [Option<i64>; 3],
    pub minute: Option<crate::tsdb::MetricSample>,
}

/// A counter pair always belongs to one epoch and one observation time.
/// Readers borrow the epoch; only pending and rate samples own it.
#[derive(Clone, Debug)]
pub(crate) struct Transfer<E, Clock> {
    pub epoch: E,
    pub counters: (i64, i64),
    pub arrival: Clock,
}

impl<E, Clock> Transfer<E, Clock> {
    pub fn growth(&self, prior: (i64, i64)) -> (i64, i64) {
        let (rx, tx) = self.counters;
        (rx.saturating_sub(prior.0).max(0), tx.saturating_sub(prior.1).max(0))
    }
}

// The declaration controls wire order, editable columns and parameter
// binding. Monthly counters may only carry over within the same period.
// Day counters and reset times are never deserialized as manual inputs.
macro_rules! traffic_model {
    (total: $($total:ident),+; period $start:ident: $($month:ident),+; day: $($day:ident),+) => {
        input_models! { @query
            pub TrafficPatch {
                $($total: i64,)+
                $($month: i64,)+
            }
        }

        impl TrafficPatch {
            pub(crate) fn has_negative(&self) -> bool {
                [$(self.$total,)+ $(self.$month,)+].into_iter().flatten().any(|n| n < 0)
            }

            pub(super) fn apply(&self, conn: &rusqlite::Connection, id: i64, period: &str) -> anyhow::Result<()> {
                let sql = concat!(
                    "UPDATE traffic SET month_start = ?2",
                    $(", ", stringify!($total), " = COALESCE(?, ", stringify!($total), ")",)+
                    $(", ", stringify!($month), " = COALESCE(?, CASE WHEN month_start = ?2 THEN ",
                        stringify!($month), " ELSE 0 END)",)+
                    " WHERE node_id = ?1"
                );
                super::apply_sql(conn, sql, (id, period, $(self.$total,)+ $(self.$month,)+))
            }
        }

        #[derive(Serialize, Debug, Clone, Default, PartialEq)]
        pub struct Traffic {
            $(pub $total: i64,)+
            $(pub $month: i64,)+
            pub $start: String,
            $(pub $day: i64,)+
        }

        // The delta contains only live counters. Preserve its day/month/total
        // order without duplicating the list outside the ledger definition.
        #[derive(Serialize, Clone, Copy)]
        pub(crate) struct LiveMeters {
            pub mute_until: i64,
            $(pub $day: i64,)+
            $(pub $month: i64,)+
            pub month_used: i64,
            $(pub $total: i64,)+
        }

        // Fleet reads append a day match, the writer needs the actual day.
        // Keep both projections in lockstep with the billing schedule decoder.
        macro_rules! counter_columns {
            ($day_key:literal) => {
                concat!(counter_columns!(), ", ", $day_key,
                        ", n.traffic_reset_day, n.traffic_reset_time, n.billing_timezone")
            };
            () => {
                concat!($("t.", stringify!($total), ", ",)+
                        $("t.", stringify!($month), ", ",)+
                        "t.", stringify!($start) $(, ", ", "t.", stringify!($day))+)
            };
        }
        pub(super) use counter_columns;

        impl Traffic {
            pub(super) const WIDTH: usize = [
                $(stringify!($total),)+ $(stringify!($month),)+ stringify!($start), $(stringify!($day),)+
            ].len();

            pub(crate) fn live(&self, node: &Node) -> LiveMeters {
                LiveMeters {
                    mute_until: node.mute_until,
                    $($day: self.$day,)+
                    $($month: self.$month,)+
                    month_used: self.monthly_meter(&node.traffic_mode).0,
                    $($total: self.$total,)+
                }
            }

            pub(super) fn read(row: &Row<'_>, base: usize, active: Option<&str>) -> rusqlite::Result<Self> {
                let mut cells = StrictCursor(row, base);
                let mut value = Self { $($total: cells.next()?,)+ ..Self::default() };
                // Don't decode stale values: a reset period may contain legacy cells.
                let mut month = cells.take([$(stringify!($month)),+].len());
                value.$start = cells.next()?;
                match active {
                    Some(period) if period != value.$start => period.clone_into(&mut value.$start),
                    _ => { $(value.$month = month.next()?;)+ }
                }
                let mut day = cells.take([$(stringify!($day)),+].len());
                if active.is_none() || cells.next::<bool>()? {
                    $(value.$day = day.next()?;)+
                }
                Ok(value)
            }
        }
    };
}

traffic_model! {
    total: total_rx, total_tx;
    period month_start: month_rx, month_tx;
    day: day_rx, day_tx
}

impl Traffic {
    pub(super) fn book(&mut self, (rx, tx): (i64, i64), period: String, same_day: bool) {
        let same_month = period == self.month_start;
        for (incoming, outgoing, keep) in [
            (&mut self.total_rx, &mut self.total_tx, true),
            (&mut self.month_rx, &mut self.month_tx, same_month),
            (&mut self.day_rx, &mut self.day_tx, same_day),
        ] {
            *incoming = if keep { incoming.saturating_add(rx) } else { rx };
            *outgoing = if keep { outgoing.saturating_add(tx) } else { tx };
        }
        self.month_start = period;
    }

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

// Keep required fields explicit. Optional fields can use separate wire
// defaults and direct-construction defaults (e.g. channel.enabled).
macro_rules! editor_input {
    // Named resources share a required display name, independent of
    // which of their other columns have REST or import defaults.
    (named $name:ident $(+ $extra:ident)* { required { $($req:tt)* } optional $optional:tt }) => {
        editor_input! {
            $name $(+ $extra)* {
                required { name: String, $($req)* }
                optional $optional
            }
        }
    };
    ($name:ident $(+ $derive:ident)* {
        required { $($key:ident: $kind:ty,)+ }
        optional { $($field:ident: $ty:ty $(= $fallback:literal)? $( [$($rule:tt)*] )? $(; $init:path)?,)+ }
    }) => {
        #[derive(Debug, Clone, Deserialize $(, $derive)*)]
        pub struct $name {
            $(pub $key: $kind,)+
            $(
                #[serde(default $(= $fallback)? $(, $($rule)*)?)]
                pub $field: $ty,
            )+
        }

        editor_input!(@defaults $name { $($key,)+ $($field $(; $init)?,)+ });
    };
    (@defaults $name:ident { $($key:ident $(; $init:path)?,)+ }) => {
        impl Default for $name {
            fn default() -> Self {
                Self { $($key: editor_input!(@init $($init)?),)+ }
            }
        }
    };
    (@init) => { Default::default() };
    (@init $init:path) => { $init() };
}

pub(crate) use editor_input;

// Both arrays are required. Omitting the editor's baseline must not
// overwrite concurrent changes to a node's assignments.
#[derive(Debug, Deserialize)]
pub struct TaskSelection {
    pub(super) tasks: Vec<i64>,
    pub(super) base: Vec<i64>,
}

editor_input! {
    IncidentInput {
        required { title: String, }
        optional {
            body: String,
            message: String,
            severity: String,
            status: String,
            page_slug: String,
            page_id: Option<i64>,
            base_page_slug: Option<String>,
            base_revision: Option<String>,
            node_ids: Option<Vec<i64>> [deserialize_with = "deser_id_list"],
        }
    }
}

editor_input! {
    named NotifyChannelInput {
        required {
            kind: String,
            target: String,
        }
        optional {
            secret: String,
            clear_secret: bool,
            groups: String,
            events: String,
            enabled: bool = "defaults::enabled",
        }
    }
}

// The first field starts the projection. Subsequent fields can map to
// another column (as col) or derive from prior values without consuming
// a cell (as _). The latter preserves aliases and request-only fields.
macro_rules! read_model {
    // The initializer follows its field, so adding a column cannot leave
    // a separate constructor out of sync with the row projection.
    (preset $name:ident from $table:ident $args:tt $queries:tt {
        $($(#[$attr:meta])* $field:ident: $ty:ty $(as $sql:tt)? $(=> $convert:expr)? $(; $init:path)?,)+
    }) => {
        read_model! {
            #[derive(Serialize, Deserialize)]
            $name from $table $args $queries {
                $($(#[$attr])* $field: $ty $(as $sql)? $(=> $convert)?,)+
            }
        }

        editor_input!(@defaults $name { $($field $(; $init)?,)+ });
    };
    // All ID-based records share an identity projection. Serialization is
    // explicit; private records never acquire it via the table they use.
    (exposed $($record:tt)+) => {
        read_model!(#[derive(Serialize)] record $($record)+);
    };
    ($(#[$extra:meta])* record $name:ident $(with $label:ident)? from $table:ident $args:tt $queries:tt { $($fields:tt)* }) => {
        read_model! {
            $(#[$extra])* $name from $table $args $queries {
                id: i64,
                $($label: String,)?
                $($fields)*
            }
        }
    };
    ($(#[$extra:meta])* $name:ident from $table:ident ($row:ident $(, $arg:ident: $arg_ty:ty)*) $queries:tt {
        $(#[$attr:meta])* $first:ident: $first_ty:ty,
        $($(#[$meta:meta])* $field:ident: $ty:ty $(as $sql:tt)? $(=> $convert:expr)?,)+
    }) => {
        $(#[$extra])*
        #[derive(Debug, Clone)]
        pub struct $name {
            $(#[$attr])* pub $first: $first_ty,
            $($(#[$meta])* pub $field: $ty,)+
        }

        projections!($name, concat!(stringify!($first), $(read_model!(@column $field $(as $sql)?),)+), $table, $queries);

        impl $name {
            pub(super) fn decode(record: &Row<'_> $(, $arg: $arg_ty)*) -> rusqlite::Result<Self> {
                let mut $row = StrictCursor(record, 0);
                let $first: $first_ty = $row.next()?;
                $(let $field: $ty = read_model!(@cell $row $(, $convert)?);)+
                Ok(Self { $first, $($field,)+ })
            }
        }
    };
    (@column $field:ident as _) => { "" };
    (@column $field:ident $(as $sql:ident)?) => { concat!(", ", column!($field $(as $sql)?)) };
    (@cell $row:ident) => { $row.next()? };
    (@cell $row:ident, $convert:expr) => { $convert };
}

fn secret_present<S: serde::Serializer>(secret: &str, out: S) -> Result<S::Ok, S::Error> {
    out.serialize_bool(!secret.is_empty())
}

read_model! {
    exposed NotifyChannelRow with name from notify_channel (row, keyring: &Keyring) {
        ORDERED: "ORDER BY id",
        BY_ID: "WHERE id = ?1",
    } {
        kind: String,
        target: String => keyring.open(&row.next::<String>()?),
        #[serde(rename = "secret_set", serialize_with = "secret_present")]
        secret: String => keyring.open(&row.next::<String>()?),
        groups: String,
        events: String,
        enabled: bool => row.flag()?,
        created_at: i64,
    }
}

read_model! {
    preset PingTask from ping_task (row) {
        LIST[", (SELECT json_group_array(node_id) FROM (
                     SELECT node_id FROM ping_node WHERE task_id = ping_task.id ORDER BY node_id
                 )) AS members"]: "ORDER BY sort, id",
    } {
        #[serde(default)] id: i64,
        name: String,
        target: String,
        #[serde(default)] interval: i64,
        #[serde(default)] nodes: Vec<i64> as _ => {
            let index = row.0.as_ref().column_index("members")?;
            let links: String = row.0.get(index)?;
            serde_json::from_str(&links).map_err(|err| rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(err),
            ))?
        },
        #[serde(default)] auto_join: bool,
        #[serde(default = "defaults::protocol")] kind: String; defaults::protocol,
        #[serde(default)] expect_code: i64,
        #[serde(default)] expect_keyword: String,
        #[serde(default, skip_deserializing)] last_cert_days: Option<i64>,
        #[serde(default, skip_deserializing)] last_status: Option<i64>,
        #[serde(default, skip_deserializing)] last_jitter: Option<i64>,
        #[serde(default)] card_pin: bool,
        #[serde(default)] chain: String,
        #[serde(default, skip_serializing)] base: Option<Vec<i64>> as _ => None,
    }
}

// Only public projections opt into serialization. Internal records never do.
read_model! {
    #[derive(Serialize, PartialEq, Eq)]
    record PasskeyInfo with name from passkey (row) {
        ORDERED: "ORDER BY id",
    } {
        created_at: i64,
        last_used: i64,
    }
}

read_model! {
    record PasskeyRecord with name from passkey (row) {
        BY_CREDENTIAL: "WHERE cred_id = ?1",
    } {
        alg: i64,
        public_key: Vec<u8>,
        sign_count: i64,
    }
}

read_model! {
    exposed ApiKeyInfo with name from api_key (row) {
        RECENT: "ORDER BY id DESC",
    } {
        prefix: String,
        scopes: String,
        created_at: i64,
        last_used_at: i64,
    }
}

read_model! {
    #[derive(Serialize, PartialEq, Eq)]
    record PanelUserRow with username from panel_user (row) {
        ORDERED: "ORDER BY id",
    } {
        role: String,
        allowed_groups: String,
        created_at: i64,
        last_login_at: i64,
    }
}

read_model! {
    // Pre-verification lookup only. The insert transaction reads current
    // access rights after rechecking id, name and password hash together.
    record PanelUserRecord from panel_user (row) {
        BY_USER: "WHERE username = ?1",
    } {
        password_hash: String,
    }
}

read_model! {
    exposed CertificateCheck with name from ping_task (row) {
        HTTP: "WHERE kind = 'http' ORDER BY sort, id",
    } {
        last_cert_days: Option<i64>,
    }
}

read_model! {
    exposed AlertLogRow from alert_log (row) {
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
        #[serde(rename = "route_recorded", serialize_with = "secret_present")]
        route_tag: String,
    }
}

pub struct AlertLogInput<'a> {
    pub event: &'a str, pub node_name: &'a str, pub channel_id: i64, pub channel_name: &'a str,
    pub channel_kind: &'a str, pub title: &'a str, pub message: &'a str, pub status: &'a str,
    pub http_code: i64, pub error_msg: &'a str,
    pub route_tag: &'a str,
}

read_model! {
    exposed StatusPageRow from status_page (row) {
        BY_ID: "WHERE id = ?1",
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

pub(crate) fn deser_string_or_csv<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    use serde_json::Value;
    match Value::deserialize(d)? {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s),
        Value::Array(items) => {
            let strings = crate::nonempty_items(items.iter().filter_map(Value::as_str));
            Ok(crate::format_csv(strings))
        }
        _ => Err(serde::de::Error::custom("expected string or array of strings")),
    }
}

// Absent targets preserve links. Explicit null or an empty list clears them.
fn provided_groups<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    deser_string_or_csv(d).map(Some)
}

pub(crate) fn deser_id_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<i64>>, D::Error> {
    use serde_json::Value;
    let parse = |text: &str| text.trim().parse::<i64>().ok();
    let mut ids: Vec<_> = match Value::deserialize(d)? {
        Value::Null => Vec::new(),
        Value::String(raw) => raw.split(',').filter_map(parse).collect(),
        Value::Array(items) => items.iter()
            .filter_map(|v| v.as_i64().or_else(|| v.as_str().and_then(parse))).collect(),
        _ => return Err(serde::de::Error::custom("expected array of node ids or CSV string")),
    };
    ids.retain(|&id| id > 0);
    Ok(Some(crate::sorted_selection(ids)))
}

editor_input! {
    StatusPageInput {
        required {
            slug: String,
            title: String,
        }
        optional {
            subtitle: String,
            logo_url: String,
            custom_domain: String,
            base_revision: Option<String>,
            groups: Option<String> [deserialize_with = "provided_groups"],
            node_ids: Option<Vec<i64>> [deserialize_with = "deser_id_list"],
            show_hardware: bool,
            show_matrix: bool = "defaults::enabled",
        }
    }
}

// The public incident object has canonical alphabetical field order.
read_model! {
    #[derive(Serialize, PartialEq, Eq)]
    IncidentRow from incident (row) {
        BY_ID: "WHERE id = ?1",
        RECENT: "ORDER BY created_at DESC, id DESC",
        PAGE: "WHERE page_slug = '' OR page_slug = ?1 ORDER BY created_at DESC, id DESC LIMIT 50",
        PUBLIC: "WHERE page_slug = '' AND (status <> 'resolved' OR resolved_at >= ?1)
                 ORDER BY created_at DESC, id DESC LIMIT 20",
    } {
        body: String,
        created_at: i64,
        id: i64,
        message: String as _ => body.clone(),
        node_ids: Vec<i64> => parse_id_csv(&row.next::<String>()?),
        page_slug: String,
        resolved_at: Option<i64> => Some(row.next::<i64>()?).filter(|&ts| ts > 0),
        severity: String,
        status: String,
        title: String,
        updated_at: i64,
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct CreatedApiKey { pub id: i64, pub name: String, pub prefix: String, pub scopes: String, pub key: String }

read_model! {
    #[derive(PartialEq, Eq)]
    SessionMeta from session (row) {
        ISSUED: "WHERE token_hash = ?1",
        ACTIVE: "WHERE token_hash = ?1 AND expires_at > ?2 AND source <> ''",
    } {
        expires_at: i64,
        user_id: i64,
        username: String,
        role: String,
        allowed_groups: String,
    }
}

#[derive(Debug, Clone, Default)]
pub struct PanelUserInput { pub username: String, pub password_hash: Option<String>, pub role: String, pub allowed_groups: String }

read_model! {
    exposed DomainWatchRow with name from domain_watch (row) {
        ORDERED: "ORDER BY id",
        BY_ID: "WHERE id = ?1",
    } {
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

impl DomainWatchRow {
    pub(crate) fn healthy(&self) -> bool {
        self.chain_ok != Some(false) && self.dns_ok != Some(false)
            && self.last_error.is_empty() && self.cert_days.is_none_or(|days| days > 0)
    }
}

editor_input! {
    named DomainWatchInput + Serialize {
        required {
            domain: String,
        }
        optional {
            port: u16 = "defaults::watch_port",
            expect_dns: String,
            interval_secs: i64 = "defaults::watch_interval" [alias = "check_interval"],
            alert_days: i64 = "defaults::alert_days",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DomainWatchCheckResult {
    pub domain_days: Option<i64>, pub cert_days: Option<i64>, pub chain_ok: bool, pub dns_ok: bool,
    pub resolved_ips: String, pub last_error: String, pub checked_at: i64,
}

read_model! {
    exposed PushCheckRow with name from push_check (row, keyring: &Keyring, reveal: bool) {
        returning EXPIRE: "UPDATE push_check SET down_since = ?1, last_status = 'down'
            WHERE down_since = 0 AND (last_push_at > 0 OR created_at > 0)
            AND ?1 - iif(last_push_at > 0, last_push_at, created_at)
                > max(15, interval_secs) + max(5, grace_secs)",
        ORDERED: "ORDER BY id",
        BY_ID: "WHERE id = ?1",
        PUBLIC [", (?1 OR EXISTS(SELECT 1 FROM node n WHERE n.id = push_check.node_id AND n.public != 0)) AS linked"]:
            "WHERE public != 0 ORDER BY id",
        BY_HASH [", token_hash"]: "WHERE token_hash = ?1",
    } {
        #[serde(skip_serializing_if = "String::is_empty")]
        token: String as token_enc => {
            let sealed = row.next::<String>()?;
            if reveal { keyring.open(&sealed) } else { String::new() }
        },
        #[serde(skip_serializing_if = "String::is_empty")]
        push_url: String as _ => match token.is_empty() {
            true => String::new(),
            false => format!("/api/push/{token}"),
        },
        group_name: String,
        interval_secs: i64,
        grace_secs: i64,
        last_push_at: i64,
        last_status: String,
        last_ping_ms: Option<i64>,
        last_msg: String,
        down_since: i64,
        notify: bool => row.flag()?,
        created_at: i64,
        public: bool => row.flag()?,
        node_id: Option<i64>,
        chain: String,
        fail_streak: i64,
        alert_after: i64 => row.next::<i64>()?.max(1),
    }
}

// GitOps binds by name and accepts the two short interval aliases. REST
// binds by numeric ID only. Neither input includes a stored check-in token.
macro_rules! push_input {
    ($name:ident, $link:ident: $ty:ty $(, aliases $every:literal, $grace:literal)?) => {
        editor_input! {
            named $name + Serialize {
                required {}
                optional {
                    group_name: String,
                    interval_secs: i64 = "defaults::push_interval" $([alias = $every])?; defaults::push_interval,
                    grace_secs: i64 = "defaults::push_grace" $([alias = $grace])?; defaults::push_grace,
                    notify: bool = "defaults::enabled"; defaults::enabled,
                    public: bool,
                    $link: $ty,
                    chain: String,
                    alert_after: i64 = "defaults::alert_after"; defaults::alert_after,
                }
            }
        }
    };
}

push_input!(PushCheckInput, node_id: Option<i64>);
push_input!(GitOpsPushCheck, node_name: String, aliases "interval_s", "grace_s");

scenarios!(@group check {
    editor_defaults_preserve_required_fields_and_rest_names {
        use serde_json::{from_value, json};
        let aliases = json!({"name": "day", "interval_s": 42, "grace_s": 11});
        let git: GitOpsPushCheck = from_value(aliases.clone())?;
        let rest: PushCheckInput = from_value(aliases)?;
        assert_eq!((git.interval_secs, git.grace_secs), (42, 11));
        assert_eq!((rest.interval_secs, rest.grace_secs, rest.notify), (300, 60, true));
        assert!(from_value::<PushCheckInput>(json!({})).is_err());
        assert!(from_value::<NotifyChannelInput>(json!({"kind":"mail", "target":"box"})).is_err());
        let page: StatusPageInput = from_value(json!({"title":"Home", "slug":"home"}))?;
        assert!(page.show_matrix && !page.show_hardware && page.groups.is_none());
        assert!(!StatusPageInput::default().show_matrix);
    }
});

impl PushCheckInput {
    pub(crate) fn bounded(mut self) -> Self {
        self.interval_secs = self.interval_secs.clamp(15, 30 * 86_400);
        self.grace_secs = self.grace_secs.clamp(5, 86_400);
        self.alert_after = self.alert_after.clamp(1, 20);
        self
    }
}

// The operator list does not need to decrypt any delivery URLs. Include
// the sealed value in comparisons: two endpoints may have the same mask.
read_model! {
    #[derive(Serialize)]
    SubscriberReview from status_subscriber (row) {
        ORDERED: "ORDER BY id DESC",
        BY_ID: "WHERE id = ?1",
    } {
        id: i64,
        page_slug: String,
        kind: String,
        target_mask: String => mask_subscriber_target(&row.next::<String>()?),
        created_at: i64,
        revision: String as target_enc => {
            let sealed = row.next::<String>()?;
            let snapshot = serde_json::json!([id, &page_slug, &kind, &target_mask, created_at, sealed]);
            super::schema::sha256_hex(&snapshot.to_string())
        },
    }
}

read_model! {
    exposed StatusSubscriberRow from status_subscriber (row, key: &Keyring) {
        ORDERED: "ORDER BY id DESC",
        FOR_PAGE: "WHERE page_slug = ?1 OR page_slug = '' ORDER BY id DESC",
    } {
        page_slug: String,
        kind: String,
        #[serde(skip_serializing)]
        target: String as target_enc => key.open(&row.next::<String>()?),
        target_mask: String => mask_subscriber_target(&row.next::<String>()?),
        created_at: i64,
    }
}

read_model! {
    exposed DdnsRuleRow from ddns_rule (row, keyring: &Keyring) {
        ORDERED: "ORDER BY id",
        BY_ID: "WHERE id = ?1",
        ACTIVE: "WHERE node_id = ?1 AND enabled <> 0 ORDER BY id",
    } {
        node_id: i64,
        provider: String,
        zone_id: String,
        record_name: String,
        #[serde(skip_serializing)]
        token: String as token_enc => keyring.open(&row.next::<String>()?),
        token_set: bool as _ => !token.is_empty(),
        ip_mode: String,
        last_ip: String,
        last_sync_at: i64,
        last_error: String,
        enabled: bool => row.flag()?,
        created_at: i64,
    }
}

editor_input! {
    DdnsRuleInput {
        required {
            node_id: i64,
            record_name: String,
        }
        optional {
            provider: String = "defaults::provider",
            zone_id: String,
            token: String,
            ip_mode: String = "defaults::address_mode",
            enabled: bool = "defaults::enabled",
        }
    }
}

read_model! {
    exposed WebPushSubRow from webpush_subscription (row, key: &Keyring) {
        ACTIVE: "AS w WHERE scope = ?1 AND (?1 <> 'admin' OR EXISTS (
            SELECT 1 FROM session s WHERE s.token_hash = w.admin_session
              AND s.role = 'admin' AND s.expires_at > ?2 AND s.source <> ''
        )) ORDER BY id",
    } {
        scope: String,
        endpoint: String,
        p256dh: String => key.open(&row.next::<String>()?),
        auth: String => key.open(&row.next::<String>()?),
        created_at: i64,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeDiagSummary { pub icmp_ok: u32, pub tcp_http_total: u32, pub tcp_http_dead: u32, pub total: u32, pub dead: u32 }

fn distinct_ids(ids: impl Iterator<Item = i64>) -> impl Iterator<Item = i64> {
    let mut seen = HashSet::new();
    ids.filter(move |&id| id > 0 && seen.insert(id))
}

pub(super) fn parse_id_csv(raw: &str) -> Vec<i64> {
    distinct_ids(crate::csv_items(raw).filter_map(|id| id.parse().ok())).collect()
}

pub(super) fn format_id_csv(ids: &[i64]) -> String {
    crate::format_csv(distinct_ids(ids.iter().copied()))
}

pub(super) fn mask_subscriber_target(target: &str) -> String {
    // A short webhook credential may be the entire first path component.
    // Reapply to old stored masks as well as new registrations.
    if let Ok(url) = reqwest::Url::parse(target.trim()) {
        if matches!(url.scheme(), "http" | "https") && url.has_host() {
            return format!("{}/••••", url.origin().ascii_serialization());
        }
    }
    "••••".to_owned()
}

struct StrictCursor<'a>(&'a Row<'a>, usize);

impl<'a> StrictCursor<'a> {
    fn take(&mut self, count: usize) -> Self {
        let start = self.1;
        self.1 += count;
        Self(self.0, start)
    }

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

#[derive(Default, Serialize)]
pub(super) struct PushStats {
    pub count: usize,
    pub failures: usize,
    pub truncated: bool,
    latest_ms: Option<i64>,
    pub avg_ms: Option<f64>,
    pub p99_ms: Option<i64>,
    min_ms: Option<i64>,
    max_ms: Option<i64>,
    pub fail_rate: f64,
}

impl PushStats {
    // The cursor is newest first. Keep the most recent valid latency
    // before selection permutes the scratch values. Untimed hits still count.
    pub(super) fn from_window(count: usize, failures: usize, timings: &mut [i64]) -> Self {
        let mut stats = Self { count, failures, ..Self::default() };
        if count != 0 {
            stats.fail_rate = (failures as f64 * 1000.0 / count as f64).round() / 10.0;
        }
        if let Some(&latest) = timings.first() {
            let hits = timings.len();
            let total = timings.iter().copied().fold(0i64, i64::saturating_add);
            stats.latest_ms = Some(latest);
            stats.avg_ms = Some((total as f64 * 10.0 / hits as f64).round() / 10.0);
            stats.min_ms = timings.iter().min().copied();
            stats.max_ms = timings.iter().max().copied();
            stats.p99_ms = Some(*timings.select_nth_unstable((hits * 99).div_ceil(100) - 1).1);
        }
        stats
    }
}
