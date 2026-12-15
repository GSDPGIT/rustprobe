//! Build both latency views from the same SQLite snapshot and the same cell statistics.

use super::sql::*;

use serde::Serialize;

use super::telemetry::rolled_watermark;
use super::probes::{detail_start, LAST_SAMPLE};
use super::{models::HistoryTier, MAX_RETENTION_DAYS};

#[derive(Default)]
struct Distribution {
    success: u64,
    missing: u64,
    elapsed: u64,
    latest: Option<i64>,
    previous_raw: Option<i64>,
    variation: u64,
    transitions: u64,
    ranks: Vec<(i64, u64)>,
}

#[derive(Serialize)]
struct Statistics {
    latest: Option<i64>,
    avg: Option<f64>,
    median_ms: Option<f64>,
    p95_ms: Option<f64>,
    loss_pct: f64,
    samples: u64,
    jitter: Option<i64>,
}

impl Distribution {
    fn observe(&mut self, value: i64, weight: u64) {
        let cost = (value.max(0) as u64).saturating_mul(weight);
        self.elapsed = self.elapsed.saturating_add(cost);
        self.ranks.push((value, weight));
    }

    // A rollup represents its median repeated n times, except for one high outlier.
    // Hourly aggregates must not participate in the sequence of raw jitter pairs.
    fn hour(&mut self, count: u64, lost: u64, mid: Option<i64>, high: Option<i64>) {
        self.success += count;
        self.missing += lost;
        if let Some(median) = mid.filter(|_| count != 0) {
            self.latest = Some(median);
            let outlier = high.filter(|&peak| count > 1 && peak > median);
            self.observe(median, count - u64::from(outlier.is_some()));
            if let Some(peak) = outlier {
                self.observe(peak, 1);
            }
        }
    }

    fn sample(&mut self, ms: i64) {
        if ms < 0 {
            self.missing += 1;
            return;
        }
        self.success += 1;
        self.latest = Some(ms);
        self.observe(ms, 1);
        if let Some(previous) = self.previous_raw.replace(ms) {
            self.variation = self.variation.saturating_add(ms.abs_diff(previous));
            self.transitions += 1;
        }
    }

    // One cumulative scan for all three ranks. An incomplete rollup can
    // have a positive count but no median: use the last available value
    // for any rank beyond the observed weight, as in the individual scans.
    fn quantiles(&mut self) -> Option<(f64, f64)> {
        let count = self.success;
        (count > 0 && !self.ranks.is_empty()).then_some(())?;
        self.ranks.sort_unstable_by_key(|point| point.0);
        let lower = count.div_ceil(2);
        let upper = count / 2 + 1;
        let tail = count.saturating_mul(95).div_ceil(100);
        let (mut lo, mut hi, mut p95) = (0, 0, 0);
        let mut seen = 0_u64;
        for &(value, weight) in &self.ranks {
            if seen < lower { lo = value; }
            if seen < upper { hi = value; }
            if seen < tail { p95 = value; }
            seen = seen.saturating_add(weight);
            if seen >= upper.max(tail) { break; }
        }
        Some((((lo + hi) as f64 * 50.0).round() / 100.0, p95 as f64))
    }

    fn finish(mut self, fallback: Option<i64>) -> Option<Statistics> {
        let samples = self.success + self.missing;
        (samples != 0).then_some(())?;
        let (median_ms, p95_ms) = self.quantiles().unzip();
        let measured = median_ms.is_some();
        let jitter = self
            .variation
            .saturating_add(self.transitions / 2)
            .checked_div(self.transitions)
            .map(|ms| ms as i64)
            .or(fallback);
        Some(Statistics {
            samples,
            latest: self.latest,
            loss_pct: (self.missing as f64 * 10_000.0 / samples as f64).round() / 100.0,
            avg: measured.then(|| (self.elapsed as f64 * 10.0 / self.success as f64).round() / 10.0),
            median_ms,
            p95_ms,
            jitter: jitter.filter(|_| measured),
        })
    }
}

struct Catalog {
    tasks: Vec<Value>,
    jitter: HashMap<i64, Option<i64>>,
}

impl Catalog {
    fn read(db: &Transaction<'_>, full: bool, scope: Option<&str>) -> Result<Self> {
        // A public request follows the node flag. A supplied scope takes
        // precedence, including an explicitly empty selection.
        // Use the node-first assignment index instead of transferring every link.
        let sql = "SELECT id, name, kind, last_status, last_cert_days, last_jitter, chain
                   FROM ping_task WHERE ?1 OR id IN (
                       SELECT task_id FROM ping_node WHERE node_id IN (
                           SELECT id FROM node WHERE ?2 IS NULL AND public != 0
                           UNION ALL SELECT value FROM json_each(?2) WHERE value IN (SELECT id FROM node)
                       )
                   ) ORDER BY sort, id";
        let mut catalog = Self { tasks: Vec::new(), jitter: HashMap::new() };
        visit_rows(db, sql, (full, scope), |task| {
            if task.get::<_, String>(6)?.trim().starts_with("push:") {
                return Ok(());
            }
            let id = task.get(0)?;
            let days = task.get::<_, Option<i64>>(4)?;
            let jitter = task.get(5)?;
            catalog.jitter.insert(id, jitter);
            catalog.tasks.push(json!({
                "id": id, "name": task.get::<_, String>(1)?, "kind": task.get::<_, String>(2)?,
                "last_status": task.get::<_, Option<i64>>(3)?,
                "last_cert_days": days, "cert_days": days, "last_jitter": jitter,
            }));
            Ok(())
        })?;
        Ok(catalog)
    }
}

// An empty scoped roster must never turn into a public or an admin
// request. Both the matrix and pinned probes use this same decision.
pub(crate) enum ProbeScope {
    Public,
    All,
    Selected(HashSet<i64>),
}

impl ProbeScope {
    pub(super) fn selection(&self) -> Option<&HashSet<i64>> {
        match self {
            Self::Selected(ids) => Some(ids),
            _ => None,
        }
    }

    pub(super) fn include_private(&self) -> bool { !matches!(self, Self::Public) }
}

macro_rules! series_sql {
    ($fields:literal, $table:ident, $end:literal) => {
        concat!("SELECT task_id, ", $fields, " FROM ", stringify!($table),
            " WHERE node_id = ?1 AND ts >= ?2 ", $end,
            " AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1) ORDER BY ts")
    };
}

const HOURLY: &str = series_sql!("answered, lost, latency, hi", ping_hour, "AND ts < ?3");
const DETAIL: &str = series_sql!("latency", ping_record, "");

impl Db {
    pub(crate) fn latency_matrix(&self, duration: i64, audience: ProbeScope, at: i64) -> Result<Value> {
        let hours = duration.clamp(1, MAX_RETENTION_DAYS * 24);
        let start = at.saturating_sub(hours * 3600);
        let hourly = HistoryTier::for_hours(hours) == HistoryTier::Rollup;
        let scope = audience.selection().map(serde_json::to_string).transpose()?;
        self.snapshot(|snapshot| {
            let rolled_until = rolled_watermark(snapshot)?.unwrap_or(i64::MIN);
            let roster = "SELECT id, name, country FROM node
                          WHERE (?1 OR public != 0)
                          AND (?2 IS NULL OR id IN (SELECT value FROM json_each(?2)))
                          ORDER BY sort, id";
            let catalog = Catalog::read(snapshot, matches!(audience, ProbeScope::All), scope.as_deref())?;
            let mut latest = snapshot.prepare_cached(LAST_SAMPLE)?;
            let mut hours_query = snapshot.prepare_cached(HOURLY)?;
            let mut detail_query = snapshot.prepare_cached(DETAIL)?;
            let mut nodes = Vec::new();
            let mut cells = Vec::new();
            visit_rows(snapshot, roster, (audience.include_private(), scope), |host| {
                let id: i64 = host.get(0)?;
                let mut distributions = BTreeMap::<i64, Distribution>::new();
                let mut boundary = start;
                if hourly {
                    let last = latest.query_row([id], |row| row.get::<_, Option<i64>>(0))?;
                    boundary = detail_start(start, rolled_until, last);
                }
                if boundary > start {
                    walk(&mut hours_query, [id, start, boundary], |row| {
                        let key = row.get(0)?;
                        if catalog.jitter.contains_key(&key) {
                            let count = |col: usize| row.get::<_, i64>(col).map(|v| v.max(0) as u64);
                            distributions.entry(key).or_default().hour(
                                count(1)?,
                                count(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            );
                        }
                        Ok(())
                    })?;
                }
                walk(&mut detail_query, [id, boundary], |row| {
                    let key = row.get(0)?;
                    if catalog.jitter.contains_key(&key) {
                        distributions.entry(key).or_default().sample(row.get(1)?);
                    }
                    Ok(())
                })?;
                let mut index = serde_json::Map::new();
                for (task, data) in distributions {
                    if let Some(stats) = data.finish(catalog.jitter[&task]) {
                        let mut flat = serde_json::to_value(&stats)?;
                        let mut nested = flat.clone();
                        nested["loss"] = stats.loss_pct.into();
                        index.insert(task.to_string(), nested);
                        flat["node_id"] = id.into();
                        flat["task_id"] = task.into();
                        cells.push(flat);
                    }
                }
                let mut row = json!({
                    "id": id, "node_id": id,
                    "name": host.get::<_, String>(1)?,
                    "country": host.get::<_, String>(2)?,
                });
                row["cells"] = Value::Object(index);
                nodes.push(row);
                Ok(())
            })?;
            // Move both wire views; serializing through json! here would deep-copy every cell.
            let mut grid = json!({ "hours": hours });
            grid["nodes"] = Value::Array(nodes);
            grid["tasks"] = Value::Array(catalog.tasks);
            grid["cells"] = Value::Array(cells);
            Ok(grid)
        })
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::db::{Node, PingTask};

    scenarios!(@group check {
        weighted_quantiles_follow_rank_boundaries {
            for (counts, expected) in [
                ([1, 0, 1], (15.0, 20.0)),
                ([1, 1, 1], (12.0, 20.0)),
                ([1, 19, 0], (12.0, 12.0)),
                ([1, 18, 0], (12.0, 20.0)),
            ] {
                let mut cell = Distribution::default();
                for (count, ms) in counts.into_iter().zip([20, 12, 10]) {
                    cell.hour(count, 0, Some(ms), None);
                }
                assert_eq!(cell.quantiles(), Some(expected), "{counts:?}");
                cell.hour(100, 0, None, None);
                assert_eq!(cell.quantiles(), Some((20.0, 20.0)));
            }
        }
        aggregate_peak_and_timeout_do_not_distort_raw_jitter {
            let mut cell = Distribution::default();
            cell.hour(3, 1, Some(10), Some(40));
            cell.sample(16);
            cell.sample(-1);
            cell.sample(24);
            let result = cell.finish(Some(99)).unwrap();
            assert_eq!((result.samples, result.latest, result.jitter), (7, Some(24), Some(8)));
            assert_eq!((result.avg, result.median_ms, result.p95_ms), (Some(20.0), Some(16.0), Some(40.0)));
            assert_eq!(result.loss_pct, 28.57);
        }
        empty_and_lost_windows_have_distinct_wire_values {
            assert!(Distribution::default().finish(Some(5)).is_none());
            let mut cell = Distribution::default();
            cell.sample(-1);
            let lost = cell.finish(Some(5)).unwrap();
            assert_eq!((lost.loss_pct, lost.jitter, lost.median_ms), (100.0, None, None));
            let mut rollup = Distribution::default();
            rollup.hour(1, 0, Some(13), Some(99));
            let only = rollup.finish(Some(5)).unwrap();
            assert_eq!((only.latest, only.p95_ms, only.jitter), (Some(13), Some(13.0), Some(5)));
        }
    });

    storage_case!(both_views_obey_scope_and_preserve_the_loss_alias, |db| {
        let node = db.create_node(&Node { public: false, ..Node::default() }, "private-grid")?;
        let task = db.save_ping_task(&PingTask::fixture(node, "restricted", "example.test", "icmp", 60))?;
        let now = 1_770_000_000;
        db.insert_pings(node, &[(task, now - 60, 25), (task, now, -1)])?;
        let public = db.latency_matrix(1, ProbeScope::Public, now)?;
        assert_eq!(public["tasks"], json!([]));
        assert_eq!(public["nodes"], json!([]));
        let scoped = db.latency_matrix(0, ProbeScope::Selected(HashSet::from([node])), now)?;
        let flat = &scoped["cells"][0];
        let nested = &scoped["nodes"][0]["cells"][task.to_string()];
        assert_eq!(scoped["hours"], 1);
        assert_eq!(flat["task_id"], task);
        assert_eq!(nested["loss"], 50.0);
        assert_eq!(nested["loss_pct"], flat["loss_pct"]);
        assert_eq!(flat["latest"], 25);
        assert!(flat.get("loss").is_none());
    });
}
