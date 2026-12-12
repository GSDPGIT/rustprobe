//! External domain watches, passive push monitors with history downsampling, and native DDNS bindings.

use std::collections::HashSet;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

use super::models::{
    map_ddns_rule_row, map_domain_watch_row, map_push_monitor_row, push_sample_stats,
    DdnsRuleInput, DdnsRuleRow, DomainWatchCheckResult, DomainWatchInput, DomainWatchRow,
    PushMonitorInput, PushMonitorRow, SessionMeta,
};
use super::schema::{next_id, sha256_hex};
use super::{reported_text, Db};

const PUSH_MONITOR_SELECT: &str = "id, name, token_enc, group_name, interval_secs, grace_secs, \
    last_push_at, last_status, last_ping_ms, last_msg, down_since, notify, created_at, \
    public, node_id, chain, fail_streak, alert_after";

const DOMAIN_WATCH_SELECT: &str = "id, name, domain, port, expect_dns, interval_secs, domain_days, \
    cert_days, chain_ok, dns_ok, resolved_ips, last_error, last_check_at, alert_days, created_at";

const DDNS_RULE_SELECT: &str = "id, node_id, provider, zone_id, record_name, token_enc, ip_mode, \
    last_ip, last_sync_at, last_error, enabled, created_at";

impl PushMonitorRow {
    pub(crate) fn changed_state(&self, previous_down: i64) -> bool {
        (self.down_since > 0) != (previous_down > 0)
    }
}

impl Db {
    pub const MAX_DOMAIN_WATCHES: i64 = 128;
    pub const MAX_PUSH_MONITORS: i64 = 128;
    pub const MAX_DDNS_RULES: i64 = 128;

    pub fn domain_watches(&self) -> Result<Vec<DomainWatchRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(&format!("SELECT {DOMAIN_WATCH_SELECT} FROM domain_watch ORDER BY id"))?;
        let rows = stmt.query_map([], map_domain_watch_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn domain_watch(&self, id: i64) -> Result<Option<DomainWatchRow>> {
        Ok(self
            .reader()
            .prepare_cached(&format!("SELECT {DOMAIN_WATCH_SELECT} FROM domain_watch WHERE id = ?1"))?
            .query_row([id], map_domain_watch_row)
            .optional()?)
    }

    pub fn create_domain_watch(&self, input: &DomainWatchInput) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let id = Self::create_domain_watch_in(&tx, input)?;
        tx.commit()?;
        self.settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert("domain_watch_id_issued".to_owned(), id.to_string());
        Ok(id)
    }

    pub(crate) fn create_domain_watch_in(tx: &Transaction<'_>, input: &DomainWatchInput) -> Result<i64> {
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM domain_watch", [], |r| r.get(0))?;
        if count >= Self::MAX_DOMAIN_WATCHES {
            refuse!("域名监控最多创建 {} 个", Self::MAX_DOMAIN_WATCHES);
        }
        let id = next_id(tx, "domain_watch")?;
        tx.execute(
            "INSERT INTO domain_watch (id, name, domain, port, expect_dns, interval_secs, alert_days, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, input.name, input.domain, i64::from(input.port), input.expect_dns, input.interval_secs, input.alert_days, Utc::now().timestamp()],
        )?;
        Ok(id)
    }

    pub fn update_domain_watch(&self, id: i64, input: &DomainWatchInput) -> Result<bool> {
        Self::update_domain_watch_in(&self.conn(), id, input)
    }

    pub(crate) fn update_domain_watch_in(tx: &Connection, id: i64, input: &DomainWatchInput) -> Result<bool> {
        let changed = tx.execute(
            "UPDATE domain_watch SET domain_days = CASE WHEN domain = ?3 THEN domain_days ELSE NULL END, \
             cert_days = CASE WHEN domain = ?3 AND port = ?4 THEN cert_days ELSE NULL END, \
             last_check_at = CASE WHEN domain = ?3 AND port = ?4 AND expect_dns = ?5 THEN last_check_at ELSE 0 END, \
             name = ?2, domain = ?3, port = ?4, expect_dns = ?5, interval_secs = ?6, alert_days = ?7 WHERE id = ?1",
            params![id, input.name, input.domain, i64::from(input.port), input.expect_dns, input.interval_secs, input.alert_days],
        )?;
        Ok(changed > 0)
    }

    pub fn save_domain_watch_result(&self, id: i64, res: &DomainWatchCheckResult) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE domain_watch SET domain_days = COALESCE(?2, domain_days), cert_days = ?3, chain_ok = ?4, \
             dns_ok = ?5, resolved_ips = ?6, last_error = ?7, last_check_at = ?8 WHERE id = ?1",
            params![id, res.domain_days, res.cert_days, i64::from(res.chain_ok), i64::from(res.dns_ok), res.resolved_ips, res.last_error, res.checked_at],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_domain_watch(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM domain_watch WHERE id = ?1", [id])? > 0)
    }

    pub fn push_monitors(&self, reveal_token: bool) -> Result<Vec<PushMonitorRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(&format!("SELECT {PUSH_MONITOR_SELECT} FROM push_monitor ORDER BY id"))?;
        let rows = stmt.query_map([], |r| map_push_monitor_row(r, &self.keyring, reveal_token))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn push_monitor(&self, id: i64, reveal_token: bool) -> Result<Option<PushMonitorRow>> {
        self.push_monitor_in(&self.reader(), id, reveal_token)
    }

    pub(super) fn push_monitor_in(
        &self,
        conn: &Connection,
        id: i64,
        reveal_token: bool,
    ) -> Result<Option<PushMonitorRow>> {
        Ok(conn
            .prepare_cached(&format!("SELECT {PUSH_MONITOR_SELECT} FROM push_monitor WHERE id = ?1"))?
            .query_row([id], |r| map_push_monitor_row(r, &self.keyring, reveal_token))
            .optional()?)
    }

    pub fn create_push_monitor(&self, input: &PushMonitorInput) -> Result<(i64, String)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (id, token) = self.create_push_monitor_in(&tx, input)?;
        tx.commit()?;
        self.settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert("push_monitor_id_issued".to_owned(), id.to_string());
        Ok((id, token))
    }

    pub(crate) fn create_push_monitor_in(
        &self,
        tx: &Transaction<'_>,
        input: &PushMonitorInput,
    ) -> Result<(i64, String)> {
        let token = format!("pm_{}", hex::encode(rand::random::<[u8; 20]>()));
        let digest = sha256_hex(&token);
        let sealed = self.keyring.seal(&token)?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM push_monitor", [], |r| r.get(0))?;
        if count >= Self::MAX_PUSH_MONITORS {
            refuse!("被动心跳监控最多创建 {} 个", Self::MAX_PUSH_MONITORS);
        }
        let id = next_id(tx, "push_monitor")?;
        tx.execute(
            "INSERT INTO push_monitor (id, name, token_hash, token_enc, group_name, interval_secs, grace_secs, notify, created_at, public, node_id, chain, alert_after) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![id, input.name, digest, sealed, input.group_name, input.interval_secs, input.grace_secs, i64::from(input.notify), Utc::now().timestamp(), i64::from(input.public), input.node_id, input.chain, input.alert_after.clamp(1, 20)],
        )?;
        Ok((id, token))
    }

    pub fn update_push_monitor(&self, id: i64, input: &PushMonitorInput) -> Result<bool> {
        Self::update_push_monitor_in(&self.conn(), id, input)
    }

    pub(crate) fn update_push_monitor_in(tx: &Connection, id: i64, input: &PushMonitorInput) -> Result<bool> {
        let changed = tx.execute(
            "UPDATE push_monitor SET name = ?2, group_name = ?3, interval_secs = ?4, grace_secs = ?5, notify = ?6, public = ?7, node_id = ?8, chain = ?9, alert_after = ?10 WHERE id = ?1",
            params![id, input.name, input.group_name, input.interval_secs, input.grace_secs, i64::from(input.notify), i64::from(input.public), input.node_id, input.chain, input.alert_after.clamp(1, 20)],
        )?;
        Ok(changed > 0)
    }

    #[cfg(test)]
    pub fn record_push_ping(
        &self,
        token: &str,
        status: &str,
        latency: Option<i64>,
        msg: &str,
        now: i64,
    ) -> Result<Option<(PushMonitorRow, i64, bool)>> {
        self.record_push_ping_with_options(token, status, latency, msg, None, None, now)
    }

    #[cfg(test)]
    pub fn record_push_ping_with_node(
        &self,
        token: &str,
        status: &str,
        latency: Option<i64>,
        msg: &str,
        node_name: Option<&str>,
        now: i64,
    ) -> Result<Option<(PushMonitorRow, i64, bool)>> {
        self.record_push_ping_with_options(token, status, latency, msg, node_name, None, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_push_ping_with_options(
        &self,
        token: &str,
        status: &str,
        latency: Option<i64>,
        msg: &str,
        node_name: Option<&str>,
        title: Option<&str>,
        now: i64,
    ) -> Result<Option<(PushMonitorRow, i64, bool)>> {
        if token.is_empty() || token.len() > 128 {
            return Ok(None);
        }
        let want = sha256_hex(token);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let found: Option<(PushMonitorRow, String)> = tx
            .prepare_cached(&format!(
                "SELECT {PUSH_MONITOR_SELECT}, token_hash FROM push_monitor WHERE token_hash = ?1"
            ))?
            .query_row([&want], |r| {
                let row = map_push_monitor_row(r, &self.keyring, false)?;
                Ok((row, r.get(18)?))
            })
            .optional()?;
        let Some((mut row, stored_hash)) = found else {
            return Ok(None);
        };
        if !crate::auth::constant_eq(stored_hash.as_bytes(), want.as_bytes()) {
            return Ok(None);
        }

        row.node_id = match node_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) if n.eq_ignore_ascii_case("none") || n == "-" => None,
            Some(n) => tx
                .prepare_cached("SELECT id FROM node WHERE lower(name) = lower(?1) ORDER BY id ASC LIMIT 1")?
                .query_row([n], |r| r.get(0))
                .optional()?
                .or(row.node_id),
            None => row.node_id,
        };
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            row.name = reported_text(t, 80);
        }
        let update = Self::record_push_sample(&tx, row, status, latency, msg, now)?;
        tx.commit()?;
        Ok(Some(update))
    }

    pub(super) fn record_push_sample(
        tx: &Connection,
        mut row: PushMonitorRow,
        status: &str,
        latency: Option<i64>,
        msg: &str,
        now: i64,
    ) -> Result<(PushMonitorRow, i64, bool)> {
        let prev_down = row.down_since;
        let clean_msg = reported_text(msg, 240);
        let (next_streak, next_down, should_alert) = if status == "fail" {
            let streak = row.fail_streak.saturating_add(1);
            let down = if prev_down > 0 {
                prev_down
            } else if streak >= row.alert_after.max(1) {
                now
            } else {
                0
            };
            (streak, down, prev_down == 0 && down > 0)
        } else {
            (0, 0, false)
        };

        tx.execute(
            "UPDATE push_monitor
             SET last_push_at = ?2, last_status = ?3, last_ping_ms = ?4, last_msg = ?5,
                 down_since = ?6, fail_streak = ?7, node_id = ?8, name = ?9
             WHERE id = ?1",
            params![
                row.id,
                now,
                status,
                latency,
                &clean_msg,
                next_down,
                next_streak,
                row.node_id,
                &row.name,
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO push_sample (monitor_id, ts, ok, ping_ms, msg) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![row.id, now, i64::from(status == "ok"), latency, &clean_msg],
        )?;
        tx.execute(
            "DELETE FROM push_sample WHERE monitor_id = ?1 AND ts < ?2",
            params![row.id, now.saturating_sub(7 * 86_400)],
        )?;
        row.last_push_at = now;
        row.last_status = status.to_owned();
        row.last_ping_ms = latency;
        row.last_msg = clean_msg;
        row.down_since = next_down;
        row.fail_streak = next_streak;
        Ok((row, prev_down, should_alert))
    }

    pub fn public_push_monitors(
        &self,
        now: i64,
        full: bool,
        allowed_groups: Option<&SessionMeta>,
    ) -> Result<Vec<Value>> {
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let public_nodes: HashSet<i64> = if full {
            HashSet::new()
        } else {
            conn.prepare_cached("SELECT id FROM node WHERE public != 0")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let monitors: Vec<PushMonitorRow> = conn
            .prepare_cached(&format!(
                "SELECT {PUSH_MONITOR_SELECT} FROM push_monitor WHERE public != 0 ORDER BY id"
            ))?
            .query_map([], |r| map_push_monitor_row(r, &self.keyring, false))?
            .collect::<rusqlite::Result<_>>()?;

        let mut recent_q = conn.prepare_cached(
            "SELECT ts, ok, ping_ms, msg FROM push_sample WHERE monitor_id = ?1 ORDER BY ts DESC LIMIT 60",
        )?;
        let mut hour_q = conn.prepare_cached(
            "SELECT ok, ping_ms FROM push_sample WHERE monitor_id = ?1 AND ts >= ?2 ORDER BY ts DESC LIMIT 3600",
        )?;
        let since_1h = now.saturating_sub(3_600);

        let mut out = Vec::new();
        for m in monitors {
            if allowed_groups.is_some_and(|meta| !meta.allows_group(&m.group_name)) {
                continue;
            }
            let mut recent: Vec<(i64, bool, Option<i64>, String)> = recent_q
                .query_map([m.id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            recent.reverse();

            let hour_pts: Vec<(bool, Option<i64>)> = hour_q
                .query_map(params![m.id, since_1h], |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let (fail_rate_1h, avg_ms_1h, p99_ms_1h, _, _) = push_sample_stats(&hour_pts);
            let stale = m.last_push_at > 0
                && now.saturating_sub(m.last_push_at) > m.interval_secs.saturating_add(m.grace_secs);
            let visible_node_id = m.node_id.filter(|nid| full || public_nodes.contains(nid));
            let samples: Vec<Value> = recent
                .into_iter()
                .map(|(ts, ok, ping_ms, msg)| json!({ "ts": ts, "ok": ok, "ping_ms": ping_ms, "msg": msg }))
                .collect();

            out.push(json!({
                "id": m.id, "name": m.name, "group_name": m.group_name, "node_id": visible_node_id,
                "chain": m.chain, "interval_secs": m.interval_secs, "grace_secs": m.grace_secs,
                "last_push_at": m.last_push_at, "last_status": m.last_status, "last_ping_ms": m.last_ping_ms,
                "last_msg": m.last_msg, "down_since": m.down_since, "fail_streak": m.fail_streak,
                "alert_after": m.alert_after, "stale": stale, "fail_rate_1h": fail_rate_1h,
                "avg_ms_1h": avg_ms_1h, "p99_ms_1h": p99_ms_1h, "samples": samples,
            }));
        }
        Ok(out)
    }

    pub fn push_monitor_history(
        &self,
        id: i64,
        hours: i64,
        now: i64,
        allow_private: bool,
    ) -> Result<Option<Value>> {
        const RAW_CAP: i64 = 15_000;
        const CHART_CAP: usize = 720;

        let span_hours = hours.clamp(1, 168);
        let since = now.saturating_sub(span_hours * 3_600);
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let Some(m) = conn
            .prepare_cached(&format!("SELECT {PUSH_MONITOR_SELECT} FROM push_monitor WHERE id = ?1"))?
            .query_row([id], |r| map_push_monitor_row(r, &self.keyring, false))
            .optional()?
        else {
            return Ok(None);
        };
        if !allow_private && !m.public {
            return Ok(None);
        }

        let mut rows: Vec<(i64, bool, Option<i64>, String)> = conn
            .prepare_cached(
                "SELECT ts, ok, ping_ms, msg FROM push_sample
                 WHERE monitor_id = ?1 AND ts >= ?2 ORDER BY ts DESC LIMIT ?3",
            )?
            .query_map(params![id, since, RAW_CAP], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.reverse();

        let pairs: Vec<(bool, Option<i64>)> = rows.iter().map(|&(_, ok, ms, _)| (ok, ms)).collect();
        let (fail_rate, avg_ms, p99_ms, min_ms, max_ms) = push_sample_stats(&pairs);
        let latest_ms = rows
            .iter()
            .rev()
            .find_map(|&(_, ok, ms, _)| if ok { ms.filter(|&v| v >= 0) } else { None });
        let count = rows.len();

        let plotted: Vec<(i64, bool, Option<i64>, String)> = if rows.len() <= CHART_CAP {
            rows
        } else {
            let stride = rows.len().div_ceil(CHART_CAP).max(1);
            rows.chunks(stride)
                .filter_map(|chunk| {
                    if let Some(fail) = chunk.iter().find(|p| !p.1) {
                        return Some(fail.clone());
                    }
                    let last = chunk.last()?;
                    let (sum, hits) = chunk
                        .iter()
                        .filter_map(|p| p.2.filter(|&v| v >= 0))
                        .fold((0i64, 0i64), |(s, n), v| (s.saturating_add(v), n + 1));
                    Some((last.0, true, (hits > 0).then_some(sum / hits), last.3.clone()))
                })
                .collect()
        };

        let samples: Vec<Value> = plotted
            .into_iter()
            .map(|(ts, ok, ping_ms, msg)| json!({ "ts": ts, "ok": ok, "ping_ms": ping_ms, "msg": msg }))
            .collect();
        let stale = m.last_push_at > 0
            && now.saturating_sub(m.last_push_at) > m.interval_secs.saturating_add(m.grace_secs);
        let visible_node_id = if allow_private {
            m.node_id
        } else {
            m.node_id.filter(|&nid| {
                conn.prepare_cached("SELECT public FROM node WHERE id = ?1")
                    .ok()
                    .and_then(|mut s| s.query_row([nid], |r| r.get::<_, i64>(0)).optional().ok())
                    .flatten()
                    .is_some_and(|p| p != 0)
            })
        };

        Ok(Some(json!({
            "monitor": {
                "id": m.id,
                "name": m.name,
                "group_name": m.group_name,
                "node_id": visible_node_id,
                "chain": m.chain,
                "public": m.public,
                "interval_secs": m.interval_secs,
                "grace_secs": m.grace_secs,
                "last_push_at": m.last_push_at,
                "last_status": m.last_status,
                "last_ping_ms": m.last_ping_ms,
                "last_msg": m.last_msg,
                "down_since": m.down_since,
                "fail_streak": m.fail_streak,
                "alert_after": m.alert_after,
                "stale": stale,
            },
            "hours": span_hours,
            "stats": {
                "count": count,
                "latest_ms": latest_ms,
                "avg_ms": avg_ms,
                "p99_ms": p99_ms,
                "min_ms": min_ms,
                "max_ms": max_ms,
                "fail_rate": fail_rate,
            },
            "samples": samples,
        })))
    }

    pub fn set_push_monitor_down(
        &self,
        id: i64,
        expected_last_push_at: i64,
        down_since: i64,
        status: &str,
    ) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE push_monitor SET down_since = ?3, last_status = ?4
             WHERE id = ?1 AND last_push_at = ?2 AND down_since = 0",
            params![id, expected_last_push_at, down_since, status],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_push_monitor(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM push_monitor WHERE id = ?1", [id])? > 0)
    }

    pub fn ddns_rules(&self) -> Result<Vec<DdnsRuleRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(&format!("SELECT {DDNS_RULE_SELECT} FROM ddns_rule ORDER BY id"))?;
        let rows = stmt.query_map([], |r| map_ddns_rule_row(r, &self.keyring))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn ddns_rules_for_node(&self, node_id: i64) -> Result<Vec<DdnsRuleRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {DDNS_RULE_SELECT} FROM ddns_rule WHERE node_id = ?1 AND enabled <> 0 ORDER BY id"
        ))?;
        let rows = stmt.query_map([node_id], |r| map_ddns_rule_row(r, &self.keyring))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn ddns_rule(&self, id: i64) -> Result<Option<DdnsRuleRow>> {
        Ok(self
            .reader()
            .prepare_cached(&format!("SELECT {DDNS_RULE_SELECT} FROM ddns_rule WHERE id = ?1"))?
            .query_row([id], |r| map_ddns_rule_row(r, &self.keyring))
            .optional()?)
    }

    pub fn create_ddns_rule(&self, input: &DdnsRuleInput) -> Result<i64> {
        let sealed = self.keyring.seal(&input.token)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM ddns_rule", [], |r| r.get(0))?;
        if count >= Self::MAX_DDNS_RULES {
            refuse!("DDNS 规则最多创建 {} 条", Self::MAX_DDNS_RULES);
        }
        let id = next_id(&tx, "ddns_rule")?;
        tx.execute(
            "INSERT INTO ddns_rule (id, node_id, provider, zone_id, record_name, token_enc, ip_mode, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                input.node_id,
                input.provider,
                input.zone_id,
                input.record_name,
                sealed,
                input.ip_mode,
                i64::from(input.enabled),
                Utc::now().timestamp(),
            ],
        )
        .map_err(|err| match err.sqlite_error_code() {
            Some(rusqlite::ErrorCode::ConstraintViolation) => {
                anyhow::Error::from(err).context(crate::Shown("绑定的节点不存在".to_owned()))
            }
            _ => err.into(),
        })?;
        tx.commit()?;
        self.settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert("ddns_rule_id_issued".to_owned(), id.to_string());
        Ok(id)
    }

    pub fn update_ddns_rule(&self, id: i64, input: &DdnsRuleInput) -> Result<bool> {
        let rotate_tok = !input.token.is_empty();
        let sealed = if rotate_tok { self.keyring.seal(&input.token)? } else { String::new() };
        let changed = self
            .conn()
            .execute(
                "UPDATE ddns_rule
                 SET node_id = ?2, provider = ?3, zone_id = ?4, record_name = ?5,
                     token_enc = CASE WHEN ?6 THEN ?7 ELSE token_enc END,
                     ip_mode = ?8, enabled = ?9
                 WHERE id = ?1",
                params![
                    id,
                    input.node_id,
                    input.provider,
                    input.zone_id,
                    input.record_name,
                    rotate_tok,
                    sealed,
                    input.ip_mode,
                    i64::from(input.enabled),
                ],
            )
            .map_err(|err| match err.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => {
                    anyhow::Error::from(err).context(crate::Shown("绑定的节点不存在".to_owned()))
                }
                _ => err.into(),
            })?;
        Ok(changed > 0)
    }

    pub fn save_ddns_sync_result(&self, id: i64, ip: &str, synced_at: i64, error: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE ddns_rule
             SET last_ip = CASE WHEN ?2 <> '' THEN ?2 ELSE last_ip END,
                 last_sync_at = ?3, last_error = ?4
             WHERE id = ?1",
            params![id, ip, synced_at, error],
        )?;
        Ok(())
    }

    pub fn delete_ddns_rule(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM ddns_rule WHERE id = ?1", [id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Node;

    #[test]
    fn push_monitor_rebinds_nodes_tracks_streak_and_computes_history_stats() {
        let db = Db::open(":memory:").unwrap();
        let a = db.create_node(&Node { name: "PO0-HK".into(), public: true, ..Default::default() }, "t-a").unwrap();
        let b = db.create_node(&Node { name: "PO0-JP".into(), public: true, ..Default::default() }, "t-b").unwrap();
        let (pm_id, tok) = db
            .create_push_monitor(&PushMonitorInput {
                name: "Home->Exit".into(),
                group_name: "Home".into(),
                interval_secs: 60,
                grace_secs: 60,
                notify: true,
                public: true,
                node_id: Some(a),
                chain: "Home -> Exit".into(),
                alert_after: 2,
            })
            .unwrap();
        let t0 = 1_770_000_000i64;

        let (r1, _, alert1) = db.record_push_ping(&tok, "fail", None, "timeout", t0).unwrap().unwrap();
        assert!(!alert1 && r1.fail_streak == 1 && r1.down_since == 0);
        let (r2, _, alert2) = db.record_push_ping(&tok, "fail", None, "timeout", t0 + 60).unwrap().unwrap();
        assert!(alert2 && r2.fail_streak == 2 && r2.down_since == t0 + 60);

        let (r3, prev_down, _) = db
            .record_push_ping_with_options(&tok, "ok", Some(50), "ok", Some("po0-jp"), Some("Home→JP"), t0 + 120)
            .unwrap()
            .unwrap();
        assert_eq!(prev_down, t0 + 60);
        assert_eq!(r3.node_id, Some(b));
        assert_eq!(r3.name, "Home→JP");

        let hist = db.push_monitor_history(pm_id, 24, t0 + 180, false).unwrap().unwrap();
        assert_eq!(hist["stats"]["count"], 3);
        assert_eq!(hist["stats"]["latest_ms"], 50);
        assert!(!hist.to_string().contains(&tok));
    }
}
