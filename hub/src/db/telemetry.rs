//! Metric ingestion, Gorilla TSDB chunking & compaction, hourly rollups, retention pruning, and 30-day SLA math.

use super::sql::*;

use chrono::{DateTime, NaiveTime};

use super::models::{NodeSla, Span};
use super::schema::{put_setting, setting};
use super::probes::{ProbeSample, ProbeTally};
use super::{halted, let_waiters_in, DETAIL_DAYS, LATE, ROLLED};
use crate::tsdb::{decode_chunk, encode_chunk, MetricSample};
use crate::calendar_zone::Zone;

const HUB_RESTART_GRACE_SECS: i64 = 180;
const HUB_RESTARTS_KEY: &str = "hub_restarts";
const HUB_LAST_STOP_KEY: &str = "hub_last_stop";

pub(super) fn rolled_watermark(conn: &Connection) -> Result<Option<i64>> {
    Ok(setting(conn, ROLLED)?.and_then(|mark| mark.parse().ok()))
}

// Keep one index seek per node and table. Only three combinations are
// needed; build them once, rather than formatting a query every hour.
macro_rules! boundary {
    ($agg:ident, $first:ident $(, $other:ident)*) => {
        concat!("SELECT ", stringify!($agg), "(ts) FROM (",
            boundary!(@seek $agg, $first),
            $(" UNION ALL ", boundary!(@seek $agg, $other),)*
            ")")
    };
    (@seek $agg:ident, $table:ident) => {
        concat!("SELECT (SELECT ", stringify!($agg), "(ts) FROM ", stringify!($table),
                " WHERE node_id = n.id AND ts >= ?1) AS ts FROM node n")
    };
}

const FIRST_DETAIL: &str = boundary!(MIN, metric, ping_record);
const LAST_DETAIL: &str = boundary!(MAX, metric, ping_record);

pub(super) fn oldest_timestamp(conn: &Connection) -> Result<Option<i64>> {
    let all = boundary!(MIN, metric_hour, ping_hour, metric, ping_record);
    scalar(conn, all, [i64::MIN])
}

fn archive_bound(db: &Connection, cutoff: i64) -> Result<i64> {
    Ok(cutoff.min(rolled_watermark(db)?.unwrap_or(i64::MIN)))
}

fn hour_start(ts: i64) -> i64 {
    ts.div_euclid(3_600) * 3_600
}

pub(crate) fn verify_metric_chunk(hour_ts: i64, expected_count: i64, blob: &[u8]) -> Result<Vec<MetricSample>> {
    let rows = decode_chunk(blob)?;
    if expected_count <= 0 || rows.len() as i64 != expected_count {
        anyhow::bail!("invalid metric chunk row count");
    }
    // With strict ordering the two endpoints bound every interior timestamp.
    let within_hour = rows[0].ts >= hour_ts && rows[rows.len() - 1].ts < hour_ts.saturating_add(3_600);
    let valid = within_hour && rows.windows(2).all(|pair| pair[0].ts < pair[1].ts);
    valid.then_some(rows).ok_or_else(|| anyhow::anyhow!("invalid metric chunk timestamp range"))
}

// One ordered layout for writing minutes, reading samples, and producing both
// chart resolutions. All SQL is static so the statement cache can be reused.
macro_rules! metric_layout {
    ($($index:literal $field:ident => $minute:literal, $weighted:literal $(, $peak:literal)?;)+) => {
        const HOUR_SAMPLES: &str = concat!(
            "SELECT ts", $(", ", stringify!($field),)+
            " FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600 ORDER BY ts"
        );
        const LIVE_SAMPLES: &str = concat!(
            "SELECT ts", $(", ", stringify!($field),)+
            " FROM metric WHERE node_id = ?1 AND ts >= ?2 ORDER BY ts"
        );
        const REDUCE_HOUR: &str = concat!(
            "INSERT OR REPLACE INTO metric_hour (node_id, ts, minutes", $(", ", stringify!($field),)+
            ") SELECT node_id, ?1, COUNT(*)", $(", ", $minute,)+
            " FROM metric WHERE node_id IN (SELECT id FROM node) AND ts >= ?1 AND ts < ?1 + 3600
              GROUP BY node_id"
        );
        const MINUTE_CHART: &str = concat!(
            "SELECT (MIN(ts)/?3)*?3", $(", ", $minute,)+ ", COUNT(*)
             FROM metric WHERE node_id = ?1 AND ts >= ?2 GROUP BY ts/?3 ORDER BY ts/?3"
        );
        const HOURLY_CHART: &str = concat!(
            "SELECT (MIN(ts)/?3)*?3", $(", ", $weighted,)+ ", SUM(w) FROM (
                SELECT ts, minutes AS w", $(", ", stringify!($field),)+
               " FROM metric_hour WHERE node_id = ?1 AND ts >= ?2 AND ts < ?4
                UNION ALL SELECT ts, 1", $(", ", live_column!($field $(, $peak)?),)+
               " FROM metric WHERE node_id = ?1
                   AND ts >= MAX(?2, ?4, (SELECT MAX(ts) FROM metric WHERE node_id = ?1) - ?5)
              ) GROUP BY ts/?3 ORDER BY ts/?3"
        );

        impl super::ReportBatch<'_> {
            pub(super) fn insert_metric(&self, node_id: i64, sample: &MetricSample) -> Result<()> {
                const INSERT: &str = concat!(
                    "INSERT OR REPLACE INTO metric (node_id, ts", $(", ", stringify!($field),)+
                    ") VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)"
                );
                apply_sql(&self.writer, INSERT, params![node_id, sample.ts, $(sample.$field,)+])
            }
        }

        fn decode_metric_sample_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricSample> {
            Ok(MetricSample {
                ts: row.get(0)?,
                $($field: row.get($index)?,)+
            })
        }

        impl MetricSample {
            fn chart_point(&self, minutes: i64) -> Value {
                json!({
                    "ts": self.ts,
                    $((stringify!($field)): self.$field,)+
                    "minutes": minutes,
                })
            }
        }

        fn map_chart_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
            Ok(decode_metric_sample_row(row)?.chart_point(row.get(17)?))
        }
    };
}

// Minute maxima may be missing on older rows. Already folded hours use
// their stored peak directly, without applying the fallback a second time.
macro_rules! live_column {
    ($name:ident) => { stringify!($name) };
    ($name:ident, $expression:literal) => { $expression };
}

metric_layout! {
    1 cpu => "AVG(cpu)", "SUM(cpu*w)/SUM(w)";
    2 cpu_max => "MAX(MAX(cpu, cpu_max))", "MAX(cpu_max)", "MAX(cpu, cpu_max)";
    3 mem_used => "CAST(AVG(mem_used) AS INTEGER)", "SUM(mem_used*w)/SUM(w)";
    4 swap_used => "CAST(AVG(swap_used) AS INTEGER)", "SUM(swap_used*w)/SUM(w)";
    5 disk_used => "CAST(AVG(disk_used) AS INTEGER)", "SUM(disk_used*w)/SUM(w)";
    6 net_rx => "CAST(AVG(net_rx) AS INTEGER)", "SUM(net_rx*w)/SUM(w)";
    7 net_tx => "CAST(AVG(net_tx) AS INTEGER)", "SUM(net_tx*w)/SUM(w)";
    8 net_rx_max => "MAX(MAX(net_rx, net_rx_max))", "MAX(net_rx_max)", "MAX(net_rx, net_rx_max)";
    9 net_tx_max => "MAX(MAX(net_tx, net_tx_max))", "MAX(net_tx_max)", "MAX(net_tx, net_tx_max)";
    10 tcp => "CAST(ROUND(AVG(tcp)) AS INTEGER)", "CAST(ROUND(SUM(tcp*w)*1.0/SUM(w)) AS INTEGER)";
    11 udp => "CAST(ROUND(AVG(udp)) AS INTEGER)", "CAST(ROUND(SUM(udp*w)*1.0/SUM(w)) AS INTEGER)";
    12 procs => "CAST(ROUND(AVG(procs)) AS INTEGER)", "CAST(ROUND(SUM(procs*w)*1.0/SUM(w)) AS INTEGER)";
    13 disk_read => "CAST(AVG(disk_read) AS INTEGER)", "SUM(disk_read*w)/SUM(w)";
    14 disk_write => "CAST(AVG(disk_write) AS INTEGER)", "SUM(disk_write*w)/SUM(w)";
    15 temp => "COALESCE(AVG(NULLIF(temp, 0)), 0.0)",
        "COALESCE(SUM(CASE WHEN temp > 0 THEN temp*w END)/NULLIF(SUM(CASE WHEN temp > 0 THEN w END), 0), 0.0)";
    16 cpu_steal => "AVG(cpu_steal)", "SUM(cpu_steal*w)/SUM(w)";
}

pub(super) fn history_nodes(conn: &Connection) -> Result<Vec<i64>> {
    read_rows(conn, "SELECT id FROM node", [], |record| record.get(0))
}

// The caller holds the hour's transaction. Reuse the prepared statements and
// sample buffer across the fleet; only one node's probe tallies stay live.
fn archive_hour(conn: &Connection, hour: i64) -> Result<usize> {
    let mut metrics = conn.prepare_cached(HOUR_SAMPLES)?;
    let mut save_chunk = conn.prepare_cached(
        "INSERT OR REPLACE INTO metric_chunk (node_id, hour_ts, samples, data)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut probes = conn.prepare_cached(
        "SELECT task_id, latency FROM ping_record
         WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600
           AND task_id IN (SELECT id FROM ping_task)",
    )?;
    let mut save_probe = conn.prepare_cached(ProbeSample::ARCHIVE)?;
    let mut samples = Vec::new();
    // Keep the weighted median buffers bounded by the busiest single node.
    let mut available = Vec::new();
    let mut written = 0;
    for node in history_nodes(conn)? {
        samples.clear();
        for row in metrics.query_map([node, hour], decode_metric_sample_row)? {
            samples.push(row?);
        }
        if !samples.is_empty() {
            let payload = encode_chunk(&samples)?;
            save_chunk.execute(params![node, hour, samples.len() as i64, payload])?;
        }

        let mut readings = probes.query([node, hour])?;
        let mut groups = BTreeMap::<i64, ProbeTally>::new();
        while let Some(record) = readings.next()? {
            let latency = ProbeSample::from_latency(record.get(1)?);
            let tally = groups.entry(record.get(0)?).or_insert_with(|| available.pop().unwrap_or_default());
            tally.add(latency);
        }
        for (task, mut group) in groups {
            let point = group.finish();
            available.push(group);
            written += point.store(&mut save_probe, node, task, hour)?;
        }
    }
    Ok(written)
}

fn matches_archive(conn: &Connection, id: i64, start: i64, samples: &[MetricSample]) -> Result<bool> {
    let mut statement = conn.prepare_cached(HOUR_SAMPLES)?;
    let mut raw = statement.query([id, start])?;
    for expected in samples {
        let Some(record) = raw.next()? else { return Ok(false) };
        if decode_metric_sample_row(record)? != *expected {
            return Ok(false);
        }
    }
    Ok(raw.next()?.is_none())
}

// Integers use wide sums until the wire conversion. Declare each mean
// once, with the same truncation/rounding rule as the corresponding SQL.
macro_rules! chart_bucket {
    (truncate: $($plain:ident),+; round: $($round:ident),+) => {
        #[derive(Default)]
        struct ChunkBucket {
            min_ts: i64,
            count: i64,
            cpu: f64,
            steal: f64,
            temperature: f64,
            measured: i64,
            peak_cpu: f64,
            peak_rx: i64,
            peak_tx: i64,
            $($plain: i128,)+
            $($round: i128,)+
        }

        impl ChunkBucket {
            fn from_first(sample: &MetricSample) -> Self {
                Self {
                    min_ts: sample.ts,
                    peak_cpu: sample.cpu.max(sample.cpu_max),
                    peak_rx: sample.net_rx.max(sample.net_rx_max),
                    peak_tx: sample.net_tx.max(sample.net_tx_max),
                    ..Self::default()
                }
            }

            fn ingest(&mut self, sample: &MetricSample) {
                self.min_ts = self.min_ts.min(sample.ts);
                self.count += 1;
                self.cpu += sample.cpu;
                self.steal += sample.cpu_steal;
                self.peak_cpu = self.peak_cpu.max(sample.cpu.max(sample.cpu_max));
                self.peak_rx = self.peak_rx.max(sample.net_rx.max(sample.net_rx_max));
                self.peak_tx = self.peak_tx.max(sample.net_tx.max(sample.net_tx_max));
                if sample.temp != 0.0 {
                    self.temperature += sample.temp;
                    self.measured += 1;
                }
                $(self.$plain += i128::from(sample.$plain);)+
                $(self.$round += i128::from(sample.$round);)+
            }

            fn into_json(self, step: i64) -> Value {
                let count = self.count as f64;
                MetricSample {
                    ts: self.min_ts / step * step,
                    cpu: self.cpu / count,
                    cpu_max: self.peak_cpu,
                    net_rx_max: self.peak_rx,
                    net_tx_max: self.peak_tx,
                    temp: self.temperature / self.measured.max(1) as f64,
                    cpu_steal: self.steal / count,
                    $($plain: (self.$plain as f64 / count) as i64,)+
                    $($round: (self.$round as f64 / count).round() as i64,)+
                }.chart_point(self.count)
            }
        }
    };
}

chart_bucket! {
    truncate: mem_used, swap_used, disk_used, net_rx, net_tx, disk_read, disk_write;
    round: tcp, udp, procs
}

/// Both cursors are sorted. Only the current time bucket needs an accumulator;
/// finished buckets are already in the chart's response format.
struct ChartStream {
    step: i64,
    active: Option<ChunkBucket>,
    points: Vec<Value>,
}

impl ChartStream {
    fn accept(&mut self, sample: &MetricSample) {
        if self.active.as_ref().is_some_and(|b| b.min_ts / self.step != sample.ts / self.step) {
            self.finish_bucket();
        }
        self.active.get_or_insert_with(|| ChunkBucket::from_first(sample)).ingest(sample);
    }

    fn finish_bucket(&mut self) {
        if let Some(bucket) = self.active.take() {
            self.points.push(bucket.into_json(self.step));
        }
    }
}

fn merge_intervals(mut pairs: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    pairs.retain(|&(s, e)| e > s);
    pairs.sort_unstable_by_key(|&(s, _)| s);
    pairs.dedup_by(|next, previous| {
        let overlaps = next.0 <= previous.1;
        if overlaps {
            previous.1 = previous.1.max(next.1);
        }
        overlaps
    });
    pairs
}

fn restart_windows(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let encoded = setting(conn, HUB_RESTARTS_KEY)?;
    let windows = encoded.as_deref().and_then(|s| serde_json::from_str(s).ok());
    Ok(merge_intervals(windows.unwrap_or_default()))
}

impl Db {
    pub(crate) fn metrics(&self, node_id: i64, span: Span) -> Result<Vec<Value>> {
        self.snapshot(|conn| match span.hourly {
            false => Self::minute_series(conn, node_id, span),
            true => {
                let mark = rolled_watermark(conn)?.unwrap_or(i64::MIN);
                let args = [node_id, span.since, span.step, mark, super::DETAIL_SECONDS];
                read_rows(conn, HOURLY_CHART, args, map_chart_row)
            }
        })
    }

    fn minute_series(conn: &Connection, node_id: i64, span: Span) -> Result<Vec<Value>> {
        let mut blocks = conn.prepare_cached(
            "SELECT hour_ts, samples, data FROM metric_chunk
             WHERE node_id = ?1 AND hour_ts >= ?2 ORDER BY hour_ts",
        )?;
        let mut archives = blocks.query([node_id, span.since.saturating_sub(3599)])?;
        // The first seek also selects the SQL-only path; no separate EXISTS scan.
        let mut block = archives.next()?;
        if block.is_none() {
            return read_rows(conn, MINUTE_CHART, [node_id, span.since, span.step], map_chart_row);
        }
        let mut raw = conn.prepare_cached(LIVE_SAMPLES)?;
        let mut corrections = raw.query_map(params![node_id, span.since], decode_metric_sample_row)?;
        let mut live = corrections.next().transpose()?;
        let mut chart = ChartStream { step: span.step.max(1), active: None, points: Vec::new() };

        // Keep at most the unsealed hour. Imported chunks may overlap; a later
        // block wins within that overlap, and raw samples always take priority.
        let mut pending = Vec::<MetricSample>::new();
        loop {
            let boundary = block.map(|r| r.get::<_, i64>(0)).transpose()?;
            let sealed = pending.partition_point(|point| boundary.is_none_or(|end| point.ts < end));
            for archived in pending.drain(..sealed) {
                let ts = archived.ts;
                while let Some(point) = live.as_ref().filter(|p| p.ts < ts) {
                    chart.accept(point);
                    live = corrections.next().transpose()?;
                }
                if live.as_ref().is_none_or(|p| p.ts != ts) {
                    chart.accept(&archived);
                }
            }
            let (Some(row), Some(hour)) = (block, boundary) else { break };
            let blob = row.get_ref(2)?.as_blob()?;
            match verify_metric_chunk(hour, row.get(1)?, blob) {
                Ok(mut samples) => {
                    if hour < span.since {
                        samples.retain(|s| s.ts >= span.since);
                    }
                    if !pending.is_empty() {
                        // Newer block first: stable sorting preserves its priority on ties.
                        samples.append(&mut pending);
                        samples.sort_by_key(|s| s.ts);
                        samples.dedup_by_key(|s| s.ts);
                    }
                    pending = samples;
                }
                Err(_) => warn!("skipping corrupt metric chunk: node={node_id} hour={hour}"),
            }
            block = archives.next()?;
        }
        if let Some(last) = live {
            chart.accept(&last);
        }
        for sample in corrections {
            chart.accept(&sample?);
        }
        chart.finish_bucket();
        Ok(chart.points)
    }

    // Keep the writer guard until the committed watermark is visible in memory.
    fn commit_watermark(&self, tx: rusqlite::Transaction<'_>, timestamp: i64) -> Result<()> {
        let value = timestamp.to_string();
        put_setting(&tx, ROLLED, &value)?;
        self.publish(tx, [(ROLLED.to_owned(), value)], ())
    }

    fn rollup_limit(&self, open_hour: i64) -> Result<Option<i64>> {
        let mut writer = self.conn();
        if rolled_watermark(&writer)?.is_none() {
            if let Some(first) = scalar::<Option<i64>>(&writer, FIRST_DETAIL, [i64::MIN])? {
                self.commit_watermark(writer.transaction()?, hour_start(first).min(open_hour))?;
            }
        }
        Ok(scalar::<Option<i64>>(&writer, LAST_DETAIL, [i64::MIN])?
            .map(|last| hour_start(last).min(open_hour - 3_600)))
    }

    pub(crate) fn roll_up(&self, now: i64, keep_days: i64) -> Result<usize> {
        // Even an empty hour can receive late samples from another node.
        let open_hour = hour_start(now - LATE);
        let Some(limit) = self.rollup_limit(open_hour)? else { return Ok(0) };
        let floor = hour_start(now - keep_days * 86_400);
        Self::drain(|| {
            let mut writer = self.conn();
            let batch = writer.transaction()?;
            let next = rolled_watermark(&batch)?.map(|stamp| floor.max(stamp));
            let Some(hour) = next.filter(|stamp| *stamp <= limit) else { return Ok(None) };
            let rows = apply_count(&batch, REDUCE_HOUR, [hour])? + archive_hour(&batch, hour)?;
            let end = hour + 3_600;
            let next = match rows {
                0 => scalar::<Option<i64>>(&batch, FIRST_DETAIL, [end])?.map_or(end, |ts| end.max(hour_start(ts))),
                _ => end,
            };
            self.commit_watermark(batch, next.min(open_hour))?;
            Ok(Some(1))
        })
    }

    // A step owns its guard. Yield only after the statement/transaction
    // and writer have dropped. None ends a plan; zero is a completed step.
    fn drain(mut step: impl FnMut() -> Result<Option<usize>>) -> Result<usize> {
        let mut total = 0;
        while !halted() {
            let Some(n) = step()? else { break };
            total += n;
            let_waiters_in();
        }
        Ok(total)
    }

    // Take the id snapshot once. Do not pin the writer across nodes or yields.
    fn maintain_history(&self, process: impl FnMut(i64) -> Result<usize>) -> Result<usize> {
        let ids = history_nodes(&self.conn())?;
        ids.into_iter().take_while(|_| !halted()).map(process).sum()
    }

    pub(crate) fn prune(&self, keep_days: i64) -> Result<usize> {
        let now = crate::unix_now();
        let raw = now - keep_days.min(DETAIL_DAYS) * 86_400;
        let hourly = now - keep_days * 86_400;
        let plans = [("metric", true), ("ping_record", true), ("metric_hour", false), ("ping_hour", false)]
            .map(|(table, detail)| (
                format!("SELECT MIN(ts) FROM {table} WHERE node_id = ?1"),
                format!("DELETE FROM {table} WHERE node_id = ?1 AND ts < ?2"),
                detail,
            ));
        let mut removed = self.maintain_history(|node| {
            let mut count = 0;
            for (oldest, delete, detail) in &plans {
                count += Self::drain(|| {
                    let writer = self.conn();
                    let bound = if *detail { archive_bound(&writer, raw)? } else { hourly };
                    let first = scalar::<Option<i64>>(&writer, oldest, [node])?;
                    let Some(start) = first.filter(|&ts| ts < bound) else { return Ok(None) };
                    let end = if *detail { bound.min(start.saturating_add(86_400)) } else { bound };
                    apply_count(&writer, delete, [node, end]).map(Some)
                })?;
            }
            if !halted() {
                count += self.remove_old_chunks(node, hour_start(raw))?;
                let_waiters_in();
            }
            Ok(count)
        })?;
        if !halted() {
            removed += apply_count(&self.conn(), "DELETE FROM push_sample WHERE ts < ?1",
                [now.saturating_sub(7 * 86_400)])?;
        }
        Ok(removed)
    }

    fn remove_old_chunks(&self, node: i64, cutoff: i64) -> Result<usize> {
        let db = self.conn();
        let end = archive_bound(&db, cutoff)?;
        let sql = "DELETE FROM metric_chunk WHERE node_id = ?1 AND hour_ts < ?2";
        apply_count(&db, sql, [node, end])
    }

    fn archived_hours(&self, node: i64, cutoff: i64) -> Result<Vec<i64>> {
        let db = self.conn();
        let bound = archive_bound(&db, cutoff)?;
        let first: Option<i64> = scalar(&db, "SELECT MIN(ts) FROM metric WHERE node_id = ?1", [node])?;
        let Some(start) = first.filter(|&ts| ts < bound) else { return Ok(Vec::new()) };
        read_rows(
            &db,
            "SELECT c.hour_ts FROM metric_chunk c
             WHERE c.node_id = ?1 AND c.hour_ts >= ?2 AND c.hour_ts < ?3
               AND EXISTS (
                 SELECT 1 FROM metric m
                 WHERE m.node_id = c.node_id AND m.ts >= c.hour_ts AND m.ts < c.hour_ts + 3600
               )
             ORDER BY c.hour_ts",
            [node, hour_start(start), bound],
            |row| row.get(0),
        )
    }

    fn compact_hour(tx: &Connection, node: i64, hour: i64) -> Result<Option<usize>> {
        let key = [node, hour];
        let sql = "SELECT samples, data FROM metric_chunk WHERE node_id = ?1 AND hour_ts = ?2";
        let archived = read_optional(tx, sql, key, |row| {
            Ok(verify_metric_chunk(hour, row.get(0)?, row.get_ref(1)?.as_blob()?))
        })?.and_then(|result| {
            result.inspect_err(|_| warn!("retaining raw metrics for corrupt chunk: node={node} hour={hour}")).ok()
        });
        // A late replacement can leave the count unchanged. Only remove exact matches.
        let Some(samples) = archived else { return Ok(None) };
        let delete = "DELETE FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600";
        matches_archive(tx, node, hour, &samples)?.then(|| apply_count(tx, delete, key)).transpose()
    }

    pub(crate) fn compact_chunks(&self, now: i64, hot_secs: i64) -> Result<usize> {
        let cutoff = hour_start(now - hot_secs.max(0));
        self.maintain_history(|node| {
            let mut hours = self.archived_hours(node, cutoff)?.into_iter();
            Self::drain(|| {
                for hour in hours.by_ref().take_while(|_| !halted()) {
                    let compacted = self.commit_if(TransactionBehavior::Deferred, Option::is_some, |tx| {
                        Self::compact_hour(tx, node, hour)
                    })?;
                    if compacted.is_some_and(|n| n > 0) {
                        return Ok(compacted);
                    }
                }
                Ok(None)
            })
        })
    }

    pub(crate) fn record_hub_stop(&self, stop_ts: i64) -> Result<()> {
        self.set(HUB_LAST_STOP_KEY, &stop_ts.to_string())
    }

    pub(crate) fn record_hub_restart(&self, start_ts: i64) -> Result<()> {
        let conn = self.conn();
        let last_stop = setting(&conn, HUB_LAST_STOP_KEY)?
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|&s| s > 0 && s <= start_ts && start_ts - s <= 7 * 86_400);

        const HISTORY: &str = "SELECT EXISTS(SELECT 1 FROM metric) OR EXISTS(SELECT 1 FROM metric_hour)";
        let stop_ts = match last_stop {
            Some(ts) => ts,
            None if scalar::<bool>(&conn, HISTORY, []).unwrap_or(false) => start_ts.saturating_sub(60),
            None => return Ok(()),
        };
        let mut windows = restart_windows(&conn)?;
        windows.push((stop_ts, start_ts.saturating_add(HUB_RESTART_GRACE_SECS)));

        let cutoff = start_ts.saturating_sub(31 * 86_400);
        windows.retain(|&(_, end)| end >= cutoff);
        let merged = merge_intervals(windows);
        let recent = &merged[merged.len().saturating_sub(256)..];
        put_setting(&conn, HUB_RESTARTS_KEY, &serde_json::to_string(recent)?)?;
        apply_sql(&conn, "DELETE FROM setting WHERE key = ?1", [HUB_LAST_STOP_KEY])
    }

    pub(crate) fn sla_summary(&self, now: DateTime<Utc>, hub: &Zone) -> Result<HashMap<i64, NodeSla>> {
        let date = hub.date(now);
        let edges: [i64; 31] = std::array::from_fn(|index| {
            let offset = chrono::Duration::days(index as i64 - 29);
            let midnight = date.checked_add_signed(offset).unwrap_or(date).and_time(NaiveTime::MIN);
            hub.instant(midnight).timestamp()
        });
        self.snapshot(|conn| {
            let mark = rolled_watermark(conn)?.unwrap_or(i64::MIN);
            let restarts = restart_windows(conn)?;
            let clock = now.timestamp();
            let days = Coverage::prepare(&edges, clock, &restarts);
            let mut coverage = conn.prepare_cached(
                "SELECT ts, minutes FROM metric_hour WHERE node_id = ?1 AND ts >= ?5 AND ts < ?3
                 UNION ALL
                 SELECT ts, 1 FROM metric WHERE node_id = ?1 AND ts >= MAX(?2, ?3) AND ts <= ?4",
            )?;
            let mut chunk = conn.prepare_cached(
                "SELECT data FROM metric_chunk WHERE node_id = ?1 AND hour_ts = ?2 AND samples = ?3",
            )?;
            read_rows(conn, "SELECT id, created_at, last_seen FROM node", [], |node| {
                let id = node.get(0)?;
                // Include the UTC hour straddling the start of the first civil day.
                let samples = coverage.query([id, edges[0], mark, clock, hour_start(edges[0])])?;
                let detail = |hour, count| {
                    let mut rows = chunk.query([id, hour, count])?;
                    if let Some(row) = rows.next()? {
                        let verified = row.get_ref(0)?.as_blob().ok()
                            .and_then(|blob| verify_metric_chunk(hour, count, blob).ok());
                        if let Some(samples) = verified {
                            return Ok(Some(samples.into_iter().map(|sample| sample.ts).collect()));
                        }
                    }
                    // An invalid chunk prevents compaction, so raw rows may still exist.
                    let mut raw = conn.prepare_cached(
                        "SELECT ts FROM metric WHERE node_id = ?1 AND ts >= ?2 AND ts < ?2 + 3600 LIMIT 60",
                    )?;
                    let times = raw.query_map([id, hour], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
                    Ok((times.len() as i64 == count).then_some(times))
                };
                days.summarize(samples, mark, node.get(1)?, node.get(2)?, detail).map(|sla| (id, sla))
            })
        })
    }
}

// All nodes in one read transaction use the same civil-day boundaries,
// restart exemptions and rollup watermark. Only the first day can be partial.
struct Coverage<'a> {
    edges: &'a [i64; 31],
    split_hours: Vec<i64>,
    days: [(i64, i64); 30],
    restarts: &'a [(i64, i64)],
}

impl<'a> Coverage<'a> {
    fn prepare(edges: &'a [i64; 31], now: i64, restarts: &'a [(i64, i64)]) -> Self {
        let days = std::array::from_fn(|i| {
            let end = edges[i + 1].min(now);
            (end, Self::expected(restarts, edges[i], end))
        });
        let split_hours = edges.iter().copied()
            .filter(|&edge| hour_start(edge) != edge).map(hour_start).collect();
        Self { edges, split_hours, days, restarts }
    }

    fn expected(restarts: &[(i64, i64)], start: i64, end: i64) -> i64 {
        if start >= end { return 0 }
        let exempt: i64 = restarts.iter().map(|&(a, b)| (b.min(end) - a.max(start)).max(0)).sum();
        ((end - start) / 60).max(1) - (exempt + 59) / 60
    }

    fn summarize(
        &self, mut rows: rusqlite::Rows<'_>, mark: i64, created: i64, seen: i64,
        mut detail: impl FnMut(i64, i64) -> rusqlite::Result<Option<Vec<i64>>>,
    ) -> rusqlite::Result<NodeSla> {
        let mut minutes = [0_i64; 30];
        let mut earliest = None;
        let mut day = 0;
        let mut add = |ts: i64, count: i64, rolled: bool| {
            if ts < self.edges[0] { return; }
            if earliest.is_none_or(|(start, _)| ts < start) {
                earliest = Some((ts, rolled.then_some(count)));
            }
            // Reuse the current day for consecutive samples without assuming SQL order.
            if ts < self.edges[day] || day == minutes.len() || ts >= self.edges[day + 1] {
                day = self.edges.partition_point(|&edge| edge <= ts) - 1;
            }
            if let Some(n) = minutes.get_mut(day) {
                *n += count.max(0);
            }
        };
        while let Some(row) = rows.next()? {
            let ts = row.get::<_, i64>(0)?;
            let count = row.get::<_, i64>(1)?;
            let rolled = ts < mark;
            if rolled && self.split_hours.binary_search(&ts).is_ok() {
                // Only complete hours have a known sample in every minute.
                // Sparse hours need the original timestamps, even after compaction.
                if count == 60 {
                    for minute in 0..60 { add(ts + minute * 60, 1, false); }
                    continue;
                }
                if (1..60).contains(&count) {
                    if let Some(times) = detail(ts, count)? {
                        for minute in times { add(minute, 1, false); }
                        continue;
                    }
                }
                // When detail has expired, retain the legacy hour attribution.
            }
            add(ts, count, rolled);
        }
        let first = match earliest {
            None if seen <= 0 => return Ok((None, None)),
            _ if created > 0 && created < self.edges[0] => self.edges[0],
            Some((hour, Some(count))) => {
                let until = if seen > hour { seen.min(hour + 3600) } else { hour + 3600 };
                (until - count.clamp(1, 60) * 60).max(hour)
            }
            Some((ts, _)) => ts,
            None => seen,
        };
        let active = if created > 0 { first.max(created) } else { first };
        let (mut observed, mut possible) = (0, 0);
        let bars = std::array::from_fn(|i| {
            let (end, full) = self.days[i];
            let due = if active <= self.edges[i] { full } else { Self::expected(self.restarts, active, end) };
            // One recorded minute still counts on a fully exempt day.
            let span = due.max(i64::from(minutes[i] > 0));
            if span == 0 {
                return 255;
            }
            let ok = minutes[i].min(span);
            observed += ok;
            possible += span;
            ((ok * 100 + span / 2) / span) as u8
        });
        let percent = (possible > 0).then(|| (observed as f64 * 10_000.0 / possible as f64).round() / 100.0);
        Ok((percent, percent.map(|_| bars)))
    }
}

scenarios! {
    shared {
        use crate::db::Node;

        fn archived_fixture(
            db: &Db, id: i64, start: i64, point: impl Fn(i64) -> MetricSample, later_memory: i64,
        ) -> i64 {
            for minute in 0..5 {
                let sample = MetricSample { ts: start + minute * 60, mem_used: 1000, ..point(minute) };
                db.insert_metric(id, &sample).unwrap();
            }
            let later = start + 3 * 3600;
            let trigger = MetricSample { ts: later, cpu: 20.0, mem_used: later_memory, ..MetricSample::default() };
            db.insert_metric(id, &trigger).unwrap();
            assert!(db.roll_up(later + 3600, 30).unwrap() >= 1);
            later
        }

        fn check_restart_window(now: DateTime<Utc>, expected_today: u8) {
            let db = Db::memory();
            let node = db.seed_node("sla", false, "tok-sla");
            let outage = db.seed_node("down", false, "down");
            let base = now.timestamp() - 600;
            db.execute_for_test(&format!("UPDATE node SET created_at = {base}"));
            for i in 0..5 {
                let point = MetricSample {
                    ts: base + i * 60,
                    cpu: 5.0,
                    ..MetricSample::default()
                };
                db.insert_metric(node, &point).unwrap();
                if i < 2 {
                    db.insert_metric(outage, &point).unwrap();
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

    @check {
        fresh_history_and_empty_hours_keep_the_late_arrival_window_open {
            let hour = 490_000 * 3600;
            let now = hour + 30;
            let span = Span::chart(now, 8 * 24, None);
            for gap in [false, true] {
                let db = Db::memory();
                let early = db.seed_node("early", false, "early");
                let late = db.seed_node("late", false, "late");
                if gap {
                    db.insert_metric(early, &MetricSample { ts: hour - 4 * 3600, ..Default::default() })?;
                }
                db.insert_metric(early, &MetricSample { ts: hour, ..Default::default() })?;
                db.roll_up(now, 30)?;

                // Another node's preceding minute arrives after maintenance.
                db.insert_metric(late, &MetricSample { ts: hour - 60, cpu: 42.0, ..Default::default() })?;
                let live = db.metrics(late, span)?;
                assert_eq!(live.len(), 1, "gap={gap}");
                assert_eq!(live[0]["cpu"], 42.0);
                db.roll_up(hour + LATE, 30)?;
                assert_eq!(db.metrics(late, span)?, live);
            }
        }

        history_storage_depends_on_range_not_rendered_step {
            let detail_hours = DETAIL_DAYS * 24;
            let detail = Span::chart(0, detail_hours, Some(60));
            assert!(detail.step >= 3_600 && !detail.hourly);
            let longer = Span::chart(0, detail_hours + 1, None);
            assert!(longer.hourly);
            assert_eq!(longer.step, 3_600);
            assert_eq!(longer.since, -(detail_hours + 1) * 3_600);
        }

        hub_restart_window_exempts_brief_upgrade_downtime_from_sla {
            let windows = vec![(5, 9), (0, 2), (2, 5), (2, 3), (9, 9), (12, 11), (11, 12)];
            assert_eq!(merge_intervals(windows), [(0, 9), (11, 12)]);
            for (hour, minute, expected_today) in [(6, 0, 100), (0, 2, 255)] {
                let now = "2026-12-12T00:00:00Z".parse::<DateTime<Utc>>().unwrap()
                    + chrono::Duration::minutes(hour * 60 + minute);
                check_restart_window(now, expected_today);
            }
        }
    }

    @check(db = crate::db::Db::open(":memory:")?) {
        full_hour_keeps_daily_sla_across_fractional_midnight {
            let zone = Zone::parse("Asia/Kathmandu").unwrap();
            let now = "2026-12-12T21:00:00Z".parse::<DateTime<Utc>>()?;
            let start = now.timestamp() - 3 * 3600;
            let node = db.seed_node("midnight", false, "midnight");
            db.conn().execute("UPDATE node SET created_at = ?1, last_seen = ?1 + 3600 WHERE id = ?2", [start, node])?;
            // UTC 18:00 to 19:00 covers 23:45 to 00:45 in Kathmandu.
            for minute in 0..60 {
                db.insert_metric(node, &MetricSample { ts: start + minute * 60, ..Default::default() })?;
            }
            let live = db.sla_summary(now, &zone)?[&node];
            assert_eq!(live.0, Some(33.33));
            assert_eq!(&live.1.unwrap()[28..], &[100, 27]);
            let later = now + chrono::Duration::days(29);
            let first_day = db.sla_summary(later, &zone)?[&node];
            assert_eq!(first_day.1.unwrap()[0], 3);
            db.roll_up(now.timestamp(), 30)?;
            assert_eq!(db.sla_summary(now, &zone)?[&node], live);
            assert_eq!(db.compact_chunks(now.timestamp(), 7200)?, 60);
            db.conn().execute("DELETE FROM metric_chunk WHERE node_id = ?1", [node])?;
            assert_eq!(db.sla_summary(now, &zone)?[&node], live);
            assert_eq!(db.sla_summary(later, &zone)?[&node], first_day);
        }

        sparse_hour_uses_recorded_minutes_on_each_side_of_local_midnight {
            let zone = Zone::parse("Asia/Kolkata").unwrap();
            let now = "2026-12-12T21:00:00Z".parse::<DateTime<Utc>>()?;
            let start = now.timestamp() - 3 * 3600;
            let node = db.seed_node("sparse", false, "sparse");
            db.conn().execute("UPDATE node SET created_at = ?1, last_seen = ?1 + 3600 WHERE id = ?2", [start, node])?;
            for minute in [10, 30, 31, 50] {
                db.insert_metric(node, &MetricSample { ts: start + minute * 60, ..Default::default() })?;
            }
            let live = db.sla_summary(now, &zone)?[&node];
            assert_eq!(&live.1.unwrap()[28..], &[5, 2]);
            let later = now + chrono::Duration::days(29);
            let first_day = db.sla_summary(later, &zone)?[&node];
            db.roll_up(now.timestamp(), 30)?;
            assert_eq!(db.compact_chunks(now.timestamp(), 7200)?, 4);
            assert_eq!(db.sla_summary(now, &zone)?[&node], live);
            assert_eq!(db.sla_summary(later, &zone)?[&node], first_day);

            db.conn().execute("UPDATE metric_chunk SET data = X'00'", [])?;
            let damaged = db.sla_summary(now, &zone)?;
            assert_eq!(damaged[&node].0, Some(0.8));
            db.conn().execute("UPDATE metric_chunk SET data = 'bad'", [])?;
            assert_eq!(db.sla_summary(now, &zone)?, damaged);
            db.conn().execute("DELETE FROM metric_chunk", [])?;
            assert_eq!(db.sla_summary(now, &zone)?, damaged);
            for minute in [10, 30, 31] {
                db.insert_metric(node, &MetricSample { ts: start + minute * 60, ..Default::default() })?;
            }
            assert_eq!(db.sla_summary(now, &zone)?, damaged);
            db.insert_metric(node, &MetricSample { ts: start + 50 * 60, ..Default::default() })?;
            assert_eq!(db.sla_summary(now, &zone)?[&node], live);
        }

        rollup_compaction_and_chunked_metric_queries_stay_consistent {
            let node = db.seed_node("tsdb", false, "tok-tsdb");
            let hour = 1_770_000_000 - (1_770_000_000 % 3_600);
            let later = archived_fixture(&db, node, hour, |m| MetricSample {
                cpu: 10.0 + m as f64, net_rx: 500, net_tx: 250, ..MetricSample::default()
            }, 1200);

            let before = db.metrics(node, Span::minutes(hour, 60)).unwrap();
            let compacted = db.compact_chunks(later + 3_600, 3_600).unwrap();
            assert_eq!(compacted, 5);
            let after = db.metrics(node, Span::minutes(hour, 60)).unwrap();
            assert_eq!(before.len(), after.len());
            assert_eq!(before[0]["cpu"], after[0]["cpu"]);
            assert_eq!(before, after);
            assert_eq!(db.compact_chunks(later + 3_600, 3_600).unwrap(), 0);
        }

        a_late_correction_survives_compaction_even_when_the_row_count_is_unchanged {
            let id = db.seed_node("corrected", false, "late");
            let hour = 490_000 * 3600;
            let later = archived_fixture(&db, id, hour, |_| MetricSample {
                cpu: 12.0, ..MetricSample::default()
            }, 0);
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

        chart_stream_merges_overlaps_and_corrections_across_hour_boundaries {
            let id = db.create_node(&Node { name: "overlap".into(), ..Default::default() }, "chart")?;
            let sample = |ts, cpu| MetricSample { ts, cpu, ..Default::default() };
            let save = |start: i64, block: &[MetricSample]| -> Result<()> {
                db.conn().execute(
                    "INSERT INTO metric_chunk VALUES (?1, ?2, ?3, ?4)",
                    params![id, start, block.len() as i64, encode_chunk(block)?],
                )?;
                Ok(())
            };
            save(0, &[sample(1, 1.0), sample(3539, 5.0), sample(3599, 12.0)])?;
            save(3500, &[sample(3599, 24.0), sample(3601, 60.0)])?;
            save(7200, &[sample(7220, 18.0)])?;
            db.conn().execute("INSERT INTO metric_chunk VALUES (?1, 10800, 1, X'00')", [id])?;
            for row in [sample(3538, 2.0), sample(3601, 48.0), sample(11000, 70.0)] {
                db.insert_metric(id, &row)?;
            }

            let chart = db.metrics(id, Span::minutes(3538, 700))?;
            assert_eq!(chart.len(), 3);
            assert_eq!(chart[0]["minutes"], 4);
            assert_eq!(chart[0]["cpu"], 19.75);
            assert_eq!(chart[0]["cpu_max"], 48.0);
            assert_eq!(chart[1]["cpu"], 18.0);
            assert_eq!(chart[2]["cpu"], 70.0);
            let exact = db.metrics(id, Span::minutes(3599, 1))?;
            assert_eq!(exact[0]["cpu"], 24.0);
            assert_eq!(exact[1]["cpu"], 48.0);
        }

        compaction_requires_matching_content_and_length {
            let node = db.create_node(&Node { name: "length".into(), ..Default::default() }, "length")?;
            let samples = [60, 120].map(|ts| MetricSample { ts, ..Default::default() });
            db.insert_metric(node, &samples[0])?;
            assert!(!matches_archive(&db.conn(), node, 0, &samples)?);
            db.insert_metric(node, &samples[1])?;
            let conn = db.conn();
            assert!(!matches_archive(&conn, node, 0, &samples[..1])?);
            assert!(matches_archive(&conn, node, 0, &samples)?);
            drop(conn);

            // G4: archived_hours skips already-compacted hours even when an older hour retains raw rows
            let conn = db.conn();
            conn.execute("INSERT INTO metric_chunk VALUES (?1, 0, 2, ?2)", params![node, encode_chunk(&samples)?])?;
            let next_hour = [3660, 3720].map(|ts| MetricSample { ts, ..Default::default() });
            conn.execute("INSERT INTO metric_chunk VALUES (?1, 3600, 2, ?2)", params![node, encode_chunk(&next_hour)?])?;
            drop(conn);
            db.roll_up(10_800, 30)?;
            assert_eq!(db.archived_hours(node, 7200)?, vec![0]);
        }
    }
}
