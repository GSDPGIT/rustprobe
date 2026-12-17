//! Latency/HTTP/ICMP probe tasks, node assignments, card sparklines, and blockage diagnosis.

use super::sql::*;
use super::{ProbeScope, PushCheckRow, TaskSelection};

use super::models::{CertificateCheck, PingTask, ProbeDiagSummary, Span};
use super::schema::next_id;
use super::telemetry::{history_nodes, rolled_watermark};
use super::{DETAIL_SECONDS, PING_HOURS, PING_ROWS};

// SQL for metadata and alerts binds the same keys in opposite orders.
// Keep the pair named from receipt through both writes.
pub(crate) struct ProbeOrigin {
    pub node: i64,
    pub task: i64,
}

#[derive(Default, Debug)]
pub(super) struct ProbeSample {
    pub answered: i64,
    pub lost: i64,
    pub median: Option<i64>,
    pub lo: Option<i64>,
    pub hi: Option<i64>,
}

impl ProbeSample {
    pub(super) const ARCHIVE: &str = "INSERT OR REPLACE INTO ping_hour
        (node_id, task_id, ts, answered, lost, latency, lo, hi)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)";

    pub(super) fn store(self, writer: &mut rusqlite::Statement<'_>, node: i64, task: i64, hour: i64) -> Result<usize> {
        let fields = (node, task, hour, self.answered, self.lost, self.median, self.lo, self.hi);
        Ok(writer.execute(fields)?)
    }

    pub(super) fn from_latency(latency: i64) -> Self {
        let hit = (latency >= 0).then_some(latency);
        let answered = i64::from(hit.is_some());
        let lost = i64::from(hit.is_none());
        Self { answered, lost, median: hit, lo: hit, hi: hit }
    }
}

#[derive(Default, Debug)]
pub(super) struct ProbeTally {
    weighted: Vec<(i64, i64)>,
    summary: ProbeSample,
}

// Resolve ordered, one-based ranks without expanding weights. An incomplete
// window leaves missing ranks explicit, so only the grid falls back to max.
pub(super) fn weighted_ranks<W: Copy + Into<i128>, const N: usize>(
    samples: &mut [(i64, W)], targets: [i128; N],
) -> [Option<i64>; N] {
    samples.sort_unstable_by_key(|point| point.0);
    let mut remaining = samples.iter();
    let mut through = 0i128;
    let mut selected = None;
    targets.map(|target| {
        while through < target || selected.is_none() {
            let &(value, weight) = remaining.next()?;
            through += weight.into();
            selected = Some(value);
        }
        selected
    })
}

impl ProbeTally {
    pub(super) fn add(&mut self, sample: ProbeSample) {
        let total = &mut self.summary;
        if let Some(value) = sample.median {
            self.weighted.push((value, sample.answered));
            total.answered += sample.answered;
        }
        total.lost += sample.lost;
        total.lo = total.lo.into_iter().chain(sample.lo).min();
        total.hi = total.hi.max(sample.hi);
    }

    pub(super) fn finish(&mut self) -> ProbeSample {
        let mut sample = std::mem::take(&mut self.summary);
        let count = i128::from(sample.answered);
        let ranks = [(count + 1) / 2, count / 2 + 1];
        let [lo, hi] = weighted_ranks(&mut self.weighted, ranks);
        sample.median = lo.zip(hi).map(|(a, b)| ((i128::from(a) + i128::from(b)) / 2) as i64);
        self.weighted.clear();
        sample
    }
}

// Each assigned task owns one output lane. Keep a single spill lane for
// unmatched ids, in encounter order, just like the old stable sort.
#[derive(Default, Debug)]
struct Lane {
    queued: bool,
    missed: i64,
    samples: i64,
    tally: ProbeTally,
}

// The keys follow the existing JSON map order. No map or per-key strings
// are allocated for the thousands of samples in a history response.
#[derive(Debug, serde::Serialize)]
pub(crate) struct ProbePoint {
    #[serde(rename = "band", skip_serializing_if = "Option::is_none")]
    range_band: Option<[i64; 2]>,
    latency: Option<i64>,
    #[serde(rename = "loss", skip_serializing_if = "Option::is_none")]
    loss_pct: Option<i64>,
    #[serde(rename = "task_id")]
    probe_id: i64,
    ts: i64,
}

impl Lane {
    fn finish(&mut self, probe_id: i64, ts: i64) -> ProbePoint {
        self.queued = false;
        let sample = self.tally.finish();
        let count = sample.answered + sample.lost;
        let loss_pct = (sample.lost > 0).then(|| (100 * sample.lost + count - 1) / count);
        let range_band = sample.lo.zip(sample.hi).and_then(|(lo, hi)| (hi > lo).then_some([lo, hi]));
        ProbePoint { probe_id, ts, latency: sample.median, range_band, loss_pct }
    }
}

// Keep string keys (including their lexicographic order) on the wire.
#[derive(Debug, serde::Serialize)]
struct TaskInfo {
    card_pin: bool,
    chain: String,
    interval: i64,
    kind: String,
}

#[derive(Debug, serde::Serialize)]
struct Bar {
    ms: Option<i64>,
    ok: bool,
    ts: i64,
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct FocusCard {
    bars: Vec<Bar>,
    chain: String,
    fail_rate: f64,
    interval: i64,
    kind: String,
    latest_ms: Option<i64>,
    #[serde(rename = "name")]
    label: String,
    source: &'static str,
    #[serde(rename = "task_id")]
    probe_id: i64,
}

impl FocusCard {
    fn read(pin: &Row<'_>, node: i64, series: &mut rusqlite::Statement<'_>, limit: usize) -> Result<Self> {
        let probe_id = pin.get(1)?;
        let mut bars = Vec::with_capacity(limit);
        let mut failed = 0;
        let mut samples = series.query([node, probe_id, limit as i64])?;
        while let Some(sample) = samples.next()? {
            let latency: i64 = sample.get(1)?;
            let ok = latency >= 0;
            failed += usize::from(!ok);
            bars.push(Bar { ts: sample.get(0)?, ms: ok.then_some(latency), ok });
        }
        bars.reverse();
        let fail_rate = (failed as f64 * 1000.0 / bars.len().max(1) as f64).round() / 10.0;
        let card = Self {
            latest_ms: bars.last().and_then(|bar| bar.ms),
            label: pin.get(2)?,
            source: "ping",
            kind: pin.get(3)?,
            chain: pin.get(4)?,
            interval: pin.get(5)?,
            bars,
            fail_rate,
            probe_id,
        };
        Ok(card)
    }
}

// The chart always includes the same six keys, even for one selected series.
#[derive(Default, Serialize)]
pub(crate) struct NodeHistory {
    loss: BTreeMap<String, f64>,
    metrics: Vec<Value>,
    pub ping: Vec<ProbePoint>,
    probe_meta: BTreeMap<String, TaskInfo>,
    probes: BTreeMap<String, String>,
    #[serde(rename = "step")]
    bucket_step: i64,
}

// Traffic from the hourly and detail cursors may share a bucket. Keep the
// accumulator across scans, then release the snapshot before finalizing it.
struct History {
    indexes: HashMap<i64, usize>,
    lanes: Vec<Lane>,
    pending: Vec<(i64, usize)>,
    output: Vec<Vec<ProbePoint>>,
    time: Option<i64>,
}

impl History {
    fn read(view: &Connection, node: i64, span: Span, out: &mut NodeHistory) -> Result<Self> {
        // Labels and lane order must describe the very same assignments.
        // Keep independent failure domains for names and metadata.
        let order = "SELECT t.id, t.name, t.kind, t.chain, t.interval, t.card_pin
                     FROM ping_node n JOIN ping_task t ON t.id = n.task_id
                     WHERE n.node_id = ?1 ORDER BY t.sort, t.id";
        let mut indexes = HashMap::new();
        let (mut names, mut meta) = (Some(BTreeMap::new()), Some(BTreeMap::new()));
        visit_rows(view, order, [node], |row| {
            let id: i64 = row.get(0)?;
            indexes.insert(id, indexes.len());
            let key = id.to_string();
            names = names.take().and_then(|mut map| {
                map.insert(key.clone(), row.get(1).ok()?);
                Some(map)
            });
            meta = meta.take().and_then(|mut map| {
                map.insert(key, TaskInfo {
                    kind: row.get(2).ok()?,
                    chain: row.get(3).ok()?,
                    interval: row.get(4).ok()?,
                    card_pin: row.get::<_, i64>(5).ok()? != 0,
                });
                Some(map)
            });
            anyhow::Ok(())
        })?;
        out.probes = names.unwrap_or_default();
        out.probe_meta = meta.unwrap_or_default();
        let count = indexes.len();
        let mut chart = Self {
            indexes,
            lanes: (0..count).map(|_| Lane::default()).collect(),
            pending: Vec::with_capacity(count),
            output: (0..=count).map(|_| Vec::new()).collect(),
            time: None,
        };
        let Span { since, step, hourly } = span;
        let mut start = since;
        if hourly {
            let mark = rolled_watermark(view)?.unwrap_or(i64::MIN);
            let latest = scalar(view, LAST_SAMPLE, [node])?;
            start = detail_start(since, mark, latest);
            visit_rows(view, PING_HOURS, [node, since, step, mark], |row| {
                let sample = ProbeSample {
                    answered: row.get(2)?, lost: row.get(3)?, median: row.get(4)?,
                    lo: row.get(5)?, hi: row.get(6)?,
                };
                chart.record(row, step, sample)
            })?;
        }
        visit_rows(view, PING_ROWS, [node, start, step], |row| {
            chart.record(row, step, ProbeSample::from_latency(row.get(2)?))
        })?;
        Ok(chart)
    }

    fn record(&mut self, row: &Row<'_>, step: i64, sample: ProbeSample) -> Result<()> {
        let time = row.get::<_, i64>(0)? * step;
        if self.time != Some(time) {
            self.flush();
            self.time = Some(time);
        }
        let task = row.get(1)?;
        let index = *self.indexes.entry(task).or_insert_with(|| {
            self.lanes.push(Lane::default());
            self.lanes.len() - 1
        });
        let lane = &mut self.lanes[index];
        if !std::mem::replace(&mut lane.queued, true) {
            self.pending.push((task, index));
        }
        lane.missed += sample.lost;
        lane.samples += sample.answered + sample.lost;
        lane.tally.add(sample);
        anyhow::Ok(())
    }

    fn flush(&mut self) {
        let Some(ts) = self.time else { return };
        let spill = self.output.len() - 1;
        for (task, index) in self.pending.drain(..) {
            self.output[index.min(spill)].push(self.lanes[index].finish(task, ts));
        }
    }

    fn finish(mut self, out: &mut NodeHistory) {
        self.flush();
        for (id, index) in self.indexes {
            let lane = &self.lanes[index];
            if lane.missed != 0 {
                out.loss.insert(id.to_string(), 100.0 * lane.missed as f64 / lane.samples as f64);
            }
        }
        out.ping.reserve_exact(self.output.iter().map(Vec::len).sum());
        out.ping.extend(self.output.into_iter().flatten());
    }
}

pub(super) const LAST_SAMPLE: &str = "SELECT MAX(ts) FROM ping_record WHERE node_id = ?1";

pub(super) fn detail_start(start: i64, rolled: i64, newest: Option<i64>) -> i64 {
    let retained = newest.unwrap_or(0).saturating_sub(DETAIL_SECONDS);
    start.max(rolled).max(retained)
}

const DEFAULT_LOSS_WINDOW: i64 = 180;

// Counts serve both consumers. The node/time key bounds the outer scan;
// join the assigned tasks inside it so a dense node is still scanned once.
// No-sample tasks contribute to neither alerting nor diagnosis.
macro_rules! probe_scan {
    ($fields:literal, $result:literal) => {
        concat!("WITH windows AS (SELECT ", $fields, ",
            count(*) AS samples, count(*) FILTER (WHERE r.latency < 0) AS lost
            FROM ping_record r CROSS JOIN ping_task t ON t.id = r.task_id
            WHERE r.node_id = ?1 AND r.ts >= ?2
              AND r.task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1)
              AND r.ts >= max(-9223372036854775808, ?3 - min(?5, max(?4, 3 * t.interval)))
            GROUP BY r.task_id) ", $result)
    };
}

const WORST_LOSS: &str = probe_scan!("t.name, r.task_id",
    "SELECT name, 100.0 * lost / samples AS pct FROM windows ORDER BY pct DESC, task_id LIMIT 1");

const DIAGNOSIS: &str = probe_scan!("t.kind = 'icmp' AS icmp",
    "SELECT count(*), sum(samples = lost), sum(icmp AND samples > lost),
            sum(NOT icmp), sum(NOT icmp AND samples = lost)
     FROM windows WHERE samples >= 2 HAVING count(*) > 0");

const TASK_REMOVED: &str = "有监控已被删除，刷新后重试";

// An edit owns one side of the relation. Apply only the two set differences;
// links added by a concurrent editor are not part of the original selection.
enum Assignment {
    Task(i64),
    Node(i64),
}

impl Assignment {
    fn reconcile(self, tx: &Transaction<'_>, base: &[i64], selected: &[i64]) -> Result<()> {
        // Always bind the fixed side first. SQLite accepts either column
        // order on INSERT, so both directions share one set-difference query.
        macro_rules! edits {
            ($owner:literal, $member:literal) => {
                (concat!("DELETE FROM ping_node WHERE ", $owner, " = ?1 AND ", $member,
                    " IN (SELECT value FROM json_each(?2) EXCEPT SELECT value FROM json_each(?3))"),
                 concat!("INSERT OR IGNORE INTO ping_node(", $owner, ", ", $member, ")
                    SELECT ?1, value FROM json_each(?3) EXCEPT SELECT ?1, value FROM json_each(?2)"))
            };
        }
        if base == selected {
            return anyhow::Ok(());
        }
        let (id, (remove, add), missing) = match self {
            Self::Task(id) => (id, edits!("task_id", "node_id"), "勾选的节点里有已被删除的，等列表刷新后再保存"),
            Self::Node(id) => (id, edits!("node_id", "task_id"), TASK_REMOVED),
        };
        let old = serde_json::to_string(base)?;
        let new = serde_json::to_string(selected)?;
        let args = (id, &old, &new);
        if !base.is_empty() {
            apply_sql(tx, remove, args)?;
        }
        match selected {
            [] => Ok(()),
            _ => tx.prepare_cached(add)?.execute(args).map(drop).map_err(super::constraint(missing)),
        }
    }
}

impl super::Db {
    projections_api! {
        conn Vec certificate_checks() => CertificateCheck::HTTP;
        conn Vec ping_tasks() => PingTask::LIST;
    }

    pub(crate) const MAX_PROBES_PER_NODE: i64 = 64;
    pub(crate) const MIN_PROBE_INTERVAL: i64 = 5;

    pub(crate) fn save_ping_task(&self, task: &PingTask) -> Result<i64> {
        let is_relay = task.chain.trim().starts_with("push:");
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let id = Self::save_ping_task_in(&tx, task)?;
            let outcome = match task.id {
                ..=0 => self.commit_issued(tx, "ping_task", id),
                _ => commit_value(tx, id),
            };
            outcome.inspect(|&saved| self.set_push_relay_task(saved, is_relay))
        })
    }

    pub(crate) fn save_ping_task_in(tx: &Transaction<'_>, task: &PingTask) -> Result<i64> {
        let kind = if task.kind.is_empty() { "tcp" } else { task.kind.as_str() };
        let pin = i64::from(task.card_pin);
        let (task_id, sql) = match task.id > 0 {
            true => (task.id, "UPDATE ping_task SET
                last_cert_days = CASE WHEN target = ?3 AND kind = ?6 THEN last_cert_days END,
                last_status = CASE WHEN target = ?3 AND kind = ?6 THEN last_status END,
                last_jitter = CASE WHEN target = ?3 AND kind = ?6 THEN last_jitter END,
                name = ?2, target = ?3, interval = ?4, auto_join = ?5, kind = ?6,
                expect_code = ?7, expect_keyword = ?8, card_pin = ?9, chain = ?10 WHERE id = ?1"),
            false => (next_id(tx, "ping_task")?, "INSERT INTO ping_task
                (id, name, target, interval, auto_join, kind, expect_code, expect_keyword, card_pin, chain, sort)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, (SELECT COALESCE(MAX(sort), -1) + 1 FROM ping_task))"),
        };
        let values = (
            task_id, &task.name, &task.target, task.interval, task.auto_join, kind,
            task.expect_code, &task.expect_keyword, pin, &task.chain,
        );
        let changed = apply_changed(tx, sql, values)?;
        require!(task.id <= 0 || changed, "监控不存在，可能已被删除");

        let base = match task.base.as_deref() {
            Some(original) if task.id > 0 => original,
            _other => {
                apply_sql(tx, "DELETE FROM ping_node WHERE task_id = ?1", [task_id])?;
                &[]
            }
        };
        Assignment::Task(task_id).reconcile(tx, base, &task.nodes)?;
        let global = "SELECT n.name FROM ping_node p JOIN node n ON n.id = p.node_id
                      GROUP BY p.node_id HAVING COUNT(*) > ?1 LIMIT 1";
        let limit = Self::MAX_PROBES_PER_NODE;
        Self::ensure_room(read_optional(tx, global, [limit], |r| r.get(0))?)?;
        let auto_count: i64 = scalar(tx, "SELECT COUNT(*) FROM ping_task WHERE auto_join", [])?;
        require!(auto_count <= limit, "新节点会自动加入 {auto_count} 个探测任务，agent 最多只跑 {limit} 个");
        Ok(task_id)
    }

    fn ensure_room(overloaded: Option<String>) -> Result<()> {
        let limit = Self::MAX_PROBES_PER_NODE;
        validate!(overloaded.is_none(), "节点「{}」会被分配超过 {limit} 个探测任务，agent 最多只跑这么多，多出来的会被静默丢掉",
            overloaded.as_deref().unwrap_or_default())
    }

    // Check the union before writing the Cartesian product. Repeated IDs and
    // existing links consume only one slot. Report the first offending node.
    fn verify_links(conn: &Connection, nodes: &str, additions: &str) -> Result<()> {
        let sql = "SELECT n.name FROM json_each(?1) picked JOIN node n ON n.id = picked.value
                   WHERE EXISTS (
                       SELECT task_id FROM ping_node WHERE node_id = n.id
                       UNION SELECT value FROM json_each(?2) LIMIT 1 OFFSET ?3
                   ) ORDER BY picked.key LIMIT 1";
        Self::ensure_room(read_optional(conn, sql, (nodes, additions, Self::MAX_PROBES_PER_NODE), |r| r.get(0))?)
    }

    pub(crate) fn set_node_ping_tasks(&self, node: i64, selection: &TaskSelection) -> Result<bool> {
        self.edit(|tx| {
            let found = tx.prepare_cached("SELECT 1 FROM node WHERE id = ?1")?.exists([node])?;
            if found {
                Assignment::Node(node).reconcile(tx, &selection.base, &selection.tasks)?;
                Self::verify_links(tx, &serde_json::to_string(&[node])?, "[]")?;
            }
            Ok(found)
        })
    }

    pub(crate) fn batch_bind_ping_tasks(&self, nids: &[i64], tids: &[i64], bind: bool) -> Result<usize> {
        self.edit(|tx| {
            let nodes = serde_json::to_string(nids)?;
            let tasks = serde_json::to_string(tids)?;
            let check = |sql, ids: &str, message: &str| -> Result<()> {
                validate!(!tx.prepare_cached(sql)?.exists([ids])?, "{message}")
            };
            check("SELECT 1 FROM json_each(?1) WHERE value NOT IN (SELECT id FROM node)", &nodes, "有节点已被删除，刷新后重试")?;
            if !bind {
                let sql = "DELETE FROM ping_node WHERE task_id IN (SELECT value FROM json_each(?1))
                           AND node_id IN (SELECT value FROM json_each(?2))";
                return apply_count(tx, sql, (&tasks, &nodes));
            }
            check("SELECT 1 FROM json_each(?1) WHERE value NOT IN (SELECT id FROM ping_task)", &tasks, TASK_REMOVED)?;
            Self::verify_links(tx, &nodes, &tasks)?;
            let sql = "INSERT OR IGNORE INTO ping_node (task_id, node_id)
                       SELECT t.value, n.value FROM json_each(?1) n CROSS JOIN json_each(?2) t";
            apply_count(tx, sql, (&nodes, &tasks))
        })
    }

    pub(crate) fn delete_ping_task(&self, id: i64) -> Result<()> {
        let nodes = {
            let writer = self.conn();
            apply_sql(&writer, "DELETE FROM ping_task WHERE id = ?1", [id])?;
            self.set_push_relay_task(id, false);
            history_nodes(&writer)?
        };
        let prune = "DELETE FROM ping_record WHERE node_id = ?1 AND task_id = ?2";
        // Yield between writers, never while the previous guard is live.
        for (index, node) in nodes.into_iter().enumerate() {
            if index != 0 {
                super::let_waiters_in();
            }
            apply_sql(&self.conn(), prune, (node, id))?;
        }
        apply_sql(&self.conn(), "DELETE FROM ping_record WHERE task_id = ?1", [id])
    }

    // Encode only the six dispatch fields, in assignment order. No intermediate
    // per-task JSON maps or second string encoding in the WebSocket sender.
    pub(crate) fn ping_task_frame(&self, node: i64) -> Result<String> {
        let sql = "SELECT json_object('method', 'ping.tasks', 'params', json_group_array(json_object(
                     'expect_code', expect_code, 'expect_keyword', expect_keyword, 'id', id,
                     'interval', interval, 'kind', kind, 'target', target)))
                   FROM (SELECT t.id, t.target, t.interval, t.kind, t.expect_code, t.expect_keyword
                         FROM ping_node n JOIN ping_task t ON t.id = n.task_id
                         WHERE n.node_id = ?1 ORDER BY n.task_id)";
        scalar(&self.conn(), sql, [node])
    }

    pub(crate) fn update_ping_task_meta(&self, src: &ProbeOrigin, fields: [Option<i64>; 3]) -> anyhow::Result<()> {
        let [status, days, jitter] = fields;
        let sql = "UPDATE ping_task SET
                   last_status = COALESCE(?3, last_status),
                   last_cert_days = COALESCE(?4, last_cert_days),
                   last_jitter = COALESCE(?5, last_jitter)
                   WHERE id = ?1 AND EXISTS (SELECT 1 FROM ping_node WHERE task_id = ?1 AND node_id = ?2)";
        let values = (src.task, src.node, status, days, jitter);
        let batch = self.reports.begin()?;
        apply_sql(&batch.writer, sql, values)
    }

    pub(crate) fn record_ssh_event(&self, node_id: i64, id: &str, addr: &str, now: i64) -> Result<bool> {
        let writer = self.conn();
        let expire = "DELETE FROM agent_event WHERE node_id = ?1 AND kind = 'ssh_login' AND received_at < ?2";
        apply_sql(&writer, expire, [node_id, now.saturating_sub(7 * 86_400)])?;
        apply_changed(&writer,
            "INSERT OR IGNORE INTO agent_event (node_id, kind, event_key, detail, received_at)
             SELECT id, 'ssh_login', ?2, ?3, ?4 FROM node WHERE id = ?1 AND (probe_extra & 4) != 0
               AND (SELECT COUNT(*) FROM agent_event WHERE node_id = ?1 AND kind = 'ssh_login') < 4096",
            (node_id, id, addr, now),
        )
    }

    pub(crate) fn ssh_recipient(&self, id: i64, now: i64) -> Result<Option<(String, String)>> {
        let sql = "SELECT name, group_name FROM node WHERE id = ?1 AND (probe_extra & 4) != 0 AND mute_until <= ?2";
        read_optional(&self.conn(), sql, (id, now), Self::alert_labels)
    }

    fn alert_labels(row: &Row<'_>) -> rusqlite::Result<(String, String)> {
        Ok((row.get(0).unwrap_or_default(), row.get(1).unwrap_or_default()))
    }

    // A transition and its notification labels must describe the same row.
    pub(crate) fn apply_chain_alert(&self, src: &ProbeOrigin, ok: bool, ts: i64) -> Result<Option<(String, String)>> {
        let key = src.task.to_string();
        let writer = self.conn();
        if ok {
            let clear = "DELETE FROM agent_event WHERE node_id = ?1 AND kind = 'tls_chain' AND event_key = ?2
                         AND EXISTS (SELECT 1 FROM ping_node WHERE task_id = ?3 AND node_id = ?1)";
            return apply_sql(&writer, clear, (src.node, key, src.task)).map(|()| None);
        }
        read_optional(&writer,
            "INSERT INTO agent_event (node_id, kind, event_key, received_at)
             SELECT ?1, 'tls_chain', ?2, ?4 FROM ping_node AS a
             JOIN ping_task AS t ON t.id = a.task_id
             JOIN node ON node.id = a.node_id
             WHERE a.node_id = ?1 AND t.id = ?3 AND t.kind = 'http' AND node.mute_until <= ?4
             ON CONFLICT (node_id, kind, event_key) DO UPDATE SET received_at = excluded.received_at
             WHERE agent_event.received_at <= excluded.received_at - 86400
             RETURNING (SELECT name FROM node WHERE id = ?1), (SELECT group_name FROM node WHERE id = ?1)",
            (src.node, key, src.task, ts),
            Self::alert_labels,
        )
    }

    pub(crate) fn focus_probes(&self, scope: ProbeScope, limit: usize) -> Result<BTreeMap<String, FocusCard>> {
        let limit = limit.clamp(12, 60);
        let roster = scope.roster()?;
        let pinned = "SELECT n.id, t.id, t.name, t.kind, t.chain, t.interval
                      FROM ping_node p JOIN node n ON n.id = p.node_id JOIN ping_task t ON t.id = p.task_id
                      WHERE t.card_pin <> 0 AND (?1 OR n.public <> 0)
                        AND (?2 IS NULL OR n.id IN (SELECT value FROM json_each(?2)))
                      ORDER BY n.sort, n.id, t.sort, t.id";
        let samples = "SELECT ts, latency FROM ping_record
                       WHERE node_id = ?1 AND task_id = ?2 ORDER BY ts DESC LIMIT ?3";
        self.snapshot(|conn| {
            let mut series = conn.prepare_cached(samples)?;
            let mut previous = None;
            // The first pin in fleet order wins within the same scope as the matrix.
            select_rows(conn, pinned, roster, |pin| {
                let node: i64 = pin.get(0)?;
                (previous.replace(node) != Some(node)).then(|| {
                    FocusCard::read(pin, node, &mut series, limit).map(|card| (node.to_string(), card))
                }).transpose()
            })
        })
    }

    pub(crate) fn insert_pings(&self, node: i64, results: &[(i64, i64, i64)]) -> Result<Vec<PushCheckRow>> {
        // Encode just the lookup keys before acquiring the single writer.
        // The position returned by json_each preserves repeats and edge order.
        let keys = serde_json::to_string(&results.iter().map(|r| r.0).collect::<Vec<_>>())?;
        let assigned = "SELECT item.key, t.chain FROM json_each(?1) item
                        JOIN ping_node n ON n.task_id = item.value AND n.node_id = ?2
                        JOIN ping_task t ON t.id = n.task_id ORDER BY item.key";
        let mut batch = self.reports.begin()?;
        // Packet rollback must not discard pending writes from other agents.
        let packet = batch.writer.savepoint()?;
        let changes: Vec<_> = {
            let mut insert = packet.prepare_cached(
                "INSERT OR REPLACE INTO ping_record (node_id, task_id, ts, latency) VALUES (?1, ?2, ?3, ?4)",
            )?;
            select_rows(&packet, assigned, (keys, node), |row| {
                let (task, ts, latency) = results[usize::try_from(row.get::<_, i64>(0)?)?];
                let chain = row.get_ref(1)?.as_str()?.trim();
                let Some(id) = chain.strip_prefix("push:").and_then(|s| s.trim().parse().ok()) else {
                    return insert.execute([node, task, ts, latency]).map(|_| None).map_err(Into::into);
                };
                let Some(check) = self.push_check_in(&packet, id, false)? else { return Ok(None) };
                let ok = latency >= 0;
                let msg = if ok { "AGENT_PROBE_OK" } else { "AGENT_PROBE_TIMEOUT" };
                let sample = super::Heartbeat::new(ts, ok, ok.then_some(latency), msg);
                Ok(sample.persist(&packet, check)?.transition())
            })?
        };
        packet.commit()?;
        if !changes.is_empty() {
            batch.commit()?;
        }
        Ok(changes)
    }

    pub(crate) fn node_history(&self, node: i64, span: Span, series: Option<&str>) -> Result<NodeHistory> {
        let mut history = NodeHistory { bucket_step: span.step, ..NodeHistory::default() };
        if matches!(series, None | Some("metrics")) {
            history.metrics = self.metrics(node, span)?;
        }
        if matches!(series, None | Some("ping")) {
            self.snapshot(|tx| History::read(tx, node, span, &mut history))?.finish(&mut history);
        }
        Ok(history)
    }

    // One indexed query per node. Only the roster differs between the
    // selected-node loss report and the fleet-wide diagnosis.
    fn probe_windows<T>(
        &self, nodes: Option<&[i64]>, ts: i64, threshold: i64, sql: &str,
        project: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<HashMap<i64, T>> {
        let low = threshold.clamp(60, 1_800);
        let high = low.max(900);
        let since = ts.saturating_sub(high);
        self.snapshot(|db| {
            let mut query = db.prepare_cached(sql)?;
            let mut scan = |node| -> Result<_> {
                let found = query.query_row([node, since, ts, low, high], &project).optional()?;
                Ok(found.map(|summary| (node, summary)))
            };
            match nodes {
                Some(ids) => ids.iter().copied().filter_map(|id| scan(id).transpose()).collect(),
                Option::None => select_rows(db, "SELECT DISTINCT node_id FROM ping_node", [], |row| scan(row.get(0)?)),
            }
        })
    }

    pub(crate) fn recent_ping_loss(&self, ids: &[i64], now: i64) -> Result<HashMap<i64, (String, f64)>> {
        self.recent_ping_loss_window(ids, now, DEFAULT_LOSS_WINDOW)
    }

    pub(crate) fn recent_ping_loss_window(
        &self, ids: &[i64], ts: i64, min_window_secs: i64,
    ) -> Result<HashMap<i64, (String, f64)>> {
        self.probe_windows(Some(ids), ts, min_window_secs, WORST_LOSS, |winner| {
            Ok((winner.get(0)?, winner.get(1)?))
        })
    }

    pub(crate) fn probe_diag_summary(&self, now: i64) -> Result<HashMap<i64, ProbeDiagSummary>> {
        self.probe_windows(None, now, DEFAULT_LOSS_WINDOW, DIAGNOSIS, |row| {
            Ok(ProbeDiagSummary {
                total: row.get(0)?,
                dead: row.get(1)?,
                icmp_ok: row.get(2)?,
                tcp_http_total: row.get(3)?,
                tcp_http_dead: row.get(4)?,
            })
        })
    }
}

scenarios! {
    shared {
        use crate::db::{Node, PushCheckInput};
    }

    @check {
        chain_notification_labels_follow_committed_transitions {
            let db = Db::memory();
            let node = db.seed_node("origin", false, "origin-secret");
            let task = db.save_ping_task(&PingTask::fixture(node, "chain", "example.test", "http", 60))?;
            let transition = |ok, at| db.apply_chain_alert(&ProbeOrigin { node, task }, ok, at);
            let labels = Some(("origin".to_string(), String::new()));
            assert_eq!(transition(false, 1)?, labels);
            assert_eq!(transition(false, 2)?, None);
            assert_eq!(transition(true, 3)?, None);
            assert_eq!(transition(false, 4)?, labels);
        }

        loss_and_diagnosis_keep_distinct_sample_thresholds_and_windows {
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
                if tasks == 64 {
                    let other = db.seed_node("other", false, "other-token");
                    let spare = PingTask::fixture(other, "spare", "example.test", "tcp", 60);
                    let extra = db.save_ping_task(&spare).unwrap();
                    assert_eq!(db.batch_bind_ping_tasks(&[src], &[quick], true).unwrap(), 0);
                    assert!(db.batch_bind_ping_tasks(&[other, src], &[extra, slow], true).is_err());
                    let dispatch = |node| {
                        let frame: Value = serde_json::from_str(&db.ping_task_frame(node).unwrap()).unwrap();
                        assert_eq!(frame["method"], "ping.tasks");
                        frame
                    };
                    let one = dispatch(other);
                    assert_eq!(one["params"].as_array().unwrap().len(), 1);
                    assert_eq!(one["params"][0]["id"], extra);
                    assert_eq!(dispatch(src)["params"].as_array().unwrap().len(), 64);
                    assert_eq!(dispatch(-1)["params"], json!([]));
                }
                let now = 1_770_000_000;
                assert!(db.probe_diag_summary(now).unwrap().is_empty());
                assert!(db.recent_ping_loss(&[src], now).unwrap().is_empty());
                let report = |results: &[(i64, i64, i64)]| {
                    db.insert_pings(src, results).unwrap();
                    db.commit_batch().expect("commit loss window");
                };
                report(&[
                    (quick, now - 181, -1),
                    (quick, now - 180, 1),
                    (quick, now, -1),
                    (slow, now - 901, 12),
                    (slow, now - 900, -1),
                    (slow, now - 100, -1),
                    (single, now - 1, -1),
                ]);
                let diag = db.probe_diag_summary(now).unwrap()[&src];
                assert_eq!((diag.total, diag.dead, diag.icmp_ok), (2, 1, 1));
                assert_eq!((diag.tcp_http_total, diag.tcp_http_dead), (1, 1));
                let losses = db.recent_ping_loss(&[src, src, 999], now).unwrap();
                assert_eq!(losses.len(), 1);
                assert_eq!(losses[&src], ("task-1".into(), 100.0));
                report(&[(slow, now, 1)]);
                assert_eq!(db.recent_ping_loss(&[src], now).unwrap()[&src], ("task-2".into(), 100.0));
                let short = db.recent_ping_loss_window(&[src], now, 60).unwrap();
                assert_eq!(short[&src], ("task-0".into(), 100.0));
            }
        }
    }

    @check(db = crate::db::Db::open(":memory:")?) {
        pinned_history_preserves_scope_nulls_and_order {
            let node = db.seed_node("private", false, "secret");
            let mut task = PingTask::fixture(node, "edge", "example.test", "tcp", 60);
            task.card_pin = true;
            let id = db.save_ping_task(&task)?;
            let key = node.to_string();
            let cards = || db.focus_probes(ProbeScope::All, 12).map(|map| json!(map));
            assert!(db.focus_probes(ProbeScope::Public, 12)?.is_empty());
            assert!(db.focus_probes(ProbeScope::Selected(HashSet::new()), 12)?.is_empty());
            let scoped = |id| db.focus_probes(ProbeScope::Selected(HashSet::from([id])), 12);
            assert!(scoped(node + 1)?.is_empty());
            assert_eq!(json!(scoped(node)?), cards()?);
            assert_eq!(cards()?[&key]["bars"], json!([]));
            db.insert_pings(node, &[(id, 120, 9), (id, 180, -1)])?;
            db.commit_batch()?;
            let expected = json!({
                "bars": [{"ts": 120, "ms": 9, "ok": true}, {"ts": 180, "ms": null, "ok": false}],
                "chain": "", "fail_rate": 50.0, "interval": 60, "kind": "tcp",
                "latest_ms": null, "name": "edge", "source": "ping", "task_id": id,
            });
            assert_eq!(cards()?[&key], expected);
            let raw = serde_json::to_vec(&db.focus_probes(ProbeScope::All, 12)?)?;
            assert_eq!(raw, serde_json::to_vec(&cards()?)?);
            let chart = json!(db.node_history(node, Span::minutes(60, 60), Some("ping"))?);
            let idx = id.to_string();
            assert_eq!(chart["loss"][&idx], 50.0);
            assert_eq!(chart["probes"][&idx], "edge");
            assert_eq!(chart["probe_meta"][&idx], json!({
                "card_pin": true, "chain": "", "interval": 60, "kind": "tcp",
            }));
        }

        edited_assignments_preserve_concurrent_links_and_roll_back_missing_targets {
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
            let edit = |tasks, base| db.set_node_ping_tasks(b, &TaskSelection { tasks, base });
            assert!(edit(vec![999], vec![other]).is_err());
            assert!(edit(Vec::new(), vec![task.id])?);
            let tasks = db.ping_tasks()?;
            assert!(tasks[0].nodes.is_empty());
            assert_eq!(tasks[1].nodes, [b]);

            task.nodes = vec![a, b, b];
            task.base = Some(Vec::new());
            db.save_ping_task(&task)?;
            assert_eq!(db.ping_tasks()?[0].nodes, [a, b]);
            task.base = Some(task.nodes.clone());
            task.nodes = vec![a, 999];
            assert!(db.save_ping_task(&task).is_err());
            assert_eq!(db.ping_tasks()?[0].nodes, [a, b]);
        }

        ping_relay_feeds_push_check_and_stays_hidden_from_matrix {
            let src = db.seed_node("SRC", true, "t1");
            let dst = db.seed_node("DST", true, "t2");
            let link = PushCheckInput::linked("Relay", "card", dst, "SRC -> DST", 3);
            assert!(link.notify && link.grace_secs == 60);
            let (pm_id, _) = db.create_push_check(&link).expect("create relay");
            let mut relay = PingTask::fixture(src, "RelayTask", "1.1.1.1", "icmp", 60);
            relay.chain = format!("push:{pm_id}");
            let tid = db.save_ping_task(&relay).unwrap();
            let now = 1_770_000_600i64;
            db.insert_pings(src, &[(tid, now, 32)]).unwrap();
            let pms = db.public_push_checks(now + 5, true, None).unwrap();
            let hit = pms.iter().find(|v| v["id"].as_i64() == Some(pm_id)).unwrap();
            assert_eq!(hit["last_ping_ms"].as_i64(), Some(32));
            let matrix = db.latency_matrix(1, ProbeScope::All, now + 5).unwrap();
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

            let generation = db.report_epoch();
            let mut receipt = Some(generation);
            let edges = db.insert_pings(src, &samples).unwrap();
            assert_eq!(edges.len(), 2);
            assert_eq!((edges[0].down_since, edges[0].fail_streak), (now + 180, 3));
            assert_eq!(edges[0].last_msg, "AGENT_PROBE_TIMEOUT");
            assert_eq!((edges[1].down_since, edges[1].last_ping_ms), (0, Some(42)));
            assert_eq!(edges[1].last_push_at, now + 300);
            assert!(db.current().is_autocommit());
            assert_eq!(db.report_epoch(), generation);
            assert!(!db.report_epoch().revoke_stale(&mut receipt));

            // No edge: preserve the normal one-second batching path.
            assert!(db.insert_pings(src, &[(tid, now + 420, 40)]).unwrap().is_empty());
            assert!(!db.current().is_autocommit());
        }

        explicit_batch_commit_reports_deferred_failure_once {
            db.execute_for_test(
                "PRAGMA foreign_keys = ON;
             CREATE TEMP TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TEMP TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
            );
            let generation = db.report_epoch();
            let mut receipt = Some(generation);
            let batch = db.reports.begin().unwrap();
            batch.writer.execute("INSERT INTO child VALUES (1)", []).unwrap();
            assert!(batch.commit().is_err());
            let mut other_node = receipt;
            assert!(db.report_epoch().revoke_stale(&mut receipt));
            assert!(db.report_epoch().revoke_stale(&mut other_node));
            assert!(!db.report_epoch().revoke_stale(&mut receipt));
            assert_eq!(db.report_epoch().0, generation.0 + 1);
            assert!(db.current().is_autocommit());
        }
    }
}
