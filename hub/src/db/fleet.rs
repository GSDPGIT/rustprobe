//! Fleet inventory CRUD, anonymous registration window, host facts/GeoIP updates, and traffic billing counters.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;
use tracing::{info, warn};

use super::{read_optional, read_rows};
use super::models::{map_node_row, Node, NodePatch, Traffic, TrafficPatch, NODE_SELECT_COLS};
use super::schema::{next_id, put_setting, setting, sha256_hex};
use super::{reported_text, Db, Registration, SessionMeta};
use crate::zone::Zone;

/// Computes the billing calendar date for `at` in `zone`, stepping back a day before `reset_time`.
pub fn billing_date(at: DateTime<Utc>, reset_time: u32, zone: &Zone) -> NaiveDate {
    let day = zone.date(at);
    let cutoff = NaiveTime::from_num_seconds_from_midnight_opt(reset_time, 0).unwrap_or(NaiveTime::MIN);
    if at < zone.instant(day.and_time(cutoff)) {
        day.pred_opt().unwrap_or(day)
    } else {
        day
    }
}

fn clamp_day_in_month(year: i32, month: u32, reset_day: u32) -> NaiveDate {
    let (next_y, next_m) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let max_day = NaiveDate::from_ymd_opt(next_y, next_m, 1)
        .and_then(|d| d.pred_opt())
        .map_or(28, |d| d.day());
    let target = reset_day.clamp(1, 31).min(max_day);
    NaiveDate::from_ymd_opt(year, month, target)
        .or_else(|| NaiveDate::from_ymd_opt(year, month, 1))
        .unwrap_or(NaiveDate::MIN)
}

/// Returns the start date of the billing period containing `today`.
pub fn period_start(today: NaiveDate, reset_day: u32) -> NaiveDate {
    let anchor = clamp_day_in_month(today.year(), today.month(), reset_day);
    if today >= anchor {
        return anchor;
    }
    let (prev_y, prev_m) = if today.month() == 1 {
        (today.year() - 1, 12)
    } else {
        (today.year(), today.month() - 1)
    };
    clamp_day_in_month(prev_y, prev_m, reset_day)
}

/// Returns the UTC instant at which the next billing period begins after `at`.
pub fn next_reset(at: DateTime<Utc>, reset_day: u32, reset_time: u32, zone: &Zone) -> DateTime<Utc> {
    let current = period_start(billing_date(at, reset_time, zone), reset_day);
    let (ny, nm) = if current.month() == 12 {
        (current.year() + 1, 1)
    } else {
        (current.year(), current.month() + 1)
    };
    let cutoff = NaiveTime::from_num_seconds_from_midnight_opt(reset_time, 0).unwrap_or(NaiveTime::MIN);
    zone.instant(clamp_day_in_month(ny, nm, reset_day).and_time(cutoff))
}

struct TrafficRowState {
    prev_boot: String,
    last_rx: i64,
    last_tx: i64,
    total_rx: i64,
    total_tx: i64,
    month_rx: i64,
    month_tx: i64,
    month_start: String,
    day_rx: i64,
    day_tx: i64,
    day_start: String,
    reset_day: u32,
    last_seen: i64,
    reset_time: u32,
    billing_tz: String,
    hub_tz: Option<String>,
}

fn load_or_heal_traffic_state(conn: &Connection, node_id: i64) -> Result<TrafficRowState> {
    let found = conn
        .prepare_cached(
            "SELECT t.boot_id, t.last_rx, t.last_tx, t.total_rx, t.total_tx, t.month_rx, t.month_tx, \
             t.month_start, t.day_rx, t.day_tx, t.day_start, n.traffic_reset_day, n.last_seen, \
             n.traffic_reset_time, n.billing_timezone, (SELECT value FROM setting WHERE key = 'timezone') \
             FROM traffic t JOIN node n ON n.id = t.node_id WHERE t.node_id = ?1",
        )?
        .query_row([node_id], |r| {
            Ok(TrafficRowState {
                prev_boot: r.get(0)?, last_rx: r.get(1)?, last_tx: r.get(2)?,
                total_rx: r.get(3)?, total_tx: r.get(4)?, month_rx: r.get(5)?, month_tx: r.get(6)?,
                month_start: r.get(7)?, day_rx: r.get(8)?, day_tx: r.get(9)?, day_start: r.get(10)?,
                reset_day: r.get(11)?, last_seen: r.get(12)?, reset_time: r.get(13)?,
                billing_tz: r.get(14)?, hub_tz: r.get(15)?,
            })
        })
        .optional()?;
    if let Some(state) = found { return Ok(state); }
    let (reset_day, last_seen, reset_time, billing_tz, hub_tz) = conn
        .prepare_cached(
            "SELECT n.traffic_reset_day, n.last_seen, n.traffic_reset_time, n.billing_timezone, \
             (SELECT value FROM setting WHERE key = 'timezone') FROM node n WHERE n.id = ?1",
        )?
        .query_row([node_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
    conn.prepare_cached("INSERT OR IGNORE INTO traffic (node_id) VALUES (?1)")?.execute([node_id])?;
    warn!("node {node_id}: healed missing traffic row");
    Ok(TrafficRowState {
        prev_boot: String::new(), last_rx: 0, last_tx: 0, total_rx: 0, total_tx: 0,
        month_rx: 0, month_tx: 0, month_start: String::new(), day_rx: 0, day_tx: 0,
        day_start: String::new(), reset_day, last_seen, reset_time, billing_tz, hub_tz,
    })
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

pub(crate) enum MuteResult {
    Updated,
    NotFound,
    OutsideScope,
    MissingTime,
    NegativeTime,
}

impl Db {
    /// Resolve the current group under the same writer lock as the mutation.
    /// Operators can only change mute_until; no general NodePatch enters this path.
    pub(crate) fn mute_as_operator(
        &self,
        actor: &SessionMeta,
        ids: &[i64],
        until: Option<i64>,
    ) -> Result<MuteResult> {
        let mut writer = self.conn();
        let tx = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut group = tx.prepare_cached("SELECT group_name FROM node WHERE id = ?1")?;
            for id in ids {
                let name: Option<String> = group.query_row([id], |row| row.get(0)).optional()?;
                let Some(name) = name else { return Ok(MuteResult::NotFound) };
                if !actor.allows_group(&name) {
                    return Ok(MuteResult::OutsideScope);
                }
            }
        }
        let Some(until) = until else { return Ok(MuteResult::MissingTime) };
        if until < 0 {
            return Ok(MuteResult::NegativeTime);
        }
        {
            let mut update = tx.prepare_cached("UPDATE node SET mute_until = ?2 WHERE id = ?1")?;
            for id in ids {
                if update.execute([*id, until])? != 1 {
                    return Ok(MuteResult::NotFound);
                }
            }
        }
        tx.commit()?;
        Ok(MuteResult::Updated)
    }

    pub(crate) fn present_nodes(&self, ids: &[i64]) -> Result<Vec<i64>> {
        let reader = self.reader();
        let mut lookup = reader.prepare_cached("SELECT 1 FROM node WHERE id = ?1")?;
        let mut found = Vec::with_capacity(ids.len());
        for &id in ids {
            if lookup.exists([id])? {
                found.push(id);
            }
        }
        Ok(found)
    }

    pub fn nodes(&self) -> Result<Vec<Node>> {
        let sql = format!("SELECT {NODE_SELECT_COLS} FROM node ORDER BY sort, id");
        read_rows(&self.conn(), &sql, [], |row| Ok(map_node_row(row, &self.keyring)))
    }

    pub fn node(&self, id: i64) -> Result<Option<Node>> {
        let sql = format!("SELECT {NODE_SELECT_COLS} FROM node WHERE id = ?1");
        read_optional(&self.conn(), &sql, [id], |row| Ok(map_node_row(row, &self.keyring)))
    }

    pub fn create_node(&self, node: &Node, token: &str) -> Result<i64> {
        self.create_record("node", |tx| self.insert_node(tx, node, token))
    }

    pub(crate) fn insert_node(&self, tx: &Transaction<'_>, node: &Node, token: &str) -> Result<i64> {
        let sealed = self.keyring.seal(token)?;
        let digest = if token.is_empty() { String::new() } else { sha256_hex(token) };
        if !digest.is_empty() {
            let duplicate: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM node WHERE token_hash = ?1)",
                [&digest],
                |r| r.get(0),
            )?;
            anyhow::ensure!(!duplicate, "duplicate node token");
        }
        let id = next_id(tx, "node")?;
        tx.execute(
            "INSERT INTO node (id, name, token, sort, public, price, currency, billing_cycle, \
             expires_at, remark, traffic_limit, traffic_mode, traffic_reset_day, created_at, group_name, \
             traffic_reset_time, billing_timezone, traffic_base, mute_until, token_hash, watch_targets, probe_extra) \
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MIN(sort), 1) - 1 FROM node), ?4, ?5, ?6, ?7, \
             ?8, ?9, ?10, ?11, ?12, ?13, '', ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                id, node.name, sealed, node.public, node.price, node.currency, node.billing_cycle,
                node.expires_at, node.remark, node.traffic_limit, node.traffic_mode, node.traffic_reset_day,
                Utc::now().timestamp(), node.traffic_reset_time, node.billing_timezone, node.traffic_base,
                node.mute_until, digest, node.watch_targets, node.probe_extra,
            ],
        )?;
        if !node.group.is_empty() {
            Self::cluster_into_group(tx, &[id], &node.group)?;
            tx.execute("UPDATE node SET group_name = ?1 WHERE id = ?2", params![node.group, id])?;
        }
        if node.name.is_empty() {
            tx.execute("UPDATE node SET name = ?1 WHERE id = ?2", params![format!("节点 {id}"), id])?;
        }
        tx.execute("INSERT INTO traffic (node_id) VALUES (?1)", [id])?;
        tx.execute(
            "INSERT INTO ping_node (task_id, node_id) SELECT id, ?1 FROM ping_task WHERE auto_join",
            [id],
        )?;
        Ok(id)
    }

    pub fn set_registration_window(&self, key: &str, until: i64) -> Result<()> {
        let sealed = self.keyring.seal(key)?;
        let digest = if key.is_empty() { String::new() } else { sha256_hex(key) };
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        put_setting(&tx, "register_key", &sealed)?;
        put_setting(&tx, "register_key_hash", &digest)?;
        put_setting(&tx, "register_until", &until.to_string())?;
        put_setting(&tx, "register_used", "0")?;
        tx.commit()?;
        let mut cache = self.settings.write().unwrap_or_else(|e| e.into_inner());
        cache.insert("register_key".to_owned(), key.to_owned());
        cache.insert("register_until".to_owned(), until.to_string());
        Ok(())
    }

    pub fn register_node(&self, key: &str, node: &Node, token: &str) -> Result<Registration> {
        let digest = sha256_hex(key);
        if let Some(early) = check_registration_gate(&self.auth_reader(), &digest)? {
            return Ok(early);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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

    pub fn touch_seen(&self, id: i64, ts: i64, metrics: &Value) -> Result<()> {
        let cap = |k: &str| metrics.get(k).and_then(Value::as_i64);
        self.batched()?
            .prepare_cached(
                "UPDATE node SET last_seen = ?2, mem_total = COALESCE(?3, mem_total),
                                 swap_total = COALESCE(?4, swap_total), disk_total = COALESCE(?5, disk_total)
                 WHERE id = ?1",
            )?
            .execute(params![id, ts, cap("mem_total"), cap("swap_total"), cap("disk_total")])?;
        Ok(())
    }

    pub fn update_node(&self, id: i64, patch: &NodePatch) -> Result<bool> {
        self.update_nodes(&[id], patch)
    }

    pub fn update_nodes(&self, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !Self::update_nodes_in(&tx, ids, patch)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn update_nodes_in(tx: &Transaction<'_>, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        if let Some(group) = patch.group.as_deref().filter(|g| !g.is_empty()) {
            Self::cluster_into_group(tx, ids, group)?;
        }
        let mut stmt = tx.prepare(
            "UPDATE node SET name = COALESCE(?2, name), public = COALESCE(?3, public), \
             price = COALESCE(?4, price), currency = COALESCE(?5, currency), billing_cycle = COALESCE(?6, billing_cycle), \
             expires_at = CASE WHEN ?7 THEN ?8 ELSE expires_at END, remark = COALESCE(?9, remark), \
             traffic_limit = COALESCE(?10, traffic_limit), traffic_mode = COALESCE(?11, traffic_mode), \
             traffic_reset_day = COALESCE(?12, traffic_reset_day), notify = COALESCE(?13, notify), \
             country_pin = COALESCE(?14, country_pin), ipv4_pin = COALESCE(?15, ipv4_pin), ipv6_pin = COALESCE(?16, ipv6_pin), \
             group_name = COALESCE(?17, group_name), public_remark = COALESCE(?18, public_remark), \
             traffic_reset_time = COALESCE(?19, traffic_reset_time), billing_timezone = COALESCE(?20, billing_timezone), \
             traffic_base = COALESCE(?21, traffic_base), mute_until = COALESCE(?22, mute_until), \
             watch_targets = COALESCE(?23, watch_targets), probe_extra = COALESCE(?24, probe_extra) WHERE id = ?1",
        )?;
        let expiry_val = patch.expires_at.as_ref().and_then(|inner| inner.as_deref());
        for &id in ids {
            let changed = stmt.execute(params![
                id, patch.name, patch.public, patch.price, patch.currency, patch.billing_cycle,
                patch.expires_at.is_some(), expiry_val, patch.remark, patch.traffic_limit, patch.traffic_mode,
                patch.traffic_reset_day, patch.notify, patch.country_pin, patch.ipv4_pin, patch.ipv6_pin,
                patch.group, patch.public_remark, patch.traffic_reset_time, patch.billing_timezone,
                patch.traffic_base, patch.mute_until, patch.watch_targets, patch.probe_extra,
            ])?;
            if changed == 0 { return Ok(false); }
        }
        Ok(true)
    }

    fn cluster_into_group(tx: &Transaction<'_>, ids: &[i64], target_group: &str) -> Result<()> {
        let rows = tx
            .prepare("SELECT id, group_name FROM node ORDER BY sort, id")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (moving, mut remaining): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|(id, g)| ids.contains(id) && g != target_group);
        let Some((_, origin_group)) = moving.first() else {
            return Ok(());
        };
        let is_full_rename = !origin_group.is_empty()
            && moving.iter().all(|(_, g)| g == origin_group)
            && !remaining.iter().any(|(_, g)| g == origin_group || g == target_group);
        if is_full_rename {
            return Ok(());
        }
        let insert_pos = remaining
            .iter()
            .rposition(|(_, g)| g == target_group)
            .map_or(remaining.len(), |idx| idx + 1);
        remaining.splice(insert_pos..insert_pos, moving);
        let mut update = tx.prepare("UPDATE node SET sort = ?2 WHERE id = ?1")?;
        for (pos, (id, _)) in remaining.iter().enumerate() {
            update.execute(params![id, pos as i64])?;
        }
        Ok(())
    }

    pub fn set_expiry(&self, id: i64, date: &str) -> Result<()> {
        self.conn().execute("UPDATE node SET expires_at = ?2 WHERE id = ?1", params![id, date])?;
        Ok(())
    }

    pub fn set_down_since(&self, id: i64, ts: i64) -> Result<()> {
        self.conn().execute("UPDATE node SET down_since = ?2 WHERE id = ?1", params![id, ts])?;
        Ok(())
    }

    pub fn set_node_rbl(&self, id: i64, rbl_hits: &str, checked_at: i64) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE node SET rbl_hits = ?2, rbl_checked_at = ?3 WHERE id = ?1",
            params![id, rbl_hits, checked_at],
        )?;
        Ok(changed > 0)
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
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let total: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        if total as usize != ids.len() {
            refuse!("列表已在别处改动，刷新后再排序");
        }
        let sql = format!("UPDATE {table} SET sort = ?2 WHERE id = ?1");
        for (order, &id) in ids.iter().enumerate() {
            if tx.execute(&sql, params![id, order as i64])? != 1 {
                refuse!("列表已在别处改动，刷新后再排序");
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_node(&self, id: i64) -> Result<bool> {
        Ok(self.delete_nodes(&[id])? != 0)
    }

    pub fn delete_nodes(&self, ids: &[i64]) -> Result<usize> {
        let mut writer = self.conn();
        let tx = writer.transaction()?;
        let mut removed = 0;
        {
            let mut history = tx.prepare_cached("DELETE FROM ping_record WHERE node_id = ?1")?;
            let mut unbind = tx.prepare_cached("UPDATE push_monitor SET node_id = NULL WHERE node_id = ?1")?;
            let mut delete = tx.prepare_cached("DELETE FROM node WHERE id = ?1")?;
            for id in ids {
                history.execute([id])?;
                unbind.execute([id])?;
                removed += delete.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn reset_token(&self, id: i64, token: &str) -> Result<bool> {
        let sealed = self.keyring.seal(token)?;
        let digest = if token.is_empty() { String::new() } else { sha256_hex(token) };
        let conn = self.conn();
        if !digest.is_empty() {
            let duplicate: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM node WHERE token_hash = ?1 AND id <> ?2)",
                params![&digest, id],
                |r| r.get(0),
            )?;
            anyhow::ensure!(!duplicate, "duplicate node token");
        }
        Ok(conn.execute(
            "UPDATE node SET token = ?2, token_hash = ?3 WHERE id = ?1",
            params![id, sealed, digest],
        )? > 0)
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

    pub fn set_ip_other(&self, id: i64, ip: &str) -> Result<()> {
        self.conn()
            .execute("UPDATE node SET ip_other = ?2 WHERE id = ?1 AND ip_other <> ?2", params![id, ip])?;
        Ok(())
    }

    pub fn country_owed(&self, id: i64, source: &str) -> Result<bool> {
        let owed = self
            .current()
            .prepare_cached("SELECT country = '' FROM node WHERE id = ?1 AND country_ip = ?2")?
            .query_row(params![id, source], |r| r.get(0))
            .optional()?;
        Ok(owed.unwrap_or(false))
    }

    pub fn set_country(&self, id: i64, cc: &str, source: &str) -> Result<()> {
        self.conn()
            .execute("UPDATE node SET country = ?2 WHERE id = ?1 AND country_ip = ?3", params![id, cc, source])?;
        Ok(())
    }

    pub fn set_ip_rir_country(&self, id: i64, cc: &str, source: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE node SET ip_rir_country = ?2 WHERE id = ?1 AND (country_ip = ?3 OR country_ip = '')",
            params![id, cc, source],
        )?;
        Ok(())
    }

    pub fn clear_ip_rir_country(&self, id: i64) -> Result<()> {
        self.conn().execute("UPDATE node SET ip_rir_country = '' WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn force_set_ip_rir_country(&self, id: i64, cc: &str, source: &str) -> Result<bool> {
        let updated = self.conn().execute(
            "UPDATE node SET ip_rir_country = ?2, country_ip = ?3 WHERE id = ?1",
            params![id, cc, source],
        )?;
        Ok(updated > 0)
    }

    pub fn all_traffic(&self) -> HashMap<i64, Traffic> {
        let hub = self.hub_zone();
        let conn = self.conn();
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT t.node_id, t.total_rx, t.total_tx, t.month_rx, t.month_tx, t.month_start,
                    t.day_rx, t.day_tx, t.day_start, n.traffic_reset_day, n.traffic_reset_time,
                    n.billing_timezone
             FROM traffic t JOIN node n ON n.id = t.node_id",
        ) else {
            return HashMap::new();
        };
        let now = Utc::now();
        let today_str = hub.date(now).to_string();
        let rows = stmt.query_map([], |r| {
            let billing_zone = Zone::billing(&r.get::<_, String>(11)?, &hub);
            let active_period =
                period_start(billing_date(now, r.get(10)?, &billing_zone), r.get(9)?).to_string();
            let stored_month: String = r.get(5)?;
            let stored_day: String = r.get(8)?;
            let (month_rx, month_tx) = if stored_month == active_period {
                (r.get(3)?, r.get(4)?)
            } else {
                (0, 0)
            };
            let (day_rx, day_tx) = if stored_day == today_str {
                (r.get(6)?, r.get(7)?)
            } else {
                (0, 0)
            };
            Ok((
                r.get::<_, i64>(0)?,
                Traffic {
                    total_rx: r.get(1)?,
                    total_tx: r.get(2)?,
                    month_rx,
                    month_tx,
                    month_start: active_period,
                    day_rx,
                    day_tx,
                    next_reset: 0,
                },
            ))
        });
        rows.map(|iter| iter.flatten().collect()).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn stored_traffic(&self, node_id: i64) -> Traffic {
        self.conn()
            .query_row(
                "SELECT total_rx, total_tx, month_rx, month_tx, month_start, day_rx, day_tx
                 FROM traffic WHERE node_id = ?1",
                [node_id],
                |r| {
                    Ok(Traffic {
                        total_rx: r.get(0)?,
                        total_tx: r.get(1)?,
                        month_rx: r.get(2)?,
                        month_tx: r.get(3)?,
                        month_start: r.get(4)?,
                        day_rx: r.get(5)?,
                        day_tx: r.get(6)?,
                        next_reset: 0,
                    })
                },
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
        let mut st = load_or_heal_traffic_state(&conn, node_id)?;
        let hub = Zone::hub(st.hub_tz.as_deref());
        let billing_zone = Zone::billing(&st.billing_tz, &hub);

        let unseen_reboot = !st.prev_boot.is_empty()
            && st.prev_boot.split('/').next() != boot_id.split('/').next()
            && booted.is_some_and(|b| st.last_seen > 0 && b > st.last_seen);
        let (delta_rx, delta_tx) = if unseen_reboot {
            info!("node {node_id} restarted while offline; booking counters since boot");
            (rx, tx)
        } else if st.prev_boot.is_empty() || st.prev_boot != boot_id {
            if !st.prev_boot.is_empty() {
                info!("node {node_id} boot_id changed; resetting baseline");
            }
            (0, 0)
        } else {
            (rx.saturating_sub(st.last_rx).max(0), tx.saturating_sub(st.last_tx).max(0))
        };

        st.total_rx = st.total_rx.saturating_add(delta_rx);
        st.total_tx = st.total_tx.saturating_add(delta_tx);
        st.month_rx = st.month_rx.saturating_add(delta_rx);
        st.month_tx = st.month_tx.saturating_add(delta_tx);
        st.day_rx = st.day_rx.saturating_add(delta_rx);
        st.day_tx = st.day_tx.saturating_add(delta_tx);

        let now = Utc::now();
        let clamp_period_date = |stored: &str, sample_date: NaiveDate, today: NaiveDate| {
            stored
                .parse::<NaiveDate>()
                .ok()
                .filter(|d| *d <= today)
                .map_or(sample_date, |d| d.max(sample_date))
        };
        let billed_day = clamp_period_date(
            &st.month_start,
            billing_date(at_utc, st.reset_time, &billing_zone),
            billing_date(now, st.reset_time, &billing_zone),
        );
        let period_str = period_start(billed_day, st.reset_day).to_string();
        if st.month_start != period_str {
            st.month_rx = delta_rx;
            st.month_tx = delta_tx;
        }
        let day_str = clamp_period_date(&st.day_start, hub.date(at_utc), hub.date(now)).to_string();
        if st.day_start != day_str {
            st.day_rx = delta_rx;
            st.day_tx = delta_tx;
        }

        conn.prepare_cached(
            "UPDATE traffic SET boot_id = ?2, last_rx = ?3, last_tx = ?4, total_rx = ?5, total_tx = ?6,
                                month_rx = ?7, month_tx = ?8, month_start = ?9,
                                day_rx = ?10, day_tx = ?11, day_start = ?12
             WHERE node_id = ?1",
        )?
        .execute(params![
            node_id,
            boot_id,
            rx,
            tx,
            st.total_rx,
            st.total_tx,
            st.month_rx,
            st.month_tx,
            period_str,
            st.day_rx,
            st.day_tx,
            day_str,
        ])?;
        Ok(Traffic {
            total_rx: st.total_rx,
            total_tx: st.total_tx,
            month_rx: st.month_rx,
            month_tx: st.month_tx,
            month_start: period_str,
            day_rx: st.day_rx,
            day_tx: st.day_tx,
            next_reset: next_reset(at_utc, st.reset_day, st.reset_time, &billing_zone).timestamp(),
        })
    }

    pub fn set_traffic(&self, node_id: i64, patch: &TrafficPatch) -> Result<bool> {
        let hub = self.hub_zone();
        let conn = self.conn();
        let Some((reset_day, reset_time, billing_tz)): Option<(u32, u32, String)> = conn
            .query_row(
                "SELECT traffic_reset_day, traffic_reset_time, billing_timezone FROM node WHERE id = ?1",
                [node_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let billing_zone = Zone::billing(&billing_tz, &hub);
        let period = period_start(billing_date(Utc::now(), reset_time, &billing_zone), reset_day).to_string();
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

    fn mem() -> Db {
        Db::open(":memory:").unwrap()
    }

    #[test]
    fn unsuccessful_insert_does_not_publish_an_allocation() {
        let db = Db::open(":memory:").unwrap();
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
        let db = Db::open(":memory:").unwrap();
        let a = db.create_node(&Node { name: "first".into(), ..Default::default() }, "one").unwrap();
        let b = db.create_node(&Node { name: "last".into(), ..Default::default() }, "two").unwrap();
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
    }

    #[test]
    fn traffic_accumulates_handles_reboots_and_billing_rollover() {
        let db = mem();
        let id = db.create_node(&Node { name: "vps".into(), ..Default::default() }, "tok-1").unwrap();
        let t0 = Utc.with_ymd_and_hms(2026, 4, 10, 10, 0, 0).unwrap();
        let first = db.accumulate(id, "bootA", (1_000, 500), t0, None).unwrap();
        assert_eq!((first.total_rx, first.total_tx), (0, 0));

        let second = db.accumulate(id, "bootA", (1_400, 900), t0 + chrono::Duration::seconds(60), None).unwrap();
        assert_eq!((second.total_rx, second.total_tx, second.month_rx), (400, 400, 400));

        // Counter rollback under same boot_id adds 0 rather than decreasing.
        let rolled = db.accumulate(id, "bootA", (200, 100), t0 + chrono::Duration::seconds(120), None).unwrap();
        assert_eq!((rolled.total_rx, rolled.total_tx), (400, 400));

        // Unseen reboot after last_seen books counters since boot.
        db.touch_seen(id, t0.timestamp() + 120, &serde_json::Value::Null).unwrap();
        let rebooted = db
            .accumulate(id, "bootB", (300, 150), t0 + chrono::Duration::seconds(240), Some(t0.timestamp() + 180))
            .unwrap();
        assert_eq!((rebooted.total_rx, rebooted.total_tx), (700, 550));
    }

    #[test]
    fn node_facts_cache_previous_country_and_token_lookup_is_constant_time() {
        let db = mem();
        let id = db.create_node(&Node { name: "hk".into(), ..Default::default() }, "secret-token").unwrap();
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
