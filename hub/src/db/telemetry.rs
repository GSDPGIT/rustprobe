//! Metric ingestion, Gorilla TSDB chunking & compaction, hourly rollups, retention pruning, and 30-day SLA math.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use chrono::{DateTime, NaiveTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tracing::warn;

use super::models::{NodeSla, Span};
use super::probes::{ProbeSample, ProbeTally};
use super::{halted, let_waiters_in, Db, DETAIL_DAYS, LATE, ROLLED};
use crate::tsdb::{decode_chunk, encode_chunk, MetricSample};
use crate::calendar_zone::Zone;

const HUB_RESTART_GRACE_SECS: i64 = 180;
const HUB_RESTARTS_KEY: &str = "hub_restarts";
const HUB_LAST_STOP_KEY: &str = "hub_last_stop";

pub(super) fn rolled_watermark(conn: &Connection) -> Result<Option<i64>> {
    let raw: Option<String> =
        conn.query_row("SELECT value FROM setting WHERE key = ?1", [ROLLED], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|v| v.parse().ok()))
}

pub(super) fn oldest_timestamp(conn: &Connection, tables: &[&str]) -> Result<Option<i64>> {
    boundary_timestamp(conn, tables, false, i64::MIN)
}

fn newest_timestamp(conn: &Connection, tables: &[&str]) -> Result<Option<i64>> {
    boundary_timestamp(conn, tables, true, i64::MIN)
}

fn boundary_timestamp(conn: &Connection, tables: &[&str], latest: bool, from_ts: i64) -> Result<Option<i64>> {
    let agg = if latest { "MAX" } else { "MIN" };
    let branches: Vec<String> = tables
        .iter()
        .map(|tbl| {
            format!("SELECT (SELECT {agg}(ts) FROM {tbl} WHERE node_id = n.id AND ts >= ?1) AS ts FROM node n")
        })
        .collect();
    let sql = format!("SELECT {agg}(ts) FROM ({})", branches.join(" UNION ALL "));
    Ok(conn.query_row(&sql, [from_ts], |r| r.get(0))?)
}

fn verify_metric_chunk(hour_ts: i64, expected_count: i64, blob: &[u8]) -> Result<Vec<MetricSample>> {
    let rows = decode_chunk(blob)?;
    anyhow::ensure!(expected_count > 0 && rows.len() as i64 == expected_count, "invalid metric chunk row count");
    let valid_order = rows.iter().all(|s| s.ts >= hour_ts && s.ts < hour_ts.saturating_add(3_600))
        && rows.windows(2).all(|w| w[0].ts < w[1].ts);
    anyhow::ensure!(valid_order, "invalid metric chunk timestamp range");
    Ok(rows)
}

fn decode_metric_sample_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricSample> {
    Ok(MetricSample {
        ts: row.get(0)?, cpu: row.get(1)?, cpu_max: row.get(2)?, mem_used: row.get(3)?,
        swap_used: row.get(4)?, disk_used: row.get(5)?, net_rx: row.get(6)?, net_tx: row.get(7)?,
        net_rx_max: row.get(8)?, net_tx_max: row.get(9)?, tcp: row.get(10)?, udp: row.get(11)?,
        procs: row.get(12)?, disk_read: row.get(13)?, disk_write: row.get(14)?,
        temp: row.get(15)?, cpu_steal: row.get(16)?,
    })
}

fn map_chart_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "ts": r.get::<_, i64>(0)?, "cpu": r.get::<_, f64>(1)?, "mem_used": r.get::<_, i64>(2)?,
        "disk_used": r.get::<_, i64>(3)?, "net_rx": r.get::<_, i64>(4)?, "net_tx": r.get::<_, i64>(5)?,
        "net_rx_max": r.get::<_, i64>(6)?, "net_tx_max": r.get::<_, i64>(7)?, "cpu_max": r.get::<_, f64>(8)?,
        "minutes": r.get::<_, i64>(9)?, "swap_used": r.get::<_, i64>(10)?, "tcp": r.get::<_, i64>(11)?,
        "udp": r.get::<_, i64>(12)?, "procs": r.get::<_, i64>(13)?, "disk_read": r.get::<_, i64>(14)?,
        "disk_write": r.get::<_, i64>(15)?, "temp": r.get::<_, f64>(16)?, "cpu_steal": r.get::<_, f64>(17)?,
    }))
}

fn raw_hour(conn: &Connection, node: i64, hour: i64) -> rusqlite::Result<Vec<MetricSample>> {
    let mut stmt = conn.prepare_cached(
        "SELECT ts, cpu, cpu_max, mem_used, swap_used, disk_used, net_rx, net_tx,
                net_rx_max, net_tx_max, tcp, udp, procs, disk_read, disk_write, temp, cpu_steal
         FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600 ORDER BY ts",
    )?;
    let rows = stmt.query_map(params![node, hour], decode_metric_sample_row)?;
    rows.collect()
}

#[derive(Default)]
struct ChunkBucket {
    min_ts: i64, count: i64, sum_cpu: f64, max_cpu: f64, sum_mem: i128, sum_swap: i128,
    sum_disk: i128, sum_rx: i128, sum_tx: i128, max_rx: i64, max_tx: i64, sum_tcp: i128,
    sum_udp: i128, sum_procs: i128, sum_dread: i128, sum_dwrite: i128, sum_temp: f64,
    temp_hits: i64, sum_steal: f64,
}

impl ChunkBucket {
    fn from_first(s: &MetricSample) -> Self {
        Self {
            min_ts: s.ts, max_cpu: s.cpu.max(s.cpu_max),
            max_rx: s.net_rx.max(s.net_rx_max), max_tx: s.net_tx.max(s.net_tx_max),
            ..Self::default()
        }
    }

    fn ingest(&mut self, s: &MetricSample) {
        self.min_ts = self.min_ts.min(s.ts);
        self.count += 1;
        self.sum_cpu += s.cpu;
        self.max_cpu = self.max_cpu.max(s.cpu.max(s.cpu_max));
        self.sum_mem += i128::from(s.mem_used);
        self.sum_swap += i128::from(s.swap_used);
        self.sum_disk += i128::from(s.disk_used);
        self.sum_rx += i128::from(s.net_rx);
        self.sum_tx += i128::from(s.net_tx);
        self.max_rx = self.max_rx.max(s.net_rx.max(s.net_rx_max));
        self.max_tx = self.max_tx.max(s.net_tx.max(s.net_tx_max));
        self.sum_tcp += i128::from(s.tcp);
        self.sum_udp += i128::from(s.udp);
        self.sum_procs += i128::from(s.procs);
        self.sum_dread += i128::from(s.disk_read);
        self.sum_dwrite += i128::from(s.disk_write);
        if s.temp != 0.0 { self.sum_temp += s.temp; self.temp_hits += 1; }
        self.sum_steal += s.cpu_steal;
    }

    fn into_json(self, step: i64) -> Value {
        let denom = self.count as f64;
        let trunc = |v: i128| (v as f64 / denom) as i64;
        let rounded = |v: i128| (v as f64 / denom).round() as i64;
        let temp = if self.temp_hits > 0 { self.sum_temp / self.temp_hits as f64 } else { 0.0 };
        json!({
            "ts": (self.min_ts / step) * step, "cpu": self.sum_cpu / denom,
            "mem_used": trunc(self.sum_mem), "disk_used": trunc(self.sum_disk),
            "net_rx": trunc(self.sum_rx), "net_tx": trunc(self.sum_tx),
            "net_rx_max": self.max_rx, "net_tx_max": self.max_tx, "cpu_max": self.max_cpu,
            "minutes": self.count, "swap_used": trunc(self.sum_swap),
            "tcp": rounded(self.sum_tcp), "udp": rounded(self.sum_udp), "procs": rounded(self.sum_procs),
            "disk_read": trunc(self.sum_dread), "disk_write": trunc(self.sum_dwrite),
            "temp": temp, "cpu_steal": self.sum_steal / denom,
        })
    }
}

fn merge_intervals(mut pairs: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    pairs.retain(|&(s, e)| e > s);
    pairs.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(pairs.len());
    for (s, e) in pairs {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

fn parse_restart_windows(raw: Option<&str>) -> Vec<(i64, i64)> {
    let Some(text) = raw else { return Vec::new() };
    let Ok(items) = serde_json::from_str::<Vec<[i64; 2]>>(text) else {
        return Vec::new();
    };
    merge_intervals(items.into_iter().map(|[a, b]| (a, b)).collect())
}

impl Db {
    pub fn insert_metric(&self, node_id: i64, sample: &MetricSample) -> Result<()> {
        self.batched()?
            .prepare_cached(
                "INSERT OR REPLACE INTO metric (node_id, ts, cpu, mem_used, swap_used, disk_used, net_rx, net_tx, \
                 tcp, udp, procs, net_rx_max, net_tx_max, cpu_max, disk_read, disk_write, temp, cpu_steal) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
            )?
            .execute(params![
                node_id,
                sample.ts,
                sample.cpu,
                sample.mem_used,
                sample.swap_used,
                sample.disk_used,
                sample.net_rx,
                sample.net_tx,
                sample.tcp,
                sample.udp,
                sample.procs,
                sample.net_rx_max,
                sample.net_tx_max,
                sample.cpu_max,
                sample.disk_read,
                sample.disk_write,
                sample.temp,
                sample.cpu_steal,
            ])?;
        Ok(())
    }

    pub fn metrics(&self, node_id: i64, span: Span) -> Result<Vec<Value>> {
        let mut reader = self.reader();
        let conn = reader.transaction()?;
        if !span.hourly {
            let chunked: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM metric_chunk WHERE node_id = ?1 AND hour_ts + 3600 > ?2)",
                params![node_id, span.since],
                |r| r.get(0),
            )?;
            if chunked {
                return Self::metrics_combined_chunks(&conn, node_id, span);
            }
            let mut stmt = conn.prepare_cached(
                "SELECT (MIN(ts)/?3)*?3, AVG(cpu), CAST(AVG(mem_used) AS INTEGER),
                        CAST(AVG(disk_used) AS INTEGER),
                        CAST(AVG(net_rx) AS INTEGER), CAST(AVG(net_tx) AS INTEGER),
                        MAX(MAX(net_rx, net_rx_max)), MAX(MAX(net_tx, net_tx_max)),
                        MAX(MAX(cpu, cpu_max)), COUNT(*), CAST(AVG(swap_used) AS INTEGER),
                        CAST(ROUND(AVG(tcp)) AS INTEGER), CAST(ROUND(AVG(udp)) AS INTEGER),
                        CAST(ROUND(AVG(procs)) AS INTEGER),
                        CAST(AVG(disk_read) AS INTEGER), CAST(AVG(disk_write) AS INTEGER),
                        COALESCE(AVG(NULLIF(temp, 0)), 0.0), AVG(cpu_steal)
                 FROM metric WHERE node_id = ?1 AND ts >= ?2 GROUP BY ts/?3 ORDER BY ts/?3",
            )?;
            let rows = stmt.query_map(params![node_id, span.since, span.step], map_chart_row)?;
            return Ok(rows.collect::<Result<_, _>>()?);
        }

        let mark = rolled_watermark(&conn)?.unwrap_or(i64::MIN);
        let mut stmt = conn.prepare_cached(
            "SELECT (MIN(ts)/?3)*?3, SUM(cpu*w)/SUM(w), SUM(mem_used*w)/SUM(w), SUM(disk_used*w)/SUM(w),
                    SUM(net_rx*w)/SUM(w), SUM(net_tx*w)/SUM(w), MAX(rx_max), MAX(tx_max), MAX(cpu_top), SUM(w),
                    SUM(swap_used*w)/SUM(w), CAST(ROUND(SUM(tcp*w)*1.0/SUM(w)) AS INTEGER),
                    CAST(ROUND(SUM(udp*w)*1.0/SUM(w)) AS INTEGER),
                    CAST(ROUND(SUM(procs*w)*1.0/SUM(w)) AS INTEGER),
                    SUM(disk_read*w)/SUM(w), SUM(disk_write*w)/SUM(w),
                    COALESCE(SUM(CASE WHEN temp > 0 THEN temp*w END)/NULLIF(SUM(CASE WHEN temp > 0 THEN w END), 0), 0.0),
                    SUM(cpu_steal*w)/SUM(w)
             FROM (
                SELECT ts, minutes AS w, cpu, mem_used, disk_used, net_rx, net_tx,
                       net_rx_max AS rx_max, net_tx_max AS tx_max, cpu_max AS cpu_top,
                       swap_used, tcp, udp, procs, disk_read, disk_write, temp, cpu_steal
                FROM metric_hour WHERE node_id = ?1 AND ts >= ?2 AND ts < ?4
                UNION ALL
                SELECT ts, 1, cpu, mem_used, disk_used, net_rx, net_tx,
                       MAX(net_rx, net_rx_max), MAX(net_tx, net_tx_max), MAX(cpu, cpu_max),
                       swap_used, tcp, udp, procs, disk_read, disk_write, temp, cpu_steal
                FROM metric WHERE node_id = ?1
                  AND ts >= MAX(?2, ?4, (SELECT MAX(ts) FROM metric WHERE node_id = ?1) - ?5)
             )
             GROUP BY ts/?3 ORDER BY ts/?3",
        )?;
        let rows = stmt.query_map(params![node_id, span.since, span.step, mark, DETAIL_DAYS * 86_400], map_chart_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn metrics_combined_chunks(conn: &Connection, node_id: i64, span: Span) -> Result<Vec<Value>> {
        let mut by_ts: BTreeMap<i64, MetricSample> = BTreeMap::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT hour_ts, samples, data FROM metric_chunk
                 WHERE node_id = ?1 AND hour_ts + 3600 > ?2 ORDER BY hour_ts",
            )?;
            let mut rows = stmt.query(params![node_id, span.since])?;
            while let Some(r) = rows.next()? {
                let hour: i64 = r.get(0)?;
                let count: i64 = r.get(1)?;
                let blob: Vec<u8> = r.get(2)?;
                match verify_metric_chunk(hour, count, &blob) {
                    Ok(samples) => {
                        for sample in samples {
                            if sample.ts >= span.since {
                                by_ts.insert(sample.ts, sample);
                            }
                        }
                    }
                    Err(_) => warn!("skipping corrupt metric chunk: node={node_id} hour={hour}"),
                }
            }
        }
        {
            let mut stmt = conn.prepare_cached(
                "SELECT ts, cpu, cpu_max, mem_used, swap_used, disk_used, net_rx, net_tx,
                        net_rx_max, net_tx_max, tcp, udp, procs, disk_read, disk_write, temp, cpu_steal
                 FROM metric WHERE node_id = ?1 AND ts >= ?2 ORDER BY ts",
            )?;
            let mut rows = stmt.query(params![node_id, span.since])?;
            while let Some(r) = rows.next()? {
                let sample = decode_metric_sample_row(r)?;
                by_ts.insert(sample.ts, sample);
            }
        }

        let step = span.step.max(1);
        let mut buckets: BTreeMap<i64, ChunkBucket> = BTreeMap::new();
        for sample in by_ts.into_values() {
            buckets
                .entry(sample.ts / step)
                .or_insert_with(|| ChunkBucket::from_first(&sample))
                .ingest(&sample);
        }
        Ok(buckets.into_values().map(|b| b.into_json(step)).collect())
    }

    pub fn roll_up(&self, now: i64, keep_days: i64) -> Result<usize> {
        let newest = {
            let conn = self.conn();
            if rolled_watermark(&conn)?.is_none() {
                if let Some(first) = oldest_timestamp(&conn, &["metric", "ping_record"])? {
                    let aligned = (first.div_euclid(3_600) * 3_600).to_string();
                    conn.execute(
                        "INSERT OR REPLACE INTO setting (key, value) VALUES (?1, ?2)",
                        params![ROLLED, &aligned],
                    )?;
                    self.settings
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(ROLLED.to_owned(), aligned);
                }
            }
            newest_timestamp(&conn, &["metric", "ping_record"])?
        };
        let Some(latest_ts) = newest else { return Ok(0) };
        let floor = (now - keep_days * 86_400).div_euclid(3_600) * 3_600;
        let limit = (now - 3_600 - LATE).min(latest_ts - 3_600);
        let mut folded = 0usize;
        while !halted() && self.fold_one_hour(floor, limit)? {
            let_waiters_in();
            folded += 1;
        }
        Ok(folded)
    }

    fn fold_one_hour(&self, floor: i64, limit: i64) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(hour) = rolled_watermark(&tx)?.map(|h| h.max(floor)).filter(|&h| h <= limit) else {
            return Ok(false);
        };

        let mut written = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO metric_hour
                   (node_id, ts, minutes, cpu, cpu_max, mem_used, swap_used, disk_used, net_rx, net_tx,
                    net_rx_max, net_tx_max, tcp, udp, procs, disk_read, disk_write, temp, cpu_steal)
                 SELECT node_id, ?1, COUNT(*), AVG(cpu), MAX(MAX(cpu, cpu_max)),
                        CAST(AVG(mem_used) AS INTEGER), CAST(AVG(swap_used) AS INTEGER),
                        CAST(AVG(disk_used) AS INTEGER), CAST(AVG(net_rx) AS INTEGER),
                        CAST(AVG(net_tx) AS INTEGER), MAX(MAX(net_rx, net_rx_max)),
                        MAX(MAX(net_tx, net_tx_max)), CAST(ROUND(AVG(tcp)) AS INTEGER),
                        CAST(ROUND(AVG(udp)) AS INTEGER), CAST(ROUND(AVG(procs)) AS INTEGER),
                        CAST(AVG(disk_read) AS INTEGER), CAST(AVG(disk_write) AS INTEGER),
                        COALESCE(AVG(NULLIF(temp, 0)), 0.0), AVG(cpu_steal)
                 FROM metric WHERE node_id IN (SELECT id FROM node) AND ts >= ?1 AND ts < ?1 + 3600
                 GROUP BY node_id",
            )?
            .execute([hour])?;

        let node_ids: Vec<i64> = tx
            .prepare_cached("SELECT id FROM node")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;

        for node_id in node_ids {
            {
                let samples = raw_hour(&tx, node_id, hour)?;
                if !samples.is_empty() {
                    let encoded = encode_chunk(&samples)?;
                    tx.prepare_cached(
                        "INSERT OR REPLACE INTO metric_chunk (node_id, hour_ts, samples, data)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![node_id, hour, samples.len() as i64, encoded])?;
                }
            }

            let mut tallies: BTreeMap<i64, ProbeTally> = BTreeMap::new();
            let mut ping_stmt = tx.prepare_cached(
                "SELECT task_id, latency FROM ping_record
                 WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600
                   AND task_id IN (SELECT id FROM ping_task)",
            )?;
            let mut rows = ping_stmt.query(params![node_id, hour])?;
            while let Some(r) = rows.next()? {
                tallies.entry(r.get(0)?).or_default().add(ProbeSample::from_latency(r.get(1)?));
            }

            let mut ins = tx.prepare_cached(
                "INSERT OR REPLACE INTO ping_hour (node_id, task_id, ts, answered, lost, latency, lo, hi)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for (task_id, mut tally) in tallies {
                let med = tally.median();
                written += ins.execute(params![
                    node_id,
                    task_id,
                    hour,
                    tally.answered(),
                    tally.lost,
                    med,
                    tally.lo,
                    tally.hi
                ])?;
            }
        }

        let next_hour = if written == 0 {
            boundary_timestamp(&tx, &["metric", "ping_record"], false, hour + 3_600)?
                .map_or(hour + 3_600, |ts| (ts.div_euclid(3_600) * 3_600).max(hour + 3_600))
        } else {
            hour + 3_600
        };
        let mark_str = next_hour.to_string();
        tx.execute(
            "INSERT OR REPLACE INTO setting (key, value) VALUES (?1, ?2)",
            params![ROLLED, &mark_str],
        )?;
        tx.commit()?;
        self.settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ROLLED.to_owned(), mark_str);
        Ok(true)
    }

    pub fn prune(&self, keep_days: i64) -> Result<usize> {
        let now = Utc::now().timestamp();
        let node_ids: Vec<i64> = self
            .conn()
            .prepare_cached("SELECT id FROM node")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let raw_cutoff = now - keep_days.min(DETAIL_DAYS) * 86_400;
        let chunk_cutoff = raw_cutoff.div_euclid(3_600) * 3_600;
        let hourly_cutoff = now - keep_days * 86_400;

        let mut removed = 0usize;
        for id in node_ids {
            for (table, cutoff, wait_for_rollup) in [
                ("metric", raw_cutoff, true),
                ("ping_record", raw_cutoff, true),
                ("metric_hour", hourly_cutoff, false),
                ("ping_hour", hourly_cutoff, false),
            ] {
                loop {
                    if halted() {
                        return Ok(removed);
                    }
                    let conn = self.conn();
                    let bound = if wait_for_rollup {
                        cutoff.min(rolled_watermark(&conn)?.unwrap_or(i64::MIN))
                    } else {
                        cutoff
                    };
                    let earliest: Option<i64> = conn
                        .prepare_cached(&format!("SELECT MIN(ts) FROM {table} WHERE node_id = ?1"))?
                        .query_row([id], |r| r.get(0))?;
                    let Some(first_ts) = earliest.filter(|&ts| ts < bound) else {
                        break;
                    };
                    let slice_end = if wait_for_rollup { bound.min(first_ts + 86_400) } else { bound };
                    removed += conn
                        .prepare_cached(&format!("DELETE FROM {table} WHERE node_id = ?1 AND ts < ?2"))?
                        .execute(params![id, slice_end])?;
                    drop(conn);
                    let_waiters_in();
                }
            }
            if !halted() {
                let conn = self.conn();
                let bound = chunk_cutoff.min(rolled_watermark(&conn)?.unwrap_or(i64::MIN));
                removed += conn
                    .prepare_cached("DELETE FROM metric_chunk WHERE node_id = ?1 AND hour_ts < ?2")?
                    .execute(params![id, bound])?;
                drop(conn);
                let_waiters_in();
            }
        }
        if !halted() {
            removed += self
                .conn()
                .prepare_cached("DELETE FROM push_sample WHERE ts < ?1")?
                .execute([now.saturating_sub(7 * 86_400)])?;
        }
        Ok(removed)
    }

    pub fn compact_chunks(&self, now: i64, hot_secs: i64) -> Result<usize> {
        let node_ids: Vec<i64> = self
            .conn()
            .prepare_cached("SELECT id FROM node")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let cutoff = (now - hot_secs.max(0)).div_euclid(3_600) * 3_600;
        let mut compacted = 0usize;

        for id in node_ids {
            if halted() {
                return Ok(compacted);
            }
            let candidate_hours: Vec<i64> = {
                let conn = self.conn();
                let Some(mark) = rolled_watermark(&conn)? else { continue };
                let bound = cutoff.min(mark);
                let earliest: Option<i64> = conn
                    .prepare_cached("SELECT MIN(ts) FROM metric WHERE node_id = ?1")?
                    .query_row([id], |r| r.get(0))?;
                let Some(first_ts) = earliest.filter(|&ts| ts < bound) else { continue };
                let start_hour = first_ts.div_euclid(3_600) * 3_600;
                let hours = conn
                    .prepare_cached(
                        "SELECT hour_ts FROM metric_chunk
                         WHERE node_id = ?1 AND hour_ts >= ?2 AND hour_ts < ?3 ORDER BY hour_ts",
                    )?
                    .query_map(params![id, start_hour, bound], |r| r.get(0))?
                    .collect::<Result<Vec<i64>, _>>()?;
                hours
            };

            for hour_ts in candidate_hours {
                if halted() {
                    return Ok(compacted);
                }
                let mut conn = self.conn();
                let tx = conn.transaction()?;
                let chunk: Option<(i64, Vec<u8>)> = tx
                    .query_row(
                        "SELECT samples, data FROM metric_chunk WHERE node_id = ?1 AND hour_ts = ?2",
                        params![id, hour_ts],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((expected, blob)) = chunk else { continue };
                let Ok(samples) = verify_metric_chunk(hour_ts, expected, &blob) else {
                    warn!("retaining raw metrics for corrupt chunk: node={id} hour={hour_ts}");
                    continue;
                };
                // A late replacement can leave the count unchanged. Never discard a
                // correction, or overwrite a complete chunk with a partial hour.
                if raw_hour(&tx, id, hour_ts)? != samples {
                    continue;
                }
                let deleted = tx.execute(
                    "DELETE FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600",
                    params![id, hour_ts],
                )?;
                tx.commit()?;
                drop(conn);
                compacted += deleted;
                if deleted > 0 {
                    let_waiters_in();
                }
            }
        }
        Ok(compacted)
    }

    pub fn record_hub_stop(&self, stop_ts: i64) -> Result<()> {
        self.set(HUB_LAST_STOP_KEY, &stop_ts.to_string())
    }

    pub fn record_hub_restart(&self, start_ts: i64) -> Result<()> {
        let conn = self.conn();
        let last_stop = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [HUB_LAST_STOP_KEY], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|&s| s > 0 && s <= start_ts && start_ts - s <= 7 * 86_400);

        if last_stop.is_none() {
            let has_history: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM metric LIMIT 1) OR EXISTS(SELECT 1 FROM metric_hour LIMIT 1)",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if !has_history {
                return Ok(());
            }
        }

        let stop_ts = last_stop.unwrap_or_else(|| start_ts.saturating_sub(60));
        let existing: Option<String> = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [HUB_RESTARTS_KEY], |r| r.get(0))
            .optional()?;
        let mut windows = parse_restart_windows(existing.as_deref());
        windows.push((stop_ts, start_ts.saturating_add(HUB_RESTART_GRACE_SECS)));

        let cutoff = start_ts.saturating_sub(31 * 86_400);
        windows.retain(|&(_, end)| end >= cutoff);
        let mut merged: Vec<[i64; 2]> = merge_intervals(windows).into_iter().map(|(s, e)| [s, e]).collect();
        if merged.len() > 256 {
            merged.drain(0..(merged.len() - 256));
        }

        let encoded = serde_json::to_string(&merged)?;
        conn.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![HUB_RESTARTS_KEY, encoded],
        )?;
        conn.execute("DELETE FROM setting WHERE key = ?1", [HUB_LAST_STOP_KEY])?;
        Ok(())
    }

    pub fn sla_summary(&self, now: DateTime<Utc>, hub: &Zone) -> Result<HashMap<i64, NodeSla>> {
        let today = hub.date(now);
        let mut day_edges = [0i64; 31];
        for (idx, edge) in day_edges.iter_mut().enumerate() {
            let offset = idx as i64 - 29;
            let day = if offset < 0 {
                today.checked_sub_days(chrono::Days::new((-offset) as u64)).unwrap_or(today)
            } else {
                today.checked_add_days(chrono::Days::new(offset as u64)).unwrap_or(today)
            };
            *edge = hub.instant(day.and_time(NaiveTime::MIN)).timestamp();
        }
        let window_start = day_edges[0];
        let now_ts = now.timestamp();

        let mut reader = self.reader();
        let conn = reader.transaction()?;
        let mark = rolled_watermark(&conn)?.unwrap_or(i64::MIN);
        let restarts = parse_restart_windows(
            conn.query_row("SELECT value FROM setting WHERE key = ?1", [HUB_RESTARTS_KEY], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .as_deref(),
        );
        let nodes: Vec<(i64, i64, i64)> = conn
            .prepare_cached("SELECT id, created_at, last_seen FROM node")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;

        let day_index = |ts: i64| -> Option<usize> {
            let pos = day_edges.partition_point(|&b| b <= ts).checked_sub(1)?;
            (pos < 30).then_some(pos)
        };

        let mut summary = HashMap::with_capacity(nodes.len());
        let mut hour_q = conn.prepare_cached(
            "SELECT ts, minutes FROM metric_hour WHERE node_id = ?1 AND ts >= ?2 AND ts < ?3",
        )?;
        let mut min_q = conn.prepare_cached(
            "SELECT ts FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts <= ?3",
        )?;

        for (node_id, created_at, last_seen) in nodes {
            let mut reported = [0i64; 30];
            let mut first_hour: Option<(i64, i64)> = None;
            let mut first_min: Option<i64> = None;

            if mark > window_start {
                let mut rows = hour_q.query(params![node_id, window_start, mark])?;
                while let Some(r) = rows.next()? {
                    let ts: i64 = r.get(0)?;
                    let mins: i64 = r.get(1)?;
                    if first_hour.is_none_or(|(f, _)| ts < f) {
                        first_hour = Some((ts, mins));
                    }
                    if let Some(d) = day_index(ts) {
                        reported[d] += mins.max(0);
                    }
                }
            }

            let raw_start = window_start.max(mark);
            if raw_start <= now_ts {
                let mut rows = min_q.query(params![node_id, raw_start, now_ts])?;
                while let Some(r) = rows.next()? {
                    let ts: i64 = r.get(0)?;
                    first_min = Some(first_min.map_or(ts, |f| f.min(ts)));
                    if let Some(d) = day_index(ts) {
                        reported[d] += 1;
                    }
                }
            }

            if first_hour.is_none() && first_min.is_none() && last_seen <= 0 {
                summary.insert(node_id, (None, None));
                continue;
            }

            let active_from = if created_at > 0 && created_at < window_start {
                window_start
            } else {
                let first_seen = if let Some((h_ts, h_mins)) = first_hour {
                    let end = if last_seen > h_ts && last_seen < h_ts + 3_600 {
                        last_seen
                    } else {
                        h_ts + 3_600
                    };
                    (end - h_mins.clamp(1, 60) * 60).max(h_ts)
                } else {
                    first_min.unwrap_or(last_seen)
                };
                if created_at > 0 { first_seen.max(created_at) } else { first_seen }
            };

            let mut bars = [255u8; 30];
            let mut sum_ok = 0i64;
            let mut sum_expected = 0i64;

            for d in 0..30 {
                let start = day_edges[d].max(active_from);
                let end = day_edges[d + 1].min(now_ts);
                if end <= start {
                    if reported[d] > 0 {
                        bars[d] = 100;
                        sum_ok += 1;
                        sum_expected += 1;
                    }
                    continue;
                }
                let base_expected = ((end - start) / 60).max(1);
                let exempt_secs: i64 = restarts
                    .iter()
                    .map(|&(ws, we)| (we.min(end) - ws.max(start)).max(0))
                    .sum();
                let expected = (base_expected - (exempt_secs + 59) / 60).max(0);
                if expected == 0 {
                    if reported[d] > 0 {
                        bars[d] = 100;
                        sum_ok += 1;
                        sum_expected += 1;
                    }
                    continue;
                }
                let ok = reported[d].clamp(0, expected);
                bars[d] = ((ok * 100 + expected / 2) / expected).clamp(0, 100) as u8;
                sum_ok += ok;
                sum_expected += expected;
            }

            if sum_expected == 0 {
                summary.insert(node_id, (None, None));
            } else {
                let pct = ((sum_ok as f64 * 10_000.0 / sum_expected as f64).round() / 100.0)
                    .clamp(0.0, 100.0);
                summary.insert(node_id, (Some(pct), Some(bars)));
            }
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Node;

    #[test]
    fn rollup_compaction_and_chunked_metric_queries_stay_consistent() {
        let db = Db::open(":memory:").unwrap();
        let node = db.create_node(&Node { name: "tsdb".into(), ..Default::default() }, "tok-tsdb").unwrap();
        let hour = 1_770_000_000 - (1_770_000_000 % 3_600);
        for m in 0..5 {
            let sample = MetricSample {
                ts: hour + m * 60,
                cpu: 10.0 + m as f64,
                mem_used: 1000,
                net_rx: 500,
                net_tx: 250,
                ..Default::default()
            };
            db.insert_metric(node, &sample).unwrap();
        }
        // Trigger rollup with a later sample so `hour` is complete.
        let later = hour + 3 * 3_600;
        db.insert_metric(node, &MetricSample {
            ts: later,
            cpu: 20.0,
            mem_used: 1200,
            ..Default::default()
        }).unwrap();
        let folded = db.roll_up(later + 3_600, 30).unwrap();
        assert!(folded >= 1);

        let before = db.metrics(node, Span::minutes(hour, 60)).unwrap();
        let compacted = db.compact_chunks(later + 3_600, 3_600).unwrap();
        assert_eq!(compacted, 5);
        let after = db.metrics(node, Span::minutes(hour, 60)).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before[0]["cpu"], after[0]["cpu"]);
        assert_eq!(before, after);
        assert_eq!(db.compact_chunks(later + 3_600, 3_600).unwrap(), 0);
    }

    #[test]
    fn a_late_correction_survives_compaction_even_when_the_row_count_is_unchanged() {
        let db = Db::open(":memory:").unwrap();
        let id = db.create_node(&Node { name: "corrected".into(), ..Default::default() }, "late").unwrap();
        let hour = 490_000 * 3600;
        for minute in 0..5 {
            db.insert_metric(id, &MetricSample {
                ts: hour + minute * 60,
                cpu: 12.0,
                mem_used: 1000,
                ..Default::default()
            }).unwrap();
        }
        let later = hour + 3 * 3600;
        db.insert_metric(id, &MetricSample {
            ts: later,
            cpu: 20.0,
            ..Default::default()
        }).unwrap();
        assert!(db.roll_up(later + 3600, 30).unwrap() > 0);
        db.insert_metric(id, &MetricSample {
            ts: hour + 120,
            cpu: 88.0,
            mem_used: 2000,
            ..Default::default()
        }).unwrap();

        let read = || db.metrics(id, Span::minutes(hour, 60)).unwrap();
        let corrected = read();
        assert_eq!(corrected[2]["cpu"], 88.0);
        db.roll_up(later + 7200, 30).unwrap();
        db.compact_chunks(later + 7200, 7200).unwrap();
        assert_eq!(read(), corrected);
    }

    #[test]
    fn hub_restart_window_exempts_brief_upgrade_downtime_from_sla() {
        for (hour, minute, expected_today) in [(6, 0, 100), (0, 2, 255)] {
            let now = "2026-12-12T00:00:00Z".parse::<DateTime<Utc>>().unwrap()
                + chrono::Duration::minutes(hour * 60 + minute);
            check_restart_window(now, expected_today);
        }
    }

    fn check_restart_window(now: DateTime<Utc>, expected_today: u8) {
        let db = Db::open(":memory:").unwrap();
        let node = db.create_node(&Node { name: "sla".into(), ..Default::default() }, "tok-sla").unwrap();
        let outage = db.create_node(&Node { name: "down".into(), ..Default::default() }, "down").unwrap();
        let base = now.timestamp() - 600;
        db.execute_for_test(&format!("UPDATE node SET created_at = {base}"));
        for i in 0..5 {
            db.insert_metric(node, &MetricSample {
                ts: base + i * 60,
                cpu: 5.0,
                ..Default::default()
            }).unwrap();
            if i < 2 {
                db.insert_metric(outage, &MetricSample {
                    ts: base + i * 60,
                    cpu: 5.0,
                    ..Default::default()
                }).unwrap();
            }
        }
        db.record_hub_stop(base + 300).unwrap();
        db.record_hub_restart(base + 420).unwrap();
        let sla = db.sla_summary(now, &Zone::hub(Some("UTC"))).unwrap();
        let (pct, bars) = sla.get(&node).copied().unwrap();
        assert_eq!(pct, Some(100.0));
        assert_eq!(bars.unwrap()[29], expected_today);
        assert!(sla[&outage].0.unwrap() < 100.0, "real downtime outside the grace period counts");
    }
}
