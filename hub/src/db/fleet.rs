//! Fleet inventory CRUD, anonymous registration window, host facts/GeoIP updates, and traffic billing counters.

use super::sql::*;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Months, NaiveDate, NaiveTime, TimeZone};
use tracing::{info, warn};

use super::models::{map_node_row, Node, NodePatch, Traffic, TrafficPatch};
use super::schema::{next_id, put_setting, setting, sha256_hex};
use super::{reported_text, Registration, SessionMeta};
use crate::calendar_zone::Zone;

impl Node {
    pub(crate) fn region(&self) -> &str {
        match self.country_pin.as_str() {
            "" => &self.country,
            pinned => pinned,
        }
    }

    // Renewal, alerts and both API projections use the same billing day.
    pub(crate) fn expiry_dates(&self, at: DateTime<Utc>, hub: &Zone) -> Option<(NaiveDate, NaiveDate)> {
        let end = self.expires_at.as_deref()?.parse().ok()?;
        Some((end, Zone::billing(&self.billing_timezone, hub).date(at)))
    }
}

fn reset_clock(seconds: u32) -> NaiveTime {
    NaiveTime::from_num_seconds_from_midnight_opt(seconds, 0).unwrap_or(NaiveTime::MIN)
}

fn billing_date(at: DateTime<Utc>, reset_time: u32, zone: &Zone) -> NaiveDate {
    let day = zone.date(at);
    if at < zone.instant(day.and_time(reset_clock(reset_time))) {
        day.pred_opt().unwrap_or(day)
    } else {
        day
    }
}

// Always start from the first of the month. Advancing a clamped February
// date directly would lose the requested reset day in March.
fn month_anchor(first: NaiveDate, reset_day: u32) -> NaiveDate {
    let day = reset_day.clamp(1, 31);
    NaiveDate::from_ymd_opt(first.year(), first.month(), day)
        .or_else(|| first.checked_add_months(Months::new(1))?.pred_opt())
        .unwrap_or(first)
}

fn month_start(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(NaiveDate::MIN)
}

fn period_start(today: NaiveDate, reset_day: u32) -> NaiveDate {
    let first = month_start(today);
    let anchor = month_anchor(first, reset_day);
    if today >= anchor {
        return anchor;
    }
    let previous = first.pred_opt().map(month_start).unwrap_or(NaiveDate::MIN);
    month_anchor(previous, reset_day)
}

fn next_reset(day: NaiveDate, reset_day: u32, reset_time: u32, zone: &Zone) -> i64 {
    let period = period_start(day, reset_day);
    let next = month_start(period).checked_add_months(Months::new(1)).unwrap_or(NaiveDate::MIN);
    zone.instant(month_anchor(next, reset_day).and_time(reset_clock(reset_time))).timestamp()
}

// All readers use the same seven adjacent counters. A display read skips
// expired buckets; an accounting read keeps them for the rollover decision.
impl Traffic {
    // A reset on one interface must not discard growth on the other.
    pub(crate) fn growth((rx, tx): (i64, i64), prior: (i64, i64)) -> (i64, i64) {
        (rx.saturating_sub(prior.0).max(0), tx.saturating_sub(prior.1).max(0))
    }

    fn active_period(row: &rusqlite::Row<'_>, start: usize, now: DateTime<Utc>, hub: &Zone) -> rusqlite::Result<String> {
        let tz: String = row.get(start + 2)?;
        Ok(Self::period(now, hub, row.get(start)?, row.get(start + 1)?, &tz))
    }

    fn period(now: DateTime<Utc>, hub: &Zone, day: u32, time: u32, tz: &str) -> String {
        let date = billing_date(now, time, &Zone::billing(tz, hub));
        period_start(date, day).to_string()
    }

    fn read(row: &rusqlite::Row<'_>, base: usize, active: Option<(&str, &str)>) -> rusqlite::Result<Self> {
        let stored: String = row.get(base + 4)?;
        let pair = |index: usize, current: bool| -> rusqlite::Result<(i64, i64)> {
            if current {
                Ok((row.get(index)?, row.get(index + 1)?))
            } else {
                Ok((0, 0))
            }
        };
        let (month_start, same_month, same_day) = match active {
            None => (stored, true, true),
            Some((period, today)) => {
                let same = period == stored;
                let current = if same { stored } else { period.to_owned() };
                (current, same, row.get::<_, String>(base + 7)? == today)
            }
        };
        let (month_rx, month_tx) = pair(base + 2, same_month)?;
        let (day_rx, day_tx) = pair(base + 5, same_day)?;
        Ok(Self {
            total_rx: row.get(base)?,
            total_tx: row.get(base + 1)?,
            month_rx,
            month_tx,
            month_start,
            day_rx,
            day_tx,
            next_reset: 0,
        })
    }

    fn book(&mut self, (rx, tx): (i64, i64), period: String, same_day: bool) {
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
}

struct TrafficRowState {
    prev_boot: String,
    baseline: (i64, i64),
    counters: Traffic,
    day_start: String,
    reset_day: u32,
    last_seen: i64,
    reset_time: u32,
    billing_tz: String,
    hub_tz: Option<String>,
}

impl TrafficRowState {
    fn delta(&self, node: i64, boot: &str, totals: (i64, i64), since: Option<i64>) -> (i64, i64) {
        match self.prev_boot.as_str() {
            "" => (0, 0),
            prev if prev == boot => Traffic::growth(totals, self.baseline),
            prev if prev.split('/').next() != boot.split('/').next()
                && since.is_some_and(|t| self.last_seen > 0 && t > self.last_seen) =>
            {
                info!("node {node} restarted while offline; booking counters since boot");
                totals
            }
            _ => {
                info!("node {node} boot_id changed; resetting baseline");
                (0, 0)
            }
        }
    }
}

fn load_or_heal_traffic_state(conn: &Connection, node_id: i64) -> Result<TrafficRowState> {
    let mut statement = conn.prepare_cached(
        "SELECT t.boot_id, t.last_rx, t.last_tx, t.total_rx, t.total_tx, t.month_rx, t.month_tx,
                t.month_start, t.day_rx, t.day_tx, t.day_start, n.traffic_reset_day, n.last_seen,
                n.traffic_reset_time, n.billing_timezone, (SELECT value FROM setting WHERE key = 'timezone')
         FROM traffic t JOIN node n ON n.id = t.node_id WHERE t.node_id = ?1",
    )?;
    let decode = |row: &rusqlite::Row<'_>| {
        Ok(TrafficRowState {
            prev_boot: row.get(0)?,
            baseline: (row.get(1)?, row.get(2)?),
            counters: Traffic::read(row, 3, None)?,
            day_start: row.get(10)?,
            reset_day: row.get(11)?,
            last_seen: row.get(12)?,
            reset_time: row.get(13)?,
            billing_tz: row.get(14)?,
            hub_tz: row.get(15)?,
        })
    };
    if let Some(state) = statement.query_row([node_id], decode).optional()? {
        return Ok(state);
    }
    // Repair only an existing node, then read the real database defaults.
    if conn.execute("INSERT OR IGNORE INTO traffic (node_id) SELECT id FROM node WHERE id = ?1", [node_id])? > 0 {
        warn!("node {node_id}: healed missing traffic row");
    }
    Ok(statement.query_row([node_id], decode)?)
}

fn check_registration_gate(conn: &Connection, token_hash: &str) -> Result<Option<Registration>> {
    let until = setting(conn, "register_until")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if crate::api::left_of(until, Utc::now().timestamp()) == 0 {
        return Ok(Some(Registration::Closed));
    }
    let stored = setting(conn, "register_key_hash")?.unwrap_or_default();
    if stored.is_empty() {
        return Ok(Some(Registration::Closed));
    }
    if !crate::auth::constant_eq(stored.as_bytes(), token_hash.as_bytes()) {
        return Ok(Some(Registration::WrongKey));
    }
    Ok(None)
}

impl super::Batch<'_> {
    pub fn touch_seen(&self, id: i64, ts: i64, [memory, swap, disk]: [Option<i64>; 3]) -> Result<()> {
        let sql = "UPDATE node SET last_seen = ?2, mem_total = COALESCE(?3, mem_total),
                   swap_total = COALESCE(?4, swap_total), disk_total = COALESCE(?5, disk_total)
                   WHERE id = ?1";
        self.prepare_cached(sql)?.execute((id, ts, memory, swap, disk))?;
        Ok(())
    }
}

pub(crate) enum MuteResult {
    Updated,
    NotFound,
    OutsideScope,
    MissingTime,
    NegativeTime,
}

// Single-row updates share the same binding order. The SQL, optional
// compare-and-set condition and parameter types stay together.
macro_rules! node_writes {
    ($($op:ident ($($arg:ident: $ty:ty),*) => $set:literal $(if $guard:literal)?;)+) => {
        $(pub fn $op(&self, id: i64, $($arg: $ty),*) -> Result<()> {
            let sql = concat!("UPDATE node SET ", $set, " WHERE id = ?1", $(" AND ", $guard)?);
            self.write_node(sql, (id, $($arg,)*)).map(drop)
        })+
    };
}

impl Db {
    node_writes! {
        set_expiry(date: &str) => "expires_at = ?2";
        set_down_since(ts: i64) => "down_since = ?2";
        set_ip_other(ip: &str) => "ip_other = ?2" if "ip_other <> ?2";
        set_country(cc: &str, source: &str) => "country = ?2" if "country_ip = ?3";
        set_ip_rir_country(cc: &str, source: &str) => "ip_rir_country = ?2" if "(country_ip = ?3 OR country_ip = '')";
        clear_ip_rir_country() => "ip_rir_country = ''";
    }

    /// Resolve the current group under the same writer lock as the mutation.
    /// Operators can only change mute_until; no general NodePatch enters this path.
    pub(crate) fn mute_as_operator(
        &self,
        actor: &SessionMeta,
        ids: &[i64],
        until: Option<i64>,
    ) -> Result<MuteResult> {
        self.commit_if(TransactionBehavior::Immediate, |result| matches!(result, MuteResult::Updated), |tx| {
            let selection = serde_json::to_string(ids)?;
            // A LEFT JOIN preserves missing IDs. Examine them in caller order
            // so an out-of-scope node and a missing node retain precedence.
            let mut scope = tx.prepare_cached(
                "SELECT n.group_name FROM json_each(?1) AS chosen
                 LEFT JOIN node AS n ON n.id = chosen.value ORDER BY chosen.key"
            )?;
            let mut rows = scope.query([&selection])?;
            while let Some(row) = rows.next()? {
                let Some(group) = row.get::<_, Option<String>>(0)? else {
                    return Ok(MuteResult::NotFound);
                };
                if !actor.allows_group(&group) {
                    return Ok(MuteResult::OutsideScope);
                }
            }
            let Some(until) = until else { return Ok(MuteResult::MissingTime) };
            if until < 0 {
                return Ok(MuteResult::NegativeTime);
            }
            let affected = tx.prepare_cached(
                "UPDATE node SET mute_until = ?2 WHERE id IN (SELECT value FROM json_each(?1))"
            )?.execute((&selection, until))?;
            Ok(if super::covers_selection(ids, affected) { MuteResult::Updated } else { MuteResult::NotFound })
        })
    }

    pub(crate) fn present_nodes(&self, ids: &[i64]) -> Result<Vec<i64>> {
        read_rows(
            &self.reader(),
            "SELECT n.id FROM json_each(?1) AS chosen JOIN node AS n ON n.id = chosen.value
             ORDER BY chosen.key",
            [serde_json::to_string(ids)?],
            |row| row.get(0),
        )
    }

    // Matrix and focus queries need group membership only, not host details.
    pub(crate) fn visible_node_ids(&self, viewer: &SessionMeta) -> Result<HashSet<i64>> {
        let conn = self.conn();
        let mut groups = conn.prepare_cached("SELECT id, group_name FROM node")?;
        let mut rows = groups.query([])?;
        let mut ids = HashSet::new();
        while let Some(row) = rows.next()? {
            if viewer.allows_group(row.get_ref(1)?.as_str()?) {
                ids.insert(row.get(0)?);
            }
        }
        Ok(ids)
    }

    // Existence checks must not decode a full node or open its sealed fields.
    pub(crate) fn contains_node(&self, id: i64) -> Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM node WHERE id = ?1)";
        Ok(self.conn().prepare_cached(sql)?.query_row([id], |row| row.get(0))?)
    }

    fn inventory(&self, query: &'static str, args: impl rusqlite::Params) -> Result<Vec<Node>> {
        read_rows(&self.conn(), query, args, |row| Ok(map_node_row(row, &self.keyring)))
    }

    pub fn nodes(&self) -> Result<Vec<Node>> {
        self.inventory(Node::ORDERED, [])
    }

    pub(crate) fn widget_nodes(&self) -> Result<Vec<(i64, String)>> {
        read_rows(&self.conn(), "SELECT id, name FROM node ORDER BY sort, id", [], |row| {
            Ok((row.get(0)?, row.get(1).unwrap_or_default()))
        })
    }

    pub(crate) fn billing_zones(&self) -> Result<Vec<(String, Option<String>)>> {
        let sql = "SELECT billing_timezone, name FROM node ORDER BY sort, id";
        read_rows(&self.conn(), sql, [], |row| Ok((row.get(0)?, Some(row.get(1)?))))
    }

    // Alerts include private nodes but do not use credentials or addresses.
    pub(crate) fn watch_nodes(&self) -> Result<Vec<Node>> {
        self.inventory(Node::WATCH, [])
    }

    // Both selectors are inclusive. An empty scope publishes every public
    // node, not an empty page. SQLite lower() and the API fold ASCII only.
    pub(crate) fn page_nodes(&self, ids: &[i64], groups: &str) -> Result<Vec<Node>> {
        let names: Vec<_> = groups.split(',').map(str::trim)
            .filter(|s| !s.is_empty()).map(str::to_ascii_lowercase).collect();
        let scope = (ids.is_empty() && names.is_empty(), serde_json::to_string(ids)?, serde_json::to_string(&names)?);
        self.inventory(Node::PAGE, scope)
    }

    /// The heartbeat only needs probe options, not the node token or host facts.
    pub(crate) fn probe_config(&self, id: i64) -> Result<Option<(String, i64)>> {
        let sql = "SELECT watch_targets, probe_extra FROM node WHERE id = ?1";
        read_optional(&self.conn(), sql, [id], |row| {
            Ok((row.get(0).unwrap_or_default(), row.get(1).unwrap_or_default()))
        })
    }

    pub(crate) fn alert_node(&self, id: i64) -> Result<Option<Node>> {
        let sql = "SELECT name, group_name, probe_extra, mute_until FROM node WHERE id = ?1";
        read_optional(&self.conn(), sql, [id], |row| Ok(Node {
            id,
            name: row.get(0).unwrap_or_default(),
            group: row.get(1).unwrap_or_default(),
            probe_extra: row.get(2).unwrap_or_default(),
            mute_until: row.get(3).unwrap_or_default(),
            ..Node::default()
        }))
    }

    pub fn node(&self, id: i64) -> Result<Option<Node>> {
        read_optional(&self.conn(), Node::BY_ID, [id], |row| Ok(map_node_row(row, &self.keyring)))
    }

    pub fn create_node(&self, node: &Node, token: &str) -> Result<i64> {
        self.create_record("node", |tx| self.insert_node(tx, node, token))
    }

    fn check_unique(conn: &Connection, digest: &str, owner: Option<i64>) -> Result<()> {
        const DUPLICATE: &str = "SELECT 1 FROM node WHERE token_hash = ?1 AND (?2 IS NULL OR id <> ?2)";
        if !digest.is_empty() && conn.prepare_cached(DUPLICATE)?.exists((digest, owner))? {
            anyhow::bail!("duplicate node token");
        }
        Ok(())
    }

    fn sealed_pair(&self, raw: &str) -> Result<(String, String)> {
        let hash = if raw.is_empty() { String::new() } else { sha256_hex(raw) };
        Ok((self.keyring.seal(raw)?, hash))
    }

    pub(crate) fn insert_node(&self, tx: &Transaction<'_>, node: &Node, token: &str) -> Result<i64> {
        let (sealed, digest) = self.sealed_pair(token)?;
        Self::check_unique(tx, &digest, None)?;
        let id = next_id(tx, "node")?;
        let generated = node.name.is_empty().then(|| format!("节点 {id}"));
        let name = generated.as_ref().unwrap_or(&node.name);
        tx.execute(
            "INSERT INTO node (id, name, token, sort, public, price, currency, billing_cycle, \
             expires_at, remark, traffic_limit, traffic_mode, traffic_reset_day, created_at, group_name, \
             traffic_reset_time, billing_timezone, traffic_base, mute_until, token_hash, watch_targets, probe_extra) \
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MIN(sort), 1) - 1 FROM node), ?4, ?5, ?6, ?7, \
             ?8, ?9, ?10, ?11, ?12, ?13, '', ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                id, name, sealed, node.public, node.price, node.currency, node.billing_cycle,
                node.expires_at, node.remark, node.traffic_limit, node.traffic_mode, node.traffic_reset_day,
                Utc::now().timestamp(), node.traffic_reset_time, node.billing_timezone, node.traffic_base,
                node.mute_until, digest, node.watch_targets, node.probe_extra,
            ],
        )?;
        if !node.group.is_empty() {
            Self::cluster_into_group(tx, &[id], &node.group)?;
            tx.execute("UPDATE node SET group_name = ?1 WHERE id = ?2", params![node.group, id])?;
        }
        tx.execute("INSERT INTO traffic (node_id) VALUES (?1)", [id])?;
        tx.execute(
            "INSERT INTO ping_node (task_id, node_id) SELECT id, ?1 FROM ping_task WHERE auto_join",
            [id],
        )?;
        Ok(id)
    }

    pub fn set_registration_window(&self, key: &str, until: i64) -> Result<()> {
        let (sealed, digest) = self.sealed_pair(key)?;
        self.publish_settings(|tx, updates| {
            let deadline = until.to_string();
            put_setting(tx, "register_key", &sealed)?;
            put_setting(tx, "register_key_hash", &digest)?;
            put_setting(tx, "register_until", &deadline)?;
            put_setting(tx, "register_used", "0")?;
            updates.push(("register_key".into(), key.to_owned()));
            updates.push(("register_until".into(), deadline));
            Ok(())
        })
    }

    pub fn register_node(&self, key: &str, node: &Node, token: &str) -> Result<Registration> {
        let digest = sha256_hex(key);
        if let Some(early) = check_registration_gate(&self.auth_reader(), &digest)? {
            return Ok(early);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(outcome) = check_registration_gate(&tx, &digest)? {
            return Ok(outcome);
        }
        let used: i64 = setting(&tx, "register_used")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        if used >= crate::api::REGISTER_LIMIT {
            return Ok(Registration::Full);
        }
        let id = self.insert_node(&tx, node, token)?;
        put_setting(&tx, "register_used", &(used + 1).to_string())?;
        self.commit_issued(tx, "node", id)?;
        Ok(Registration::Created)
    }

    pub fn touch_seen(&self, id: i64, ts: i64, capacities: [Option<i64>; 3]) -> Result<()> {
        self.batched()?.touch_seen(id, ts, capacities)
    }

    #[cfg(test)]
    pub fn update_node(&self, id: i64, patch: &NodePatch) -> Result<bool> {
        self.update_nodes(&[id], patch)
    }

    pub fn update_nodes(&self, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        self.commit_if(TransactionBehavior::Deferred, |&changed| changed, |tx| {
            Self::update_nodes_in(tx, ids, patch)
        })
    }

    pub(crate) fn update_nodes_in(tx: &Transaction<'_>, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        if let Some(group) = patch.group.as_deref().filter(|g| !g.is_empty()) {
            Self::cluster_into_group(tx, ids, group)?;
        }
        patch.apply(tx, ids)
    }

    fn cluster_into_group(tx: &Transaction<'_>, ids: &[i64], target_group: &str) -> Result<()> {
        let selected: HashSet<_> = ids.iter().copied().collect();
        let mut ordered = tx.prepare_cached("SELECT id, group_name FROM node ORDER BY sort, id")?;
        let mut kept = Vec::new();
        let mut moving = Vec::with_capacity(selected.len());
        let mut target_end = None;
        let mut origin = None::<String>;
        let mut rows = ordered.query([])?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let group = row.get_ref(1)?.as_str()?;
            if selected.contains(&id) && group != target_group {
                let common = origin.get_or_insert_with(|| group.to_owned());
                if common != group {
                    common.clear();
                }
                moving.push(id);
            } else {
                kept.push(id);
                if group == target_group {
                    target_end = Some(kept.len());
                }
            }
        }
        let Some(origin) = origin else { return Ok(()) };
        // Only the potential whole-group rename needs a second lookup.
        // The ordinary move keeps two ID lists and one shared name.
        if target_end.is_none() && !origin.is_empty() {
            let count: i64 = tx.query_row("SELECT count(*) FROM node WHERE group_name = ?1", [origin], |r| r.get(0))?;
            if count == moving.len() as i64 {
                return Ok(());
            }
        }
        let at = target_end.unwrap_or(kept.len());
        kept.splice(at..at, moving);
        Self::store_order(tx, "node", &kept)
    }

    fn write_node(&self, sql: &'static str, values: impl rusqlite::Params) -> Result<bool> {
        let affected = self.conn().prepare_cached(sql)?.execute(values)?;
        Ok(affected != 0)
    }

    pub fn set_node_rbl(&self, id: i64, rbl_hits: &str, checked_at: i64) -> Result<bool> {
        self.write_node(
            "UPDATE node SET rbl_hits = ?2, rbl_checked_at = ?3 WHERE id = ?1",
            (id, rbl_hits, checked_at),
        )
    }

    pub fn reorder_nodes(&self, ids: &[i64]) -> Result<()> {
        self.reorder_table("node", ids)
    }

    pub fn reorder_ping_tasks(&self, ids: &[i64]) -> Result<()> {
        self.reorder_table("ping_task", ids)
    }

    fn reorder_table(&self, table: &str, ids: &[i64]) -> Result<()> {
        let distinct: HashSet<i64> = ids.iter().copied().collect();
        if distinct.len() != ids.len() {
            refuse!("排序里有重复的条目");
        }
        self.write(TransactionBehavior::Deferred, |tx| {
            let total: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            if total as usize != ids.len() {
                refuse!("列表已在别处改动，刷新后再排序");
            }
            Self::store_order(tx, table, ids)
        })
    }

    fn store_order(tx: &Transaction<'_>, table: &str, ids: &[i64]) -> Result<()> {
        let sql = format!(
            "UPDATE {table} SET sort = chosen.key FROM json_each(?1) AS chosen
             WHERE {table}.id = chosen.value"
        );
        let count = tx.prepare_cached(&sql)?.execute([serde_json::to_string(ids)?])?;
        if count != ids.len() {
            refuse!("列表已在别处改动，刷新后再排序");
        }
        Ok(())
    }

    pub fn delete_node(&self, id: i64) -> Result<bool> {
        Ok(self.delete_nodes(&[id])? != 0)
    }

    pub fn delete_nodes(&self, ids: &[i64]) -> Result<usize> {
        self.write(TransactionBehavior::Deferred, |tx| {
            let selection = serde_json::to_string(ids)?;
            let execute = |sql| tx.prepare_cached(sql)?.execute([&selection]);
            execute("DELETE FROM ping_record WHERE node_id IN (SELECT value FROM json_each(?1))")?;
            execute("UPDATE push_check SET node_id = NULL WHERE node_id IN (SELECT value FROM json_each(?1))")?;
            Ok(execute("DELETE FROM node WHERE id IN (SELECT value FROM json_each(?1))")?)
        })
    }

    pub fn reset_token(&self, id: i64, token: &str) -> Result<bool> {
        let (sealed, digest) = self.sealed_pair(token)?;
        let writer = self.conn();
        Self::check_unique(&writer, &digest, Some(id))?;
        let sql = "UPDATE node SET token = ?2, token_hash = ?3 WHERE id = ?1";
        Ok(writer.execute(sql, (id, sealed, digest))? > 0)
    }

    pub fn node_by_token(&self, token: &str) -> Result<Option<i64>> {
        if token.is_empty() {
            return Ok(None);
        }
        let want = sha256_hex(token);
        let found: Option<(i64, String)> = self
            .conn()
            .prepare_cached("SELECT id, token_hash FROM node WHERE token_hash = ?1")?
            .query_row([&want], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(found
            .filter(|(_, stored)| crate::auth::constant_eq(stored.as_bytes(), want.as_bytes()))
            .map(|(id, _)| id))
    }

    pub fn save_facts(&self, id: i64, facts: &Value, ip: &str, source: &str) -> Result<bool> {
        let text = |k: &str| reported_text(facts.get(k).and_then(Value::as_str).unwrap_or(""), 128);
        let num = |k: &str| facts.get(k).and_then(Value::as_i64).unwrap_or(0);
        let conn = self.conn();
        conn.execute(
            "UPDATE node SET hostname = ?2, os = ?3, kernel = ?4, arch = ?5, virt = ?6, \
             cpu_name = ?7, cpu_cores = ?8, agent_version = ?9, ip = ?10, ipv4 = ?11, ipv6 = ?12, country_ip = ?13, \
             country = CASE WHEN country_ip = ?13 THEN country WHEN country_prev_ip = ?13 THEN country_prev ELSE '' END, \
             ip_rir_country = CASE WHEN country_ip = ?13 THEN ip_rir_country ELSE '' END, \
             country_prev_ip = CASE WHEN country_ip = ?13 OR country = '' THEN country_prev_ip ELSE country_ip END, \
             country_prev = CASE WHEN country_ip = ?13 OR country = '' THEN country_prev ELSE country END WHERE id = ?1",
            params![
                id, text("hostname"), text("os"), text("kernel"), text("arch"), text("virt"),
                text("cpu_name"), num("cpu_cores"), text("agent_version"), ip, text("ipv4"), text("ipv6"), source,
            ],
        )?;
        let empty: bool = conn.query_row("SELECT country = '' FROM node WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(empty && !source.is_empty())
    }

    pub fn country_owed(&self, id: i64, source: &str) -> Result<bool> {
        let sql = "SELECT country = '' FROM node WHERE id = ?1 AND country_ip = ?2";
        Ok(read_optional(&self.current(), sql, (id, source), |row| row.get(0))?.unwrap_or(false))
    }

    pub fn force_set_ip_rir_country(&self, id: i64, cc: &str, source: &str) -> Result<bool> {
        let sql = "UPDATE node SET ip_rir_country = ?2, country_ip = ?3 WHERE id = ?1";
        self.write_node(sql, (id, cc, source))
    }

    pub fn all_traffic(&self) -> HashMap<i64, Traffic> {
        let hub = self.hub_zone();
        let conn = self.conn();
        let now = Utc::now();
        let today = hub.date(now).to_string();
        let mut counters = HashMap::new();
        let sql = "SELECT t.node_id, t.total_rx, t.total_tx, t.month_rx, t.month_tx, t.month_start,
                          t.day_rx, t.day_tx, t.day_start, n.traffic_reset_day, n.traffic_reset_time,
                          n.billing_timezone FROM traffic t JOIN node n ON n.id = t.node_id";
        if let Ok(mut query) = conn.prepare_cached(sql) {
            // Consecutive nodes usually share a calendar. Keep one result for
            // this read only, never across a time-zone change or a rollover.
            let mut last = None;
            let mut period = String::new();
            let rows = query.query_map([], |row| {
                let calendar: (u32, u32, String) = (row.get(9)?, row.get(10)?, row.get(11)?);
                if last.as_ref() != Some(&calendar) {
                    period = Traffic::period(now, &hub, calendar.0, calendar.1, &calendar.2);
                    last = Some(calendar);
                }
                Ok((row.get(0)?, Traffic::read(row, 1, Some((&period, &today)))?))
            });
            if let Ok(rows) = rows {
                counters.extend(rows.flatten());
            }
        }
        counters
    }

    #[cfg(test)]
    pub fn stored_traffic(&self, node_id: i64) -> Traffic {
        self.conn()
            .query_row(
                "SELECT total_rx, total_tx, month_rx, month_tx, month_start, day_rx, day_tx
                 FROM traffic WHERE node_id = ?1",
                [node_id],
                |row| Traffic::read(row, 0, None),
            )
            .expect("traffic row exists")
    }

    pub fn accumulate(
        &self,
        node_id: i64,
        boot_id: &str,
        (rx, tx): (i64, i64),
        at: DateTime<impl TimeZone>,
        booted: Option<i64>,
    ) -> Result<Traffic> {
        let at_utc = at.with_timezone(&Utc);
        let conn = self.batched()?;
        let st = load_or_heal_traffic_state(&conn, node_id)?;
        let hub = Zone::hub(st.hub_tz.as_deref());
        let billing_zone = Zone::billing(&st.billing_tz, &hub);

        let delta = st.delta(node_id, boot_id, (rx, tx), booted);
        let mut totals = st.counters;
        let now = Utc::now();
        // Delayed reports may advance a bucket, never move it back unless
        // the stored boundary itself is in the future.
        let clamp = |stored: &str, sample: NaiveDate, today| match stored.parse::<NaiveDate>() {
            Ok(date) if date <= today => date.max(sample),
            _ => sample,
        };
        let bill_on = |instant| billing_date(instant, st.reset_time, &billing_zone);
        let sample_day = bill_on(at_utc);
        let billed = clamp(&totals.month_start, sample_day, bill_on(now));
        let day = clamp(&st.day_start, hub.date(at_utc), hub.date(now)).to_string();
        totals.book(delta, period_start(billed, st.reset_day).to_string(), st.day_start == day);

        let sql = "UPDATE traffic SET boot_id = ?2, last_rx = ?3, last_tx = ?4,
                   total_rx = ?5, total_tx = ?6, month_rx = ?7, month_tx = ?8, month_start = ?9,
                   day_rx = ?10, day_tx = ?11, day_start = ?12 WHERE node_id = ?1";
        conn.prepare_cached(sql)?.execute((
            node_id, boot_id, rx, tx, totals.total_rx, totals.total_tx,
            totals.month_rx, totals.month_tx, &totals.month_start, totals.day_rx, totals.day_tx, day,
        ))?;
        totals.next_reset = next_reset(sample_day, st.reset_day, st.reset_time, &billing_zone);
        Ok(totals)
    }

    pub fn set_traffic(&self, node_id: i64, patch: &TrafficPatch) -> Result<bool> {
        let hub = self.hub_zone();
        let conn = self.conn();
        let schedule = read_optional(
            &conn,
            "SELECT traffic_reset_day, traffic_reset_time, billing_timezone FROM node WHERE id = ?1",
            [node_id],
            |row| Traffic::active_period(row, 0, Utc::now(), &hub),
        )?;
        let Some(period) = schedule else { return Ok(false) };
        conn.execute("INSERT OR IGNORE INTO traffic (node_id) VALUES (?1)", [node_id])?;
        conn.execute(
            "UPDATE traffic
             SET total_rx = COALESCE(?2, total_rx),
                 total_tx = COALESCE(?3, total_tx),
                 month_rx = COALESCE(?4, CASE WHEN month_start = ?6 THEN month_rx ELSE 0 END),
                 month_tx = COALESCE(?5, CASE WHEN month_start = ?6 THEN month_tx ELSE 0 END),
                 month_start = ?6
             WHERE node_id = ?1",
            params![node_id, patch.total_rx, patch.total_tx, patch.month_rx, patch.month_tx, period],
        )?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;

    #[test]
    fn page_scope_unions_names_and_ids_without_exposing_private_rows() -> Result<()> {
        let db = Db::memory();
        let add = |group: &str, public| db.create_node(&Node {
            group: group.into(), public, name: group.into(), ..Node::default()
        }, &format!("key-{group}"));
        let east = add("East", true)?;
        let west = add("West", true)?;
        let hidden = add("east", false)?;
        let north = add("Ä", true)?;
        db.reorder_nodes(&[north, west, hidden, east])?;
        let select = |ids: &[i64], groups| -> Result<Vec<i64>> {
            let rows = db.page_nodes(ids, groups)?;
            assert!(rows.iter().all(|node| node.public && node.token.is_empty()));
            Ok(rows.into_iter().map(|row| row.id).collect())
        };
        assert_eq!(select(&[hidden, west, east, west], " EAST , east, ä ")?, [west, east]);
        assert_eq!(select(&[west], "eAst")?, [west, east]);
        assert_eq!(select(&[], " , ")?, [north, west, east]);
        assert!(select(&[hidden], "none")?.is_empty());
        Ok(())
    }

    #[test]
    fn missing_batch_member_rolls_back_earlier_edits() -> Result<()> {
        let db = Db::memory();
        let id = db.seed_node("original", false, "batch-rollback");
        let patch = NodePatch { name: Some("renamed".into()), ..NodePatch::default() };
        assert!(!db.update_nodes(&[id, id + 1], &patch)?);
        assert_eq!(db.node(id)?.unwrap().name, "original");
        assert!(db.update_nodes(&[id], &patch)?);
        assert_eq!(db.node(id)?.unwrap().name, "renamed");
        Ok(())
    }

    #[test]
    fn editable_node_columns_round_trip_without_overwriting_host_facts() -> Result<()> {
        let db = Db::memory();
        let id = db.create_node(&Node::default(), "persisted")?;
        let data = serde_json::json!({
            "name": "east", "public": true, "price": 22.5, "currency": "EUR",
            "billing_cycle": "yearly", "expires_at": "2029-03-04", "remark": "internal",
            "public_remark": "external", "traffic_limit": 420, "traffic_base": 1000,
            "traffic_mode": "max", "traffic_reset_day": 23, "traffic_reset_time": 3600,
            "billing_timezone": "Asia/Hong_Kong", "notify": true, "group": "pool",
            "country_pin": "DE", "ipv4_pin": "192.0.2.4", "ipv6_pin": "2001:db8::1",
            "mute_until": 1750000000, "watch_targets": "web", "probe_extra": 7
        });
        assert!(db.update_node(id, &serde_json::from_value(data.clone())?)?);
        let stored = serde_json::to_value(db.nodes()?.remove(0))?;
        for (field, expected) in data.as_object().unwrap() {
            assert_eq!(&stored[field], expected, "{field}");
        }
        let clear = serde_json::json!({"expires_at": null, "token": "ignored", "mem_total": 9});
        assert!(db.update_node(id, &serde_json::from_value(clear)?)?);
        let actual = db.node(id)?.unwrap();
        assert_eq!(actual.expires_at, None);
        assert_eq!(actual.token, "persisted");
        assert_eq!(actual.mem_total, 0);
        assert_eq!(actual.name, "east");
        Ok(())
    }

    #[test]
    fn unsuccessful_insert_does_not_publish_an_allocation() {
        let db = Db::memory();
        let first = db.create_node(&Node::default(), "first").unwrap();
        db.execute_for_test(
            "CREATE TEMP TRIGGER cancel_traffic BEFORE INSERT ON traffic
             BEGIN SELECT RAISE(ABORT, 'allocation interrupted'); END;",
        );
        assert!(db.create_node(&Node::default(), "second").is_err());
        assert_eq!(db.get("node_id_issued"), Some(first.to_string()));
        assert_eq!(db.auth_setting("node_id_issued").unwrap(), Some(first.to_string()));
        assert_eq!(db.nodes().unwrap().len(), 1);
        db.execute_for_test("DROP TRIGGER cancel_traffic");
        let next = db.create_node(&Node::default(), "second").unwrap();
        assert_eq!(next, first + 1);
        assert_eq!(db.get("node_id_issued"), Some(next.to_string()));
    }

    #[test]
    fn failed_batch_deletion_keeps_nodes_and_ping_history() {
        let db = Db::memory();
        let a = db.seed_node("first", false, "one");
        let b = db.seed_node("last", false, "two");
        db.execute_for_test(&format!(
            "INSERT INTO ping_record VALUES ({a}, 7, 180, 5);
             CREATE TEMP TRIGGER interrupt BEFORE DELETE ON node
             WHEN OLD.id = {b} BEGIN SELECT RAISE(ABORT, 'cancel delete'); END;"
        ));
        assert!(db.delete_nodes(&[a, b]).is_err());
        assert_eq!(db.present_nodes(&[b, 999, a]).unwrap(), [b, a]);
        let history = || db.conn()
            .query_row("SELECT COUNT(*) FROM ping_record", [], |row| row.get::<_, i64>(0))
            .unwrap();
        assert_eq!(history(), 1);
        db.execute_for_test("DROP TRIGGER interrupt");
        assert_eq!(db.delete_nodes(&[a, b, 999]).unwrap(), 2);
        assert!(db.present_nodes(&[a, b]).unwrap().is_empty());
        assert_eq!(history(), 0);
    }

    #[test]
    fn billing_period_clamps_short_months_and_respects_reset_time() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        assert_eq!(period_start(d("2026-02-28"), 31), d("2026-02-28"));
        assert_eq!(period_start(d("2026-02-27"), 31), d("2026-01-31"));
        assert_eq!(period_start(d("2026-01-14"), 15), d("2025-12-15"));

        let utc = Zone::hub(Some("UTC"));
        let ts_before = Utc.with_ymd_and_hms(2026, 3, 10, 7, 59, 0).unwrap();
        let ts_at = Utc.with_ymd_and_hms(2026, 3, 10, 8, 0, 0).unwrap();
        assert_eq!(billing_date(ts_before, 8 * 3_600, &utc), d("2026-03-09"));
        assert_eq!(billing_date(ts_at, 8 * 3_600, &utc), d("2026-03-10"));
        let march = Utc.with_ymd_and_hms(2028, 3, 31, 8, 0, 0).unwrap();
        assert_eq!(next_reset(d("2028-02-29"), 31, 8 * 3600, &utc), march.timestamp());
    }

    #[test]
    fn traffic_accumulates_handles_reboots_and_billing_rollover() {
        let db = Db::memory();
        let id = db.seed_node("vps", false, "tok-1");
        let t0 = Utc.with_ymd_and_hms(2026, 4, 10, 10, 0, 0).unwrap();
        let first = db.accumulate(id, "bootA", (1_000, 500), t0, None).unwrap();
        assert_eq!((first.total_rx, first.total_tx), (0, 0));

        let second = db.accumulate(id, "bootA", (1_400, 900), t0 + chrono::Duration::seconds(60), None).unwrap();
        assert_eq!((second.total_rx, second.total_tx, second.month_rx), (400, 400, 400));

        // Counter rollback under same boot_id adds 0 rather than decreasing.
        let rolled = db.accumulate(id, "bootA", (200, 100), t0 + chrono::Duration::seconds(120), None).unwrap();
        assert_eq!((rolled.total_rx, rolled.total_tx), (400, 400));

        // Unseen reboot after last_seen books counters since boot.
        db.touch_seen(id, t0.timestamp() + 120, [None; 3]).unwrap();
        let rebooted = db
            .accumulate(id, "bootB", (300, 150), t0 + chrono::Duration::seconds(240), Some(t0.timestamp() + 180))
            .unwrap();
        assert_eq!((rebooted.total_rx, rebooted.total_tx), (700, 550));
    }

    #[test]
    fn node_facts_cache_previous_country_and_token_lookup_is_constant_time() {
        let db = Db::memory();
        let id = db.seed_node("hk", false, "secret-token");
        assert_eq!(db.node_by_token("secret-token").unwrap(), Some(id));
        assert_eq!(db.node_by_token("wrong").unwrap(), None);

        assert!(db.save_facts(id, &serde_json::json!({"os": "Debian <12>"}), "1.2.3.4", "1.2.3.4").unwrap());
        assert_eq!(db.node(id).unwrap().unwrap().os, "Debian 12");
        db.set_country(id, "HK", "1.2.3.4").unwrap();
        assert!(!db.country_owed(id, "1.2.3.4").unwrap());

        // Switching to a second IP clears country, switching back restores HK from country_prev without lookup.
        assert!(db.save_facts(id, &serde_json::json!({}), "5.6.7.8", "5.6.7.8").unwrap());
        assert!(!db.save_facts(id, &serde_json::json!({}), "1.2.3.4", "1.2.3.4").unwrap());
        assert_eq!(db.node(id).unwrap().unwrap().country, "HK");

        assert!(db.reset_token(id, "rotated-token").unwrap());
        assert_eq!(db.node_by_token("secret-token").unwrap(), None);
        assert_eq!(db.node_by_token("rotated-token").unwrap(), Some(id));

        let _ = Local::now();
    }
}
