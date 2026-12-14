//! Build both latency views from the same SQLite snapshot and the same cell statistics.

use super::sql::*;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;

use super::models::{weighted_median, weighted_percentile};
use super::telemetry::rolled_watermark;
use super::{DETAIL_DAYS, MAX_RETENTION_DAYS};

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

    fn finish(mut self, fallback: Option<i64>) -> Option<Statistics> {
        let samples = self.success + self.missing;
        if samples == 0 {
            return None;
        }
        self.ranks.sort_unstable_by_key(|point| point.0);
        let measured = self.success > 0 && !self.ranks.is_empty();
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
            median_ms: measured.then(|| weighted_median(&self.ranks, self.success)),
            p95_ms: measured.then(|| weighted_percentile(&self.ranks, self.success, 95)),
            jitter: jitter.filter(|_| measured),
        })
    }
}

struct Catalog {
    tasks: Vec<Value>,
    jitter: HashMap<i64, Option<i64>>,
}

impl Catalog {
    fn read(db: &Transaction<'_>, audience: Option<&HashSet<i64>>) -> Result<Self> {
        let mut assigned = HashSet::new();
        if let Some(visible) = audience {
            let mut links = db.prepare_cached("SELECT task_id, node_id FROM ping_node")?;
            let mut pairs = links.query([])?;
            while let Some(link) = pairs.next()? {
                if visible.contains(&link.get::<_, i64>(1)?) {
                    assigned.insert(link.get::<_, i64>(0)?);
                }
            }
        }
        let mut list = db.prepare_cached(
            "SELECT id, name, kind, last_status, last_cert_days, last_jitter, chain
             FROM ping_task ORDER BY sort, id",
        )?;
        let mut cursor = list.query([])?;
        let mut catalog = Self { tasks: Vec::new(), jitter: HashMap::new() };
        while let Some(task) = cursor.next()? {
            let id = task.get::<_, i64>(0)?;
            let chain = task.get::<_, String>(6)?;
            if chain.trim().starts_with("push:") || (audience.is_some() && !assigned.contains(&id)) {
                continue;
            }
            let days = task.get::<_, Option<i64>>(4)?;
            let jitter = task.get::<_, Option<i64>>(5)?;
            catalog.jitter.insert(id, jitter);
            catalog.tasks.push(json!({
                "id": id, "name": task.get::<_, String>(1)?, "kind": task.get::<_, String>(2)?,
                "last_status": task.get::<_, Option<i64>>(3)?,
                "last_cert_days": days, "cert_days": days, "last_jitter": jitter,
            }));
        }
        Ok(catalog)
    }
}

const HOURLY: &str = "SELECT task_id, answered, lost, latency, hi FROM ping_hour
    WHERE node_id = ?1 AND ts >= ?2 AND ts < ?3
    AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1) ORDER BY ts";
const DETAIL: &str = "SELECT task_id, latency FROM ping_record
    WHERE node_id = ?1 AND ts >= ?2
    AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1) ORDER BY ts";

impl Db {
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
        let hours = hours.clamp(1, MAX_RETENTION_DAYS * 24);
        let start = now.saturating_sub(hours * 3600);
        self.snapshot(|snapshot| {
            let rolled_until = rolled_watermark(snapshot)?.unwrap_or(i64::MIN);
            let mut roster = snapshot
                .prepare_cached("SELECT id, name, country FROM node WHERE ?1 OR public != 0 ORDER BY sort, id")?;
            let candidates = roster.query_map([full || only_nodes.is_some()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })?;
            let mut selected = Vec::new();
            for candidate in candidates {
                let node = candidate?;
                if only_nodes.is_none_or(|scope| scope.contains(&node.0)) {
                    selected.push(node);
                }
            }
            let audience = (!full).then(|| selected.iter().map(|entry| entry.0).collect());
            let catalog = Catalog::read(snapshot, audience.as_ref())?;
            let mut latest = snapshot.prepare_cached("SELECT MAX(ts) FROM ping_record WHERE node_id = ?1")?;
            let mut hours_query = snapshot.prepare_cached(HOURLY)?;
            let mut detail_query = snapshot.prepare_cached(DETAIL)?;
            let mut nodes = Vec::with_capacity(selected.len());
            let mut cells = Vec::new();
            for (id, name, country) in selected {
                let mut distributions = BTreeMap::<i64, Distribution>::new();
                let mut boundary = start;
                if hours > DETAIL_DAYS * 24 {
                    let last = latest.query_row([id], |row| row.get::<_, Option<i64>>(0))?;
                    boundary = start.max(rolled_until).max(last.unwrap_or(0).saturating_sub(DETAIL_DAYS * 86400));
                }
                if boundary > start {
                    let mut rollups = hours_query.query(params![id, start, boundary])?;
                    while let Some(row) = rollups.next()? {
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
                    }
                }
                let mut detail = detail_query.query([id, boundary])?;
                while let Some(row) = detail.next()? {
                    let key = row.get(0)?;
                    if catalog.jitter.contains_key(&key) {
                        distributions.entry(key).or_default().sample(row.get(1)?);
                    }
                }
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
                nodes.push(json!({ "id": id, "node_id": id, "name": name, "country": country, "cells": index }));
            }
            Ok(json!({ "hours": hours, "nodes": nodes, "tasks": catalog.tasks, "cells": cells }))
        })
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::db::{Node, PingTask};

    #[test]
    fn aggregate_peak_and_timeout_do_not_distort_raw_jitter() {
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

    #[test]
    fn empty_and_lost_windows_have_distinct_wire_values() {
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

    #[test]
    fn both_views_obey_scope_and_preserve_the_loss_alias() -> Result<()> {
        let db = Db::open(":memory:")?;
        let node = db.create_node(&Node { public: false, ..Node::default() }, "private-grid")?;
        let task = db.save_ping_task(&PingTask {
            name: "restricted".into(),
            target: "example.test".into(),
            kind: "icmp".into(),
            interval: 60,
            nodes: vec![node],
            ..PingTask::default()
        })?;
        let now = 1_770_000_000;
        db.insert_pings(node, &[(task, now - 60, 25), (task, now, -1)])?;
        let public = db.latency_matrix(1, false, now)?;
        assert_eq!(public["tasks"], json!([]));
        assert_eq!(public["nodes"], json!([]));
        let scoped = db.latency_matrix_filtered(0, false, now, Some(&HashSet::from([node])))?;
        let flat = &scoped["cells"][0];
        let nested = &scoped["nodes"][0]["cells"][task.to_string()];
        assert_eq!(scoped["hours"], 1);
        assert_eq!(flat["task_id"], task);
        assert_eq!(nested["loss"], 50.0);
        assert_eq!(nested["loss_pct"], flat["loss_pct"]);
        assert_eq!(flat["latest"], 25);
        assert!(flat.get("loss").is_none());
        Ok(())
    }
}
