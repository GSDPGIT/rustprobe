//! Latency/HTTP/ICMP probe tasks, node assignments, card sparklines, and blockage diagnosis.

use super::sql::*;
use std::collections::{HashMap, HashSet};

use serde_json::Map;

use super::models::{CertificateCheck, PingTask, ProbeDiagSummary, Span};
use super::schema::next_id;
use super::telemetry::rolled_watermark;
use super::{let_waiters_in, DETAIL_DAYS, PING_HOURS, PING_ROWS};

pub(super) struct ProbeSample { pub answered: i64, pub lost: i64, pub median: Option<i64>, pub lo: Option<i64>, pub hi: Option<i64> }

impl ProbeSample {
    pub(super) fn from_latency(latency: i64) -> Self {
        let hit = (latency >= 0).then_some(latency);
        Self { answered: i64::from(hit.is_some()), lost: i64::from(hit.is_none()), median: hit, lo: hit, hi: hit }
    }
}

#[derive(Default)]
pub(super) struct ProbeTally {
    weighted: Vec<(i64, i64)>,
    answered: i64,
    lost: i64,
    low: Option<i64>,
    high: Option<i64>,
}

impl ProbeTally {
    pub(super) fn add(&mut self, sample: ProbeSample) {
        if let Some(value) = sample.median {
            self.weighted.push((value, sample.answered));
            self.answered += sample.answered;
        }
        self.lost += sample.lost;
        self.low = self.low.into_iter().chain(sample.lo).min();
        self.high = self.high.max(sample.hi);
    }

    // Locate both middle ranks in a single pass without expanding hourly weights.
    fn midpoint(&mut self) -> Option<i64> {
        self.weighted.sort_unstable();
        let mut lower = None;
        let mut through = 0;
        for &(value, weight) in &self.weighted {
            through += weight;
            if through >= (self.answered + 1) / 2 {
                let left = *lower.get_or_insert(value);
                if through > self.answered / 2 {
                    return Some(((i128::from(left) + i128::from(value)) / 2) as i64);
                }
            }
        }
        None
    }

    pub(super) fn finish(&mut self) -> ProbeSample {
        let result = ProbeSample {
            median: self.midpoint(),
            answered: std::mem::take(&mut self.answered),
            lost: std::mem::take(&mut self.lost),
            lo: self.low.take(),
            hi: self.high.take(),
        };
        self.weighted.clear();
        result
    }
}

// Each assigned task owns one output lane. Keep a single spill lane for
// unmatched ids, in encounter order, just like the old stable sort.
#[derive(Default)]
struct Lane {
    rank: usize,
    queued: bool,
    missed: i64,
    samples: i64,
    tally: ProbeTally,
}

impl Lane {
    fn finish(&mut self, task_id: i64, ts: i64) -> Value {
        self.queued = false;
        let sample = self.tally.finish();
        let mut point = json!({ "task_id": task_id, "ts": ts, "latency": sample.median });
        if let Some((lo, hi)) = sample.lo.zip(sample.hi).filter(|(lo, hi)| hi > lo) {
            point["band"] = json!([lo, hi]);
        }
        if sample.lost > 0 {
            let count = sample.answered + sample.lost;
            point["loss"] = ((100 * sample.lost + count - 1) / count).into();
        }
        point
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

    // The certificate pass needs neither the other protocols nor assignments.
    pub(crate) fn certificate_checks(&self) -> Result<Vec<CertificateCheck>> {
        read_rows(&self.conn(), CertificateCheck::HTTP, [], CertificateCheck::decode)
    }

    pub fn ping_tasks(&self) -> Result<Vec<PingTask>> {
        let conn = self.conn();
        let mut tasks = read_rows(&conn, PingTask::LIST, [], PingTask::decode)?;
        if tasks.is_empty() { return Ok(tasks); }
        let mut members: HashMap<_, _> = tasks.iter_mut().map(|t| (t.id, &mut t.nodes)).collect();
        let mut links = conn.prepare_cached("SELECT task_id, node_id FROM ping_node ORDER BY task_id, node_id")?;
        let mut cursor = links.query([])?;
        while let Some(link) = cursor.next()? {
            let id: i64 = link.get(0)?;
            let node = link.get(1)?;
            if let Some(ids) = members.get_mut(&id) { ids.push(node); }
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
        let overloaded: Option<String> = match only_node {
            Some(id) => read_optional(
                tx,
                "SELECT name FROM node WHERE id = ?2
                 AND (SELECT COUNT(*) FROM ping_node WHERE node_id = ?2) > ?1",
                [Self::MAX_PROBES_PER_NODE, id],
                |row| row.get(0),
            )?,
            None => read_optional(
                tx,
                "SELECT n.name FROM ping_node p JOIN node n ON n.id = p.node_id
                 GROUP BY p.node_id HAVING COUNT(*) > ?1 LIMIT 1",
                [Self::MAX_PROBES_PER_NODE],
                |row| row.get(0),
            )?,
        };
        if let Some(name) = overloaded {
            refuse!(
                "节点「{name}」会被分配超过 {} 个探测任务，agent 最多只跑这么多，多出来的会被静默丢掉",
                Self::MAX_PROBES_PER_NODE
            );
        }
        Ok(())
    }

    pub fn set_node_ping_tasks(&self, node: i64, tasks: &[i64], base: &[i64]) -> Result<bool> {
        self.write(TransactionBehavior::Deferred, |tx| {
            if !tx.prepare_cached("SELECT 1 FROM node WHERE id = ?1")?.exists([node])? {
                return Ok(false);
            }
            reconcile_assignments(tx, base, tasks, |task| [task, node], TASK_REMOVED)?;
            Self::check_node_probe_cap(tx, Some(node))?;
            Ok(true)
        })
    }

    pub fn batch_bind_ping_tasks(&self, node_ids: &[i64], task_ids: &[i64], bind: bool) -> Result<usize> {
        self.write(TransactionBehavior::Deferred, |tx| {
            let nodes = serde_json::to_string(node_ids)?;
            let tasks = serde_json::to_string(task_ids)?;
            let missing = |sql, selection: &str| tx.prepare_cached(sql)?.exists([selection]);
            if missing("SELECT 1 FROM json_each(?1) WHERE value NOT IN (SELECT id FROM node)", &nodes)? {
                refuse!("有节点已被删除，刷新后重试");
            }
            if !bind {
                let sql = "DELETE FROM ping_node WHERE task_id IN (SELECT value FROM json_each(?1))
                           AND node_id IN (SELECT value FROM json_each(?2))";
                return Ok(tx.prepare_cached(sql)?.execute((&tasks, &nodes))?);
            }
            if missing("SELECT 1 FROM json_each(?1) WHERE value NOT IN (SELECT id FROM ping_task)", &tasks)? {
                refuse!("{TASK_REMOVED}");
            }
            // Keep the first offending node deterministic and cap intermediate
            // writes at a single node's assignment set, even for large batches.
            let mut link = tx.prepare_cached(
                "INSERT OR IGNORE INTO ping_node (task_id, node_id) SELECT value, ?2 FROM json_each(?1)"
            )?;
            let mut affected = 0;
            for &node in node_ids {
                affected += link.execute((&tasks, node))?;
                Self::check_node_probe_cap(tx, Some(node))?;
            }
            Ok(affected)
        })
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
        let sql = "UPDATE ping_task SET
                   last_status = COALESCE(?3, last_status),
                   last_cert_days = COALESCE(?4, last_cert_days),
                   last_jitter = COALESCE(?5, last_jitter)
                   WHERE id = ?1 AND EXISTS (SELECT 1 FROM ping_node WHERE task_id = ?1 AND node_id = ?2)";
        if status_code.or(cert_days).or(jitter_ms).is_some() {
            let values = (task_id, node_id, status_code, cert_days, jitter_ms);
            self.batched()?.prepare_cached(sql)?.execute(values)?;
        }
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

    // Read both maps from one snapshot. A malformed metadata field should
    // not hide valid names (or vice versa), as with the two legacy queries.
    pub fn ping_labels(&self, node: i64) -> Result<(Map<String, Value>, Map<String, Value>)> {
        let reader = self.reader();
        let mut query = reader.prepare_cached(
            "SELECT id, name, kind, chain, interval, card_pin FROM ping_task
             WHERE id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)",
        )?;
        let mut rows = query.query([node])?;
        let mut names = Some(Map::new());
        let mut meta = Some(Map::new());
        while let Some(row) = rows.next()? {
            let key = row.get::<_, i64>(0)?.to_string();
            let details = || -> rusqlite::Result<Value> {
                Ok(json!({
                    "kind": row.get::<_, String>(2)?,
                    "chain": row.get::<_, String>(3)?,
                    "interval": row.get::<_, i64>(4)?,
                    "card_pin": row.get::<_, i64>(5)? != 0,
                }))
            };
            let append = |mut map: Map<String, Value>, id, value: rusqlite::Result<Value>| {
                map.insert(id, value.ok()?);
                Some(map)
            };
            names = names.and_then(|map| append(map, key.clone(), row.get(1).map(Value::String)));
            meta = meta.and_then(|map| append(map, key, details()));
        }
        Ok((names.unwrap_or_default(), meta.unwrap_or_default()))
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
        let mut node_ids: Vec<i64> = read_rows(&conn, node_sql, [], |r| r.get(0))?;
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
                    if let std::collections::hash_map::Entry::Vacant(slot) = pinned.entry(nid) {
                        slot.insert((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?));
                    }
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
            let mut samples = sample_q.query(params![nid, tid, lim])?;
            let mut bars = Vec::new();
            let mut failed = 0;
            let mut latest_ms = None;
            while let Some(row) = samples.next()? {
                let ts: i64 = row.get(0)?;
                let latency: i64 = row.get(1)?;
                let ms = (latency >= 0).then_some(latency);
                if bars.is_empty() { latest_ms = ms; }
                failed += usize::from(ms.is_none());
                bars.push(json!({ "ts": ts, "ms": ms, "ok": ms.is_some() }));
            }
            bars.reverse();
            let total = bars.len();
            let fail_rate = (failed as f64 * 1000.0 / total.max(1) as f64).round() / 10.0;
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
    ) -> Result<Vec<super::PushCheckRow>> {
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
                let Some(row) = self.push_check_in(&packet, id, false)? else {
                    continue;
                };
                let (status, ping, msg) = if latency >= 0 {
                    ("ok", Some(latency), "AGENT_PROBE_OK")
                } else {
                    ("fail", None, "AGENT_PROBE_TIMEOUT")
                };
                let (check, previous, _) =
                    Self::record_push_sample(&packet, row, status, ping, msg, ts)?;
                if check.changed_state(previous) {
                    changes.push(check);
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
        let tx = reader.transaction()?;
        let assigned: Vec<i64> = read_rows(&tx,
            "SELECT t.id FROM ping_task t JOIN ping_node pn ON pn.task_id=t.id
             WHERE pn.node_id=?1 ORDER BY t.sort,t.id", [node_id], |r| r.get(0))?;
        let spill = assigned.len();
        let mut output = vec![Vec::new(); spill + 1];
        let mut lanes: HashMap<_, _> = assigned.into_iter().enumerate()
            .map(|(rank, id)| (id, Lane { rank, ..Lane::default() })).collect();

        let mut pending = Vec::new();
        let mut bucket = 0;
        let step = span.step;
        let mut flush = |lanes: &mut HashMap<i64, Lane>, pending: &mut Vec<i64>, slot| {
            for task in pending.drain(..) {
                let lane = lanes.get_mut(&task).expect("queued task has a lane");
                output[lane.rank].push(lane.finish(task, slot * step));
            }
        };
        let mut scan = |sql, args: &[&dyn rusqlite::ToSql], hourly: bool| -> Result<()> {
            let mut statement = tx.prepare_cached(sql)?;
            let mut cursor = statement.query(args)?;
            while let Some(row) = cursor.next()? {
                let slot: i64 = row.get(0)?;
                if bucket != slot {
                    flush(&mut lanes, &mut pending, bucket);
                    bucket = slot;
                }
                let task = row.get(1)?;
                let sample = if hourly {
                    ProbeSample {
                        answered: row.get(2)?, lost: row.get(3)?, median: row.get(4)?,
                        lo: row.get(5)?, hi: row.get(6)?,
                    }
                } else {
                    ProbeSample::from_latency(row.get(2)?)
                };
                let lane = lanes.entry(task).or_insert_with(|| Lane { rank: spill, ..Lane::default() });
                if !std::mem::replace(&mut lane.queued, true) {
                    pending.push(task);
                }
                lane.missed += sample.lost;
                lane.samples += sample.answered + sample.lost;
                lane.tally.add(sample);
            }
            Ok(())
        };

        let mut since = span.since;
        if span.hourly {
            let mark = rolled_watermark(&tx)?.unwrap_or(i64::MIN);
            let newest: Option<i64> = tx.prepare_cached("SELECT MAX(ts) FROM ping_record WHERE node_id = ?1")?
                .query_row([node_id], |row| row.get(0))?;
            scan(PING_HOURS, params![node_id, since, step, mark], true)?;
            since = since.max(mark).max(newest.unwrap_or(0) - DETAIL_DAYS * 86_400);
        }
        scan(PING_ROWS, params![node_id, since, step], false)?;
        drop(tx);
        drop(reader);
        flush(&mut lanes, &mut pending, bucket);

        let loss = lanes.into_iter().filter(|(_, l)| l.missed > 0).map(|(id, l)| {
            (id.to_string(), json!(100.0 * l.missed as f64 / l.samples as f64))
        }).collect();
        Ok((output.into_iter().flatten().collect(), Value::Object(loss)))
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
        self.snapshot(|snapshot| {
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
                    ProbeWindow::count(snapshot, node, &mut tasks)?;
                    for task in tasks.drain(..) {
                        visit(node, task);
                    }
                }
            }
            Ok(())
        })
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
impl PingTask {
    pub(crate) fn fixture(node: i64, name: &str, target: &str, kind: &str, interval: i64) -> Self {
        Self {
            name: name.into(),
            target: target.into(),
            kind: kind.into(),
            nodes: vec![node],
            interval,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Node, PushCheckInput};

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
            let db = Db::memory();
            let src = db.create_node(&Node::default(), "test-node").unwrap();
            let add_task = |index: usize, kind: &str, interval| {
                let task = PingTask::fixture(src, &format!("task-{index}"), "example.test", kind, interval);
                db.save_ping_task(&task).unwrap()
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
    fn ping_relay_feeds_push_check_and_stays_hidden_from_matrix() {
        let db = Db::memory();
        let src = db.seed_node("SRC", true, "t1");
        let dst = db.seed_node("DST", true, "t2");
        let (pm_id, _) = db
            .create_push_check(&PushCheckInput {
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
        let mut relay = PingTask::fixture(src, "RelayTask", "1.1.1.1", "icmp", 60);
        relay.chain = format!("push:{pm_id}");
        let tid = db.save_ping_task(&relay).unwrap();
        let now = 1_770_000_600i64;
        db.insert_pings(src, &[(tid, now, 32)]).unwrap();
        let pms = db.public_push_checks(now + 5, true, None).unwrap();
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
        let prior = db.push_check(pm_id, false).unwrap().unwrap();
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
        let db = Db::memory();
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
