//! Latency/HTTP/ICMP probe tasks, node assignments, card sparklines, matrix aggregation, and blockage diagnosis.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Map, Value};

use super::models::{weighted_median, weighted_percentile, PingTask, ProbeDiagSummary, Span};
use super::schema::next_id;
use super::telemetry::rolled_watermark;
use super::{let_waiters_in, read_rows, Db, DETAIL_DAYS, MAX_RETENTION_DAYS, PING_HOURS, PING_ROWS};

pub(super) struct ProbeSample { pub answered: i64, pub lost: i64, pub median: Option<i64>, pub lo: Option<i64>, pub hi: Option<i64> }

impl ProbeSample {
    pub(super) fn from_latency(latency: i64) -> Self {
        let hit = (latency >= 0).then_some(latency);
        Self { answered: i64::from(hit.is_some()), lost: i64::from(hit.is_none()), median: hit, lo: hit, hi: hit }
    }
}

#[derive(Default)]
pub(super) struct ProbeTally { medians: Vec<(i64, i64)>, pub lost: i64, pub lo: Option<i64>, pub hi: Option<i64> }

impl ProbeTally {
    pub(super) fn add(&mut self, s: ProbeSample) {
        if let Some(med) = s.median { self.medians.push((med, s.answered)); }
        self.lost += s.lost;
        self.lo = self.lo.into_iter().chain(s.lo).min();
        self.hi = self.hi.into_iter().chain(s.hi).max();
    }

    pub(super) fn answered(&self) -> i64 { self.medians.iter().map(|&(_, w)| w).sum() }

    pub(super) fn median(&mut self) -> Option<i64> {
        self.medians.sort_unstable();
        let sum = self.answered();
        let at_rank = |rank: i64| {
            let mut acc = 0;
            self.medians.iter().find(|&&(_, w)| { acc += w; acc >= rank })
        };
        Some((at_rank((sum + 1) / 2)?.0 + at_rank(sum / 2 + 1)?.0) / 2)
    }
}

fn flush_bucket(out: &mut Vec<Value>, open: &mut Vec<(i64, ProbeTally)>, ts: i64) {
    for (task_id, mut tally) in open.drain(..) {
        let ok_cnt = tally.answered();
        let mut entry = json!({ "task_id": task_id, "ts": ts, "latency": tally.median() });
        if let (Some(lo), Some(hi)) = (tally.lo, tally.hi) { if hi > lo { entry["band"] = json!([lo, hi]); } }
        if tally.lost > 0 {
            let denom = ok_cnt + tally.lost;
            entry["loss"] = ((100 * tally.lost + denom - 1) / denom).into();
        }
        out.push(entry);
    }
}

#[derive(Default)]
struct MatrixCellAcc {
    answered: u64, lost: u64, sum_ms: u64, latest_ms: Option<i64>, prev_ms: Option<i64>,
    jitter_sum: u64, jitter_pairs: u64, weighted: Vec<(i64, u64)>,
}

impl MatrixCellAcc {
    fn push_hour(&mut self, answered: u64, lost: u64, median: Option<i64>, hi: Option<i64>) {
        self.answered += answered;
        self.lost += lost;
        if answered == 0 {
            return;
        }
        let Some(m) = median else { return };
        let m_u64 = m.max(0) as u64;
        self.latest_ms = Some(m);
        if answered > 1 {
            if let Some(h) = hi.filter(|&v| v > m) {
                self.weighted.push((m, answered - 1));
                self.weighted.push((h, 1));
                self.sum_ms = self
                    .sum_ms
                    .saturating_add(m_u64.saturating_mul(answered - 1))
                    .saturating_add(h.max(0) as u64);
                return;
            }
        }
        self.weighted.push((m, answered));
        self.sum_ms = self.sum_ms.saturating_add(m_u64.saturating_mul(answered));
    }

    fn push_raw(&mut self, latency: i64) {
        if latency < 0 {
            self.lost += 1;
            return;
        }
        self.answered += 1;
        self.latest_ms = Some(latency);
        self.sum_ms = self.sum_ms.saturating_add(latency as u64);
        if let Some(prev) = self.prev_ms {
            self.jitter_sum = self.jitter_sum.saturating_add(latency.abs_diff(prev));
            self.jitter_pairs += 1;
        }
        self.prev_ms = Some(latency);
        self.weighted.push((latency, 1));
    }
}

const DEFAULT_LOSS_WINDOW: i64 = 180;

struct ProbeWindow {
    task: i64,
    name: String,
    icmp: bool,
    since: i64,
    samples: i64,
    losses: i64,
}

impl ProbeWindow {
    fn count(conn: &Transaction<'_>, node: i64, tasks: &mut [Self]) -> Result<()> {
        // The record key is (node_id, ts, task_id). SQLite counts sparse
        // assignments without sending every sample across the FFI boundary.
        // Dense nodes instead scan their shared time range just once.
        const SPARSE_LIMIT: usize = 24;
        if tasks.len() <= SPARSE_LIMIT {
            let mut count = conn.prepare_cached(
                "SELECT count(*), count(*) FILTER (WHERE latency < 0) FROM ping_record
                 WHERE node_id = ?1 AND ts >= ?2 AND task_id = ?3",
            )?;
            for task in tasks {
                (task.samples, task.losses) = count.query_row(
                    params![node, task.since, task.task],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
            }
            return Ok(());
        }

        let mut oldest = i64::MAX;
        let mut assigned = HashMap::with_capacity(tasks.len());
        for task in tasks {
            oldest = oldest.min(task.since);
            assigned.insert(task.task, task);
        }
        let mut select = conn.prepare_cached(
            "SELECT task_id, ts, latency FROM ping_record WHERE node_id = ?1 AND ts >= ?2",
        )?;
        let mut records = select.query([node, oldest])?;
        while let Some(row) = records.next()? {
            let id = row.get::<_, i64>(0)?;
            if let Some(task) = assigned.get_mut(&id) {
                if row.get::<_, i64>(1)? >= task.since {
                    task.samples += 1;
                    task.losses += i64::from(row.get::<_, i64>(2)? < 0);
                }
            }
        }
        Ok(())
    }
}

const LINK: &str = "INSERT OR IGNORE INTO ping_node (task_id, node_id) VALUES (?1, ?2)";
const UNLINK: &str = "DELETE FROM ping_node WHERE task_id = ?1 AND node_id = ?2";
const TASK_REMOVED: &str = "有监控已被删除，刷新后重试";

// Apply only the changes made since the editor opened. Assignments added by
// another editor in the meantime must survive a save from either perspective.
fn reconcile_assignments(
    tx: &Transaction<'_>,
    base: &[i64],
    selected: &[i64],
    pair: impl Fn(i64) -> [i64; 2],
    missing: &str,
) -> Result<()> {
    let difference = |statement: &str, source: &[i64], exclude: &[i64]| -> Result<()> {
        let exclude: HashSet<_> = exclude.iter().copied().collect();
        let mut query = tx.prepare_cached(statement)?;
        for &id in source {
            if !exclude.contains(&id) {
                query.execute(pair(id))?;
            }
        }
        Ok(())
    };
    difference(UNLINK, base, selected)?;
    difference(LINK, selected, base).map_err(|error| {
        match error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code) {
            Some(rusqlite::ErrorCode::ConstraintViolation) => error.context(crate::Shown(missing.to_owned())),
            _ => error,
        }
    })
}

impl Db {
    pub const MAX_PROBES_PER_NODE: i64 = 64;
    pub const MIN_PROBE_INTERVAL: i64 = 5;
    const DELETED_TICKED: &str = "勾选的节点里有已被删除的，等列表刷新后再保存";

    pub fn ping_tasks(&self) -> Result<Vec<PingTask>> {
        let conn = self.conn();
        let sql = "SELECT id, name, target, interval, auto_join, kind, expect_code, expect_keyword, \
                   last_cert_days, last_status, last_jitter, card_pin, chain FROM ping_task ORDER BY sort, id";
        let mut tasks = read_rows(&conn, sql, [], |r| {
            Ok(PingTask {
                id: r.get(0)?, name: r.get(1)?, target: r.get(2)?, interval: r.get(3)?,
                nodes: Vec::new(), auto_join: r.get(4)?, kind: r.get(5)?,
                expect_code: r.get(6)?, expect_keyword: r.get(7)?,
                last_cert_days: r.get(8)?, last_status: r.get(9)?, last_jitter: r.get(10)?,
                card_pin: r.get::<_, i64>(11)? != 0, chain: r.get(12)?, base: None,
            })
        })?;
        if !tasks.is_empty() {
            let mut associations = HashMap::<i64, Vec<i64>>::new();
            let mut stmt = conn.prepare_cached("SELECT task_id, node_id FROM ping_node ORDER BY task_id, node_id")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                associations.entry(row.get(0)?).or_default().push(row.get(1)?);
            }
            for task in &mut tasks {
                task.nodes = associations.remove(&task.id).unwrap_or_default();
            }
        }
        Ok(tasks)
    }

    pub fn save_ping_task(&self, task: &PingTask) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let id = Self::save_ping_task_in(&tx, task)?;
        if task.id <= 0 {
            self.commit_issued(tx, "ping_task", id)
        } else {
            tx.commit()?;
            Ok(id)
        }
    }

    pub(crate) fn save_ping_task_in(tx: &Transaction<'_>, task: &PingTask) -> Result<i64> {
        let kind = if task.kind.is_empty() { "tcp" } else { task.kind.as_str() };
        let pin = i64::from(task.card_pin);
        let (id, sql) = if task.id > 0 {
            (task.id, "UPDATE ping_task SET
                last_cert_days = CASE WHEN target = ?3 AND kind = ?6 THEN last_cert_days END,
                last_status = CASE WHEN target = ?3 AND kind = ?6 THEN last_status END,
                last_jitter = CASE WHEN target = ?3 AND kind = ?6 THEN last_jitter END,
                name = ?2, target = ?3, interval = ?4, auto_join = ?5, kind = ?6,
                expect_code = ?7, expect_keyword = ?8, card_pin = ?9, chain = ?10 WHERE id = ?1")
        } else {
            (next_id(tx, "ping_task")?, "INSERT INTO ping_task
                (id, name, target, interval, auto_join, kind, expect_code, expect_keyword, card_pin, chain, sort)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, (SELECT COALESCE(MAX(sort), -1) + 1 FROM ping_task))")
        };
        let changed = tx.execute(sql, params![
            id, task.name, task.target, task.interval, task.auto_join, kind,
            task.expect_code, task.expect_keyword, pin, task.chain,
        ])?;
        if task.id > 0 && changed == 0 {
            refuse!("监控不存在，可能已被删除");
        }

        let base = match task.base.as_deref() {
            Some(original) if task.id > 0 => original,
            _ => {
                tx.execute("DELETE FROM ping_node WHERE task_id = ?1", [id])?;
                &[]
            }
        };
        reconcile_assignments(tx, base, &task.nodes, |node| [id, node], Self::DELETED_TICKED)?;
        Self::check_node_probe_cap(tx, None)?;
        let auto_count: i64 = tx.query_row("SELECT COUNT(*) FROM ping_task WHERE auto_join", [], |r| r.get(0))?;
        if auto_count > Self::MAX_PROBES_PER_NODE {
            refuse!("新节点会自动加入 {auto_count} 个探测任务，agent 最多只跑 {} 个", Self::MAX_PROBES_PER_NODE);
        }
        Ok(id)
    }

    fn check_node_probe_cap(tx: &Transaction<'_>, only_node: Option<i64>) -> Result<()> {
        let overloaded: Option<String> = tx
            .query_row(
                "SELECT n.name FROM ping_node p JOIN node n ON n.id = p.node_id
                 WHERE ?2 IS NULL OR p.node_id = ?2
                 GROUP BY p.node_id HAVING COUNT(*) > ?1 LIMIT 1",
                params![Self::MAX_PROBES_PER_NODE, only_node],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(name) = overloaded {
            refuse!(
                "节点「{name}」会被分配超过 {} 个探测任务，agent 最多只跑这么多，多出来的会被静默丢掉",
                Self::MAX_PROBES_PER_NODE
            );
        }
        Ok(())
    }

    pub fn set_node_ping_tasks(&self, node: i64, tasks: &[i64], base: &[i64]) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !tx.prepare_cached("SELECT 1 FROM node WHERE id = ?1")?.exists([node])? {
            return Ok(false);
        }
        reconcile_assignments(&tx, base, tasks, |task| [task, node], TASK_REMOVED)?;
        Self::check_node_probe_cap(&tx, Some(node))?;
        tx.commit()?;
        Ok(true)
    }

    pub fn batch_bind_ping_tasks(&self, node_ids: &[i64], task_ids: &[i64], bind: bool) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let require = |sql, ids: &[i64], message: &str| -> Result<()> {
            let mut query = tx.prepare_cached(sql)?;
            for &id in ids {
                if !query.exists([id])? {
                    refuse!("{message}");
                }
            }
            Ok(())
        };
        require("SELECT 1 FROM node WHERE id = ?1", node_ids, "有节点已被删除，刷新后重试")?;
        if bind {
            require("SELECT 1 FROM ping_task WHERE id = ?1", task_ids, TASK_REMOVED)?;
        }
        let mut affected = 0;
        {
            let mut statement = tx.prepare_cached(if bind { LINK } else { UNLINK })?;
            for &node in node_ids {
                for &task in task_ids {
                    affected += statement.execute([task, node])?;
                }
                if bind {
                    Self::check_node_probe_cap(&tx, Some(node))?;
                }
            }
        }
        tx.commit()?;
        Ok(affected)
    }

    pub fn delete_ping_task(&self, id: i64) -> Result<()> {
        let node_ids: Vec<i64> = {
            let conn = self.conn();
            conn.execute("DELETE FROM ping_task WHERE id = ?1", [id])?;
            read_rows(&conn, "SELECT id FROM node", [], |row| row.get(0))?
        };
        for (idx, nid) in node_ids.iter().enumerate() {
            {
                let conn = self.conn();
                conn.prepare_cached("DELETE FROM ping_record WHERE node_id = ?1 AND task_id = ?2")?
                    .execute(params![nid, id])?;
            }
            if idx + 1 < node_ids.len() {
                let_waiters_in();
            }
        }
        self.conn().execute("DELETE FROM ping_record WHERE task_id = ?1", [id])?;
        Ok(())
    }

    pub fn ping_tasks_for(&self, node_id: i64) -> Result<Vec<Value>> {
        let sql = "SELECT t.id, t.target, t.interval, t.kind, t.expect_code, t.expect_keyword
                   FROM ping_task t JOIN ping_node n ON n.task_id = t.id
                   WHERE n.node_id = ?1 ORDER BY t.id";
        read_rows(&self.conn(), sql, [node_id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "target": row.get::<_, String>(1)?,
                "interval": row.get::<_, i64>(2)?,
                "kind": row.get::<_, String>(3)?,
                "expect_code": row.get::<_, i64>(4)?,
                "expect_keyword": row.get::<_, String>(5)?,
            }))
        })
    }

    pub fn update_ping_task_meta(
        &self,
        node_id: i64,
        task_id: i64,
        status_code: Option<i64>,
        cert_days: Option<i64>,
        jitter_ms: Option<i64>,
    ) -> Result<()> {
        if status_code.is_none() && cert_days.is_none() && jitter_ms.is_none() {
            return Ok(());
        }
        self.batched()?
            .prepare_cached(
                "UPDATE ping_task
                 SET last_status = COALESCE(?3, last_status),
                     last_cert_days = COALESCE(?4, last_cert_days),
                     last_jitter = COALESCE(?5, last_jitter)
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM ping_node WHERE task_id = ?1 AND node_id = ?2)",
            )?
            .execute(params![task_id, node_id, status_code, cert_days, jitter_ms])?;
        Ok(())
    }

    pub fn record_ssh_event(&self, node_id: i64, id: &str, addr: &str, now: i64) -> Result<bool> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM agent_event WHERE node_id = ?1 AND kind = 'ssh_login' AND received_at < ?2",
            params![node_id, now.saturating_sub(7 * 86_400)],
        )?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO agent_event (node_id, kind, event_key, detail, received_at)
             SELECT id, 'ssh_login', ?2, ?3, ?4 FROM node WHERE id = ?1 AND (probe_extra & 4) != 0
               AND (SELECT COUNT(*) FROM agent_event WHERE node_id = ?1 AND kind = 'ssh_login') < 4096",
            params![node_id, id, addr, now],
        )?;
        Ok(inserted != 0)
    }

    pub fn apply_chain_alert(&self, node_id: i64, task_id: i64, chain_ok: bool, now: i64) -> Result<bool> {
        let key = task_id.to_string();
        let conn = self.conn();
        if chain_ok {
            conn.execute(
                "DELETE FROM agent_event WHERE node_id = ?1 AND kind = 'tls_chain' AND event_key = ?2
                 AND EXISTS (SELECT 1 FROM ping_node WHERE task_id = ?3 AND node_id = ?1)",
                params![node_id, key, task_id],
            )?;
            return Ok(false);
        }
        let written = conn.execute(
            "INSERT INTO agent_event (node_id, kind, event_key, received_at)
             SELECT ?1, 'tls_chain', ?2, ?4 FROM ping_node AS a
             JOIN ping_task AS t ON t.id = a.task_id
             JOIN node ON node.id = a.node_id
             WHERE a.node_id = ?1 AND t.id = ?3 AND t.kind = 'http' AND node.mute_until <= ?4
             ON CONFLICT (node_id, kind, event_key) DO UPDATE SET received_at = excluded.received_at
             WHERE agent_event.received_at <= excluded.received_at - 86400",
            params![node_id, key, task_id, now],
        )?;
        Ok(written != 0)
    }

    pub fn ping_task_names(&self, node_id: i64) -> Result<Value> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, name FROM ping_task WHERE id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)",
        )?;
        let mut names = Map::new();
        for row in stmt.query_map([node_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
            let (id, name) = row?;
            names.insert(id.to_string(), json!(name));
        }
        Ok(Value::Object(names))
    }

    pub fn ping_task_meta(&self, node_id: i64) -> Result<Value> {
        let conn = self.reader();
        let mut stmt = conn.prepare(
            "SELECT id, kind, chain, interval, card_pin FROM ping_task
             WHERE id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)",
        )?;
        let mut out = Map::new();
        for row in stmt.query_map([node_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)? != 0,
            ))
        })? {
            let (id, kind, chain, interval, card_pin) = row?;
            out.insert(
                id.to_string(),
                json!({ "kind": kind, "chain": chain, "interval": interval, "card_pin": card_pin }),
            );
        }
        Ok(Value::Object(out))
    }

    pub fn focus_probes(&self, full: bool, limit: usize, only_nodes: Option<&HashSet<i64>>) -> Result<Value> {
        let lim = limit.clamp(12, 60) as i64;
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let node_sql = if full || only_nodes.is_some() {
            "SELECT id FROM node ORDER BY sort, id"
        } else {
            "SELECT id FROM node WHERE public != 0 ORDER BY sort, id"
        };
        let mut node_ids: Vec<i64> = conn
            .prepare_cached(node_sql)?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if let Some(allowed) = only_nodes {
            node_ids.retain(|id| allowed.contains(id));
        }

        let visible: HashSet<i64> = node_ids.iter().copied().collect();
        let mut pinned: HashMap<i64, (i64, String, String, String, i64)> = HashMap::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT pn.node_id, t.id, t.name, t.kind, t.chain, t.interval
                 FROM ping_task t JOIN ping_node pn ON pn.task_id = t.id
                 WHERE t.card_pin != 0 ORDER BY t.sort, t.id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let nid: i64 = r.get(0)?;
                if visible.contains(&nid) {
                    pinned.entry(nid).or_insert((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?));
                }
            }
        }

        let mut sample_q = conn.prepare_cached(
            "SELECT ts, latency FROM ping_record WHERE node_id = ?1 AND task_id = ?2 ORDER BY ts DESC LIMIT ?3",
        )?;
        let mut probes = Map::new();
        for nid in node_ids {
            let Some((tid, name, kind, chain, interval)) = pinned.remove(&nid) else {
                continue;
            };
            let mut pts: Vec<(i64, i64)> = sample_q
                .query_map(params![nid, tid, lim], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            pts.reverse();
            let total = pts.len();
            let failed = pts.iter().filter(|&&(_, lat)| lat < 0).count();
            let fail_rate = if total == 0 {
                0.0
            } else {
                (failed as f64 * 1000.0 / total as f64).round() / 10.0
            };
            let latest_ms = pts.last().and_then(|&(_, lat)| (lat >= 0).then_some(lat));
            let bars: Vec<Value> = pts
                .iter()
                .map(|&(ts, lat)| json!({ "ts": ts, "ms": (lat >= 0).then_some(lat), "ok": lat >= 0 }))
                .collect();
            probes.insert(
                nid.to_string(),
                json!({
                    "source": "ping",
                    "task_id": tid,
                    "name": name,
                    "kind": kind,
                    "chain": chain,
                    "interval": interval,
                    "latest_ms": latest_ms,
                    "fail_rate": fail_rate,
                    "bars": bars,
                }),
            );
        }
        Ok(json!({ "probes": probes }))
    }

    pub fn insert_pings(
        &self,
        node_id: i64,
        results: &[(i64, i64, i64)],
    ) -> Result<Vec<super::PushMonitorRow>> {
        let mut batch = self.batched()?;
        let mut changes = Vec::new();
        // Roll back this packet (including any pending transitions) on a
        // partial write, without discarding other agents' buffered reports.
        let packet = batch.conn.savepoint()?;
        {
            let mut assigned = packet.prepare_cached(
                "SELECT t.chain FROM ping_task t JOIN ping_node pn ON pn.task_id = t.id
                 WHERE t.id = ?1 AND pn.node_id = ?2",
            )?;
            let mut insert = packet.prepare_cached(
                "INSERT OR REPLACE INTO ping_record (node_id, task_id, ts, latency) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for &(task_id, ts, latency) in results {
                let chain: Option<String> = assigned
                    .query_row(params![task_id, node_id], |r| r.get(0))
                    .optional()?;
                let Some(chain) = chain else { continue };
                let relay = chain.trim().strip_prefix("push:").and_then(|s| s.trim().parse().ok());
                let Some(id) = relay else {
                    insert.execute(params![node_id, task_id, ts, latency])?;
                    continue;
                };
                let Some(row) = self.push_monitor_in(&packet, id, false)? else {
                    continue;
                };
                let (status, ping, msg) = if latency >= 0 {
                    ("ok", Some(latency), "AGENT_PROBE_OK")
                } else {
                    ("fail", None, "AGENT_PROBE_TIMEOUT")
                };
                let (monitor, previous, _) =
                    Self::record_push_sample(&packet, row, status, ping, msg, ts)?;
                if monitor.changed_state(previous) {
                    changes.push(monitor);
                }
            }
        }
        packet.commit()?;
        if !changes.is_empty() {
            batch.commit()?;
        }
        Ok(changes)
    }

    pub fn ping_records(&self, node_id: i64, span: Span) -> Result<(Vec<Value>, Value)> {
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let step = span.step;
        let mut out = Vec::new();
        let mut open: Vec<(i64, ProbeTally)> = Vec::new();
        let mut totals: HashMap<i64, (i64, i64)> = HashMap::new();
        let mut cur_bucket = 0i64;

        let mut push = |b: i64, task_id: i64, sample: ProbeSample| {
            if b != cur_bucket {
                flush_bucket(&mut out, &mut open, cur_bucket * step);
                cur_bucket = b;
            }
            let acc = totals.entry(task_id).or_insert((0, 0));
            acc.0 += sample.lost;
            acc.1 += sample.answered + sample.lost;
            if let Some((_, tally)) = open.iter_mut().find(|(id, _)| *id == task_id) {
                tally.add(sample);
            } else {
                let mut tally = ProbeTally::default();
                tally.add(sample);
                open.push((task_id, tally));
            }
        };

        let mut raw_from = span.since;
        if span.hourly {
            let mark = rolled_watermark(&conn)?.unwrap_or(i64::MIN);
            let newest: Option<i64> = conn
                .prepare_cached("SELECT MAX(ts) FROM ping_record WHERE node_id = ?1")?
                .query_row([node_id], |r| r.get(0))?;
            raw_from = raw_from.max(mark).max(newest.unwrap_or(0) - DETAIL_DAYS * 86_400);
            let mut stmt = conn.prepare_cached(PING_HOURS)?;
            let mut rows = stmt.query(params![node_id, span.since, step, mark])?;
            while let Some(r) = rows.next()? {
                push(
                    r.get(0)?,
                    r.get(1)?,
                    ProbeSample {
                        answered: r.get(2)?,
                        lost: r.get(3)?,
                        median: r.get(4)?,
                        lo: r.get(5)?,
                        hi: r.get(6)?,
                    },
                );
            }
        }
        {
            let mut stmt = conn.prepare_cached(PING_ROWS)?;
            let mut rows = stmt.query(params![node_id, raw_from, step])?;
            while let Some(r) = rows.next()? {
                push(r.get(0)?, r.get(1)?, ProbeSample::from_latency(r.get(2)?));
            }
        }
        flush_bucket(&mut out, &mut open, cur_bucket * step);

        let order_rank: HashMap<i64, usize> = conn
            .prepare_cached("SELECT id FROM ping_task ORDER BY sort, id")?
            .query_map([], |r| r.get::<_, i64>(0))?
            .enumerate()
            .map(|(i, id)| id.map(|v| (v, i)))
            .collect::<Result<_, _>>()?;
        drop(conn);
        drop(reader);

        out.sort_by_cached_key(|row| {
            row["task_id"].as_i64().and_then(|id| order_rank.get(&id).copied()).unwrap_or(usize::MAX)
        });
        let loss: Map<String, Value> = totals
            .into_iter()
            .filter(|(_, (lost, _))| *lost > 0)
            .map(|(tid, (lost, total))| (tid.to_string(), json!(100.0 * lost as f64 / total as f64)))
            .collect();
        Ok((out, Value::Object(loss)))
    }

    pub fn latency_matrix(&self, hours: i64, full: bool, now: i64) -> Result<Value> {
        self.latency_matrix_filtered(hours, full, now, None)
    }

    pub fn latency_matrix_filtered(
        &self,
        hours: i64,
        full: bool,
        now: i64,
        only_nodes: Option<&HashSet<i64>>,
    ) -> Result<Value> {
        let clamped_hours = hours.clamp(1, MAX_RETENTION_DAYS * 24);
        let since = now.saturating_sub(clamped_hours * 3_600);
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let mark = rolled_watermark(&conn)?.unwrap_or(i64::MIN);

        let node_sql = if full || only_nodes.is_some() {
            "SELECT id, name, country FROM node ORDER BY sort, id"
        } else {
            "SELECT id, name, country FROM node WHERE public != 0 ORDER BY sort, id"
        };
        let mut nodes: Vec<(i64, String, String)> = conn
            .prepare_cached(node_sql)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        if let Some(allowed) = only_nodes {
            nodes.retain(|(id, _, _)| allowed.contains(id));
        }
        let visible_nodes: HashSet<i64> = nodes.iter().map(|&(id, _, _)| id).collect();

        let mut assigned_tasks = HashSet::new();
        {
            let mut stmt = conn.prepare_cached("SELECT task_id, node_id FROM ping_node")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let tid: i64 = r.get(0)?;
                let nid: i64 = r.get(1)?;
                if visible_nodes.contains(&nid) {
                    assigned_tasks.insert(tid);
                }
            }
        }

        let mut tasks_json = Vec::new();
        let mut visible_tasks = HashSet::new();
        let mut fallback_jitter: HashMap<i64, Option<i64>> = HashMap::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT id, name, kind, last_status, last_cert_days, last_jitter, chain
                 FROM ping_task ORDER BY sort, id",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let chain: String = r.get(6)?;
                if chain.trim().starts_with("push:") || (!full && !assigned_tasks.contains(&id)) {
                    continue;
                }
                let cert_days: Option<i64> = r.get(4)?;
                let last_jitter: Option<i64> = r.get(5)?;
                visible_tasks.insert(id);
                fallback_jitter.insert(id, last_jitter);
                tasks_json.push(json!({
                    "id": id,
                    "name": r.get::<_, String>(1)?,
                    "kind": r.get::<_, String>(2)?,
                    "last_status": r.get::<_, Option<i64>>(3)?,
                    "last_cert_days": cert_days,
                    "cert_days": cert_days,
                    "last_jitter": last_jitter,
                }));
            }
        }

        let mut cells_json = Vec::new();
        let mut nodes_json = Vec::with_capacity(nodes.len());
        let mut newest_q = conn.prepare_cached("SELECT MAX(ts) FROM ping_record WHERE node_id = ?1")?;
        let mut hour_q = conn.prepare_cached(
            "SELECT task_id, answered, lost, latency, hi FROM ping_hour
             WHERE node_id = ?1 AND ts >= ?2 AND ts < ?3
               AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)
             ORDER BY ts",
        )?;
        let mut raw_q = conn.prepare_cached(
            "SELECT task_id, latency FROM ping_record
             WHERE node_id = ?1 AND ts >= ?2
               AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)
             ORDER BY ts",
        )?;

        for (node_id, name, country) in nodes {
            let mut by_task: HashMap<i64, MatrixCellAcc> = HashMap::new();
            let raw_from = if clamped_hours > DETAIL_DAYS * 24 {
                let newest: Option<i64> = newest_q.query_row([node_id], |r| r.get(0))?;
                since.max(mark).max(newest.unwrap_or(0) - DETAIL_DAYS * 86_400)
            } else {
                since
            };
            if raw_from > since {
                let mut rows = hour_q.query(params![node_id, since, raw_from])?;
                while let Some(r) = rows.next()? {
                    let tid: i64 = r.get(0)?;
                    if !visible_tasks.contains(&tid) {
                        continue;
                    }
                    by_task.entry(tid).or_default().push_hour(
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                        r.get(3)?,
                        r.get(4)?,
                    );
                }
            }
            {
                let mut rows = raw_q.query(params![node_id, raw_from])?;
                while let Some(r) = rows.next()? {
                    let tid: i64 = r.get(0)?;
                    if !visible_tasks.contains(&tid) {
                        continue;
                    }
                    by_task.entry(tid).or_default().push_raw(r.get(1)?);
                }
            }

            let mut node_cells = Map::new();
            let mut tids: Vec<i64> = by_task.keys().copied().collect();
            tids.sort_unstable();
            for tid in tids {
                let Some(mut acc) = by_task.remove(&tid) else { continue };
                let total = acc.answered + acc.lost;
                if total == 0 {
                    continue;
                }
                let loss_pct = (acc.lost as f64 * 10_000.0 / total as f64).round() / 100.0;
                let (med, p95, avg, jitter) = if acc.answered == 0 || acc.weighted.is_empty() {
                    (None, None, None, None)
                } else {
                    acc.weighted.sort_unstable_by_key(|&(lat, _)| lat);
                    let avg_val = (acc.sum_ms as f64 * 10.0 / acc.answered as f64).round() / 10.0;
                    let j_val = acc
                        .jitter_sum
                        .saturating_add(acc.jitter_pairs / 2)
                        .checked_div(acc.jitter_pairs)
                        .map(|v| v as i64)
                        .or_else(|| fallback_jitter.get(&tid).copied().flatten());
                    (
                        Some(weighted_median(&acc.weighted, acc.answered)),
                        Some(weighted_percentile(&acc.weighted, acc.answered, 95)),
                        Some(avg_val),
                        j_val,
                    )
                };
                node_cells.insert(
                    tid.to_string(),
                    json!({
                        "latest": acc.latest_ms, "avg": avg, "median_ms": med, "p95_ms": p95,
                        "loss": loss_pct, "loss_pct": loss_pct, "samples": total, "jitter": jitter,
                    }),
                );
                cells_json.push(json!({
                    "node_id": node_id, "task_id": tid, "latest": acc.latest_ms, "avg": avg,
                    "median_ms": med, "p95_ms": p95, "loss_pct": loss_pct, "samples": total, "jitter": jitter,
                }));
            }
            nodes_json.push(json!({ "id": node_id, "node_id": node_id, "name": name, "country": country, "cells": node_cells }));
        }

        Ok(json!({ "hours": clamped_hours, "nodes": nodes_json, "tasks": tasks_json, "cells": cells_json }))
    }

    fn visit_probe_windows(
        &self,
        selection: Option<&[i64]>,
        now: i64,
        minimum: i64,
        mut visit: impl FnMut(i64, ProbeWindow),
    ) -> Result<()> {
        let low = minimum.clamp(60, 1_800);
        let high = low.max(900);
        let mut reader = self.reader();
        let snapshot = reader.transaction()?;
        let all;
        let nodes = match selection {
            Some(ids) => ids,
            None => {
                all = snapshot
                    .prepare_cached("SELECT DISTINCT node_id FROM ping_node")?
                    .query_map([], |r| r.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                &all
            }
        };
        let mut query = snapshot.prepare_cached(
            "SELECT t.id, t.name, t.kind = 'icmp', t.interval FROM ping_node pn
             JOIN ping_task t ON t.id = pn.task_id WHERE pn.node_id = ?1 ORDER BY pn.task_id",
        )?;
        let mut tasks = Vec::new();
        for &node in nodes {
            let mut assignments = query.query([node])?;
            while let Some(row) = assignments.next()? {
                let interval = row.get::<_, i64>(3)?;
                let window = interval.saturating_mul(3).clamp(low, high);
                tasks.push(ProbeWindow {
                    task: row.get(0)?,
                    name: row.get(1)?,
                    icmp: row.get(2)?,
                    since: now.saturating_sub(window),
                    samples: 0,
                    losses: 0,
                });
            }
            if !tasks.is_empty() {
                ProbeWindow::count(&snapshot, node, &mut tasks)?;
                for task in tasks.drain(..) {
                    visit(node, task);
                }
            }
        }
        Ok(())
    }

    pub fn recent_ping_loss(&self, ids: &[i64], now: i64) -> Result<HashMap<i64, (String, f64)>> {
        self.recent_ping_loss_window(ids, now, DEFAULT_LOSS_WINDOW)
    }

    pub fn recent_ping_loss_window(
        &self,
        node_ids: &[i64],
        now: i64,
        min_window_secs: i64,
    ) -> Result<HashMap<i64, (String, f64)>> {
        let mut worst = HashMap::new();
        if node_ids.is_empty() {
            return Ok(worst);
        }
        self.visit_probe_windows(Some(node_ids), now, min_window_secs, |node, task| {
            if task.samples > 0 {
                let pct = 100.0 * task.losses as f64 / task.samples as f64;
                if worst.get(&node).is_none_or(|(_, cur)| pct > *cur) {
                    worst.insert(node, (task.name, pct));
                }
            }
        })?;
        Ok(worst)
    }

    pub fn probe_diag_summary(&self, now: i64) -> Result<HashMap<i64, ProbeDiagSummary>> {
        let mut output = HashMap::<_, ProbeDiagSummary>::new();
        self.visit_probe_windows(None, now, DEFAULT_LOSS_WINDOW, |node, task| {
            // Unlike the loss alert, diagnosis requires at least two samples.
            if task.samples < 2 {
                return;
            }
            let dead = task.samples == task.losses;
            let diag = output.entry(node).or_default();
            diag.total += 1;
            diag.dead += u32::from(dead);
            if task.icmp {
                diag.icmp_ok += u32::from(!dead);
            } else {
                diag.tcp_http_total += 1;
                diag.tcp_http_dead += u32::from(dead);
            }
        })?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Node, PushMonitorInput};

    #[test]
    fn edited_assignments_preserve_concurrent_links_and_roll_back_missing_targets() -> Result<()> {
        let db = Db::open(":memory:")?;
        let a = db.create_node(&Node::default(), "a")?;
        let b = db.create_node(&Node::default(), "b")?;
        let mut task = PingTask { name: "first".into(), nodes: vec![a], ..Default::default() };
        task.id = db.save_ping_task(&task)?;
        let other = db.save_ping_task(&PingTask::default())?;
        assert_eq!(db.batch_bind_ping_tasks(&[b], &[other, task.id], true)?, 2);
        task.base = Some(vec![a]);
        task.nodes.clear();
        db.save_ping_task(&task)?;
        assert_eq!(db.ping_tasks()?[0].nodes, [b]);
        assert!(db.set_node_ping_tasks(b, &[999], &[other]).is_err());
        assert!(db.set_node_ping_tasks(b, &[], &[task.id])?);
        let tasks = db.ping_tasks()?;
        assert!(tasks[0].nodes.is_empty());
        assert_eq!(tasks[1].nodes, [b]);
        Ok(())
    }

    #[test]
    fn loss_and_diagnosis_keep_distinct_sample_thresholds_and_windows() {
        for tasks in [4, 25, 64] {
            let db = Db::open(":memory:").unwrap();
            let src = db.create_node(&Node::default(), "test-node").unwrap();
            let add_task = |index: usize, kind: &str, interval| {
                db.save_ping_task(&PingTask {
                    name: format!("task-{index}"),
                    target: "example.test".into(),
                    nodes: vec![src],
                    kind: kind.into(),
                    interval,
                    ..Default::default()
                }).unwrap()
            };
            let quick = add_task(0, "icmp", 5);
            let slow = add_task(1, "tcp", 300);
            let single = add_task(2, "http", 60);
            for index in 3..tasks {
                add_task(index, "tcp", 60);
            }
            let now = 1_770_000_000;
            assert!(db.probe_diag_summary(now).unwrap().is_empty());
            assert!(db.recent_ping_loss(&[src], now).unwrap().is_empty());
            db.insert_pings(src, &[
                (quick, now - 181, -1),
                (quick, now - 180, 1),
                (quick, now, -1),
                (slow, now - 901, 12),
                (slow, now - 900, -1),
                (slow, now - 100, -1),
                (single, now - 1, -1),
            ]).unwrap();
            db.commit_batch();
            let diag = db.probe_diag_summary(now).unwrap()[&src];
            assert_eq!((diag.total, diag.dead, diag.icmp_ok), (2, 1, 1));
            assert_eq!((diag.tcp_http_total, diag.tcp_http_dead), (1, 1));
            let losses = db.recent_ping_loss(&[src, src, 999], now).unwrap();
            assert_eq!(losses.len(), 1);
            assert_eq!(losses[&src], ("task-1".into(), 100.0));
            db.insert_pings(src, &[(slow, now, 1)]).unwrap();
            db.commit_batch();
            assert_eq!(db.recent_ping_loss(&[src], now).unwrap()[&src], ("task-2".into(), 100.0));
            let short = db.recent_ping_loss_window(&[src], now, 60).unwrap();
            assert_eq!(short[&src], ("task-0".into(), 100.0));
        }
    }

    #[test]
    fn ping_relay_feeds_push_monitor_and_stays_hidden_from_matrix() {
        let db = Db::open(":memory:").unwrap();
        let src = db.create_node(&Node { name: "SRC".into(), public: true, ..Default::default() }, "t1").unwrap();
        let dst = db.create_node(&Node { name: "DST".into(), public: true, ..Default::default() }, "t2").unwrap();
        let (pm_id, _) = db
            .create_push_monitor(&PushMonitorInput {
                name: "Relay".into(),
                group_name: "card".into(),
                interval_secs: 60,
                grace_secs: 60,
                notify: true,
                public: true,
                node_id: Some(dst),
                chain: "SRC -> DST".into(),
                alert_after: 3,
            })
            .unwrap();
        let tid = db
            .save_ping_task(&PingTask {
                name: "RelayTask".into(),
                target: "1.1.1.1".into(),
                interval: 60,
                nodes: vec![src],
                kind: "icmp".into(),
                chain: format!("push:{pm_id}"),
                ..Default::default()
            })
            .unwrap();
        let now = 1_770_000_600i64;
        db.insert_pings(src, &[(tid, now, 32)]).unwrap();
        let pms = db.public_push_monitors(now + 5, true, None).unwrap();
        let hit = pms.iter().find(|v| v["id"].as_i64() == Some(pm_id)).unwrap();
        assert_eq!(hit["last_ping_ms"].as_i64(), Some(32));
        let matrix = db.latency_matrix(1, true, now + 5).unwrap();
        assert!(matrix["tasks"].as_array().unwrap().iter().all(|t| t["id"].as_i64() != Some(tid)));

        let samples = [
            (tid, now + 60, -1),
            (tid, now + 120, -1),
            (tid, now + 180, -1),
            (tid, now + 240, -1),
            (tid, now + 300, 42),
            (tid, now + 360, 41),
        ];
        assert!(db.insert_pings(dst, &samples).unwrap().is_empty());

        db.execute_for_test(
            "CREATE TEMP TRIGGER reject_fourth BEFORE INSERT ON push_sample
             WHEN NEW.ts = 1770000840 BEGIN SELECT RAISE(ABORT,'test failure'); END;",
        );
        assert!(db.insert_pings(src, &samples).is_err());
        db.execute_for_test("DROP TRIGGER reject_fourth");
        let prior = db.push_monitor(pm_id, false).unwrap().unwrap();
        assert_eq!((prior.last_push_at, prior.fail_streak), (now, 0));

        let generation = db.rollback_gen();
        let edges = db.insert_pings(src, &samples).unwrap();
        assert_eq!(edges.len(), 2);
        assert_eq!((edges[0].down_since, edges[0].fail_streak), (now + 180, 3));
        assert_eq!(edges[0].last_msg, "AGENT_PROBE_TIMEOUT");
        assert_eq!((edges[1].down_since, edges[1].last_ping_ms), (0, Some(42)));
        assert_eq!(edges[1].last_push_at, now + 300);
        assert!(db.current().is_autocommit());
        assert_eq!(db.rollback_gen(), generation);
        assert!(!db.batch_lost());

        // No edge: preserve the normal one-second batching path.
        assert!(db.insert_pings(src, &[(tid, now + 420, 40)]).unwrap().is_empty());
        assert!(!db.current().is_autocommit());
    }

    #[test]
    fn explicit_batch_commit_reports_deferred_failure_once() {
        let db = Db::open(":memory:").unwrap();
        db.execute_for_test(
            "PRAGMA foreign_keys = ON;
             CREATE TEMP TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TEMP TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
        );
        let generation = db.rollback_gen();
        let batch = db.batched().unwrap();
        batch.execute("INSERT INTO child VALUES (1)", []).unwrap();
        assert!(batch.commit().is_err());
        assert!(db.batch_lost());
        assert!(!db.batch_lost());
        assert_eq!(db.rollback_gen(), generation + 1);
        assert!(db.current().is_autocommit());
    }
}
