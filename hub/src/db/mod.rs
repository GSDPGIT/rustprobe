//! SQLite storage coordinator: pooled read-only readers, batched telemetry writes, settings cache, and domain submodules.

// Named channels and DDNS rules both have one write-only credential.
// Keep columns and values together. A missing replacement keeps the old
// ciphertext; an explicit clear supplies a newly sealed empty value.
macro_rules! sealed_resource {
    ($table:ident ($db:ident, $input:ident: $ty:ty),
     create $create:ident, update $update:ident,
     limit $limit:ident, $message:literal,
     secret $column:ident = $plain:expr, replace $rotate:expr,
     error $error:expr,
     { $($field:ident: $value:expr,)+ }) => {
        pub(crate) fn $create(&$db, $input: &$ty) -> Result<i64> {
            let sealed = $db.keyring.seal($plain)?;
            $db.create_limited(
                stringify!($table), Self::$limit, |cap| format!($message, cap),
                |tx, id| {
                    let sql = concat!(
                        "INSERT INTO ", stringify!($table), " (id, created_at, ", stringify!($column),
                        $(", ", stringify!($field),)+ ") VALUES (?, ?, ?", $(sealed_resource!(@bind $field),)+ ")"
                    );
                    tx.prepare_cached(sql)?
                        .execute(params![id, crate::unix_now(), sealed, $($value,)+])
                        .map(drop)
                        .map_err($error)
                },
            )
        }

        pub(crate) fn $update(&$db, id: i64, $input: &$ty) -> Result<bool> {
            let sealed = ($rotate).then(|| $db.keyring.seal($plain)).transpose()?;
            let sql = concat!(
                "UPDATE ", stringify!($table), " SET ", stringify!($column),
                " = COALESCE(?, ", stringify!($column), ")",
                $(", ", stringify!($field), " = ?",)+ " WHERE id = ?"
            );
            let writer = $db.conn();
            let mut update = writer.prepare_cached(sql)?;
            let changed = update.execute(params![sealed, $($value,)+ id]).map_err($error)?;
            Ok(changed > 0)
        }
    };
    (@bind $field:ident) => { ", ?" };
}

// Only for resources whose deletion needs a single statement and no
// additional publication (sessions, passkeys and nodes use domain writes).
macro_rules! delete_by_id {
    ($method:ident, $table:ident) => {
        pub(crate) fn $method(&self, id: i64) -> Result<bool> {
            let sql = concat!("DELETE FROM ", stringify!($table), " WHERE id = ?1");
            self.change_one(sql, [id])
        }
    };
}

// A projection declares its connection policy at the call site: conn
// observes pending writes, reader uses the read pool. Keep transactional
// and credential checks explicit rather than deriving them from a table.
macro_rules! projections_api {
    ($($lane:ident $shape:ident $method:ident($($param:ident: $ty:ty)?) => $model:ident::$query:ident $(using $context:ident)?;)+) => {
        $(
            pub(crate) fn $method(&self $(, $param: $ty)?) -> Result<$shape<$model>> {
                let db = self.$lane();
                projections_api!(@fetch $shape, &db, $model::$query, [$($param)?],
                    projections_api!(@decoder self, $model $(, $context)?))
            }
        )+
    };
    (@decoder $db:ident, $model:ident) => { $model::decode };
    (@decoder $db:ident, $model:ident, $field:ident) => { |row| $model::decode(row, &$db.$field) };
    (@fetch Vec, $($args:tt)+) => { read_rows($($args)+) };
    (@fetch Option, $($args:tt)+) => { read_optional($($args)+) };
}

// The dashboard and matrix share a restricted, ordered source. Only the
// bucketed dashboard projection needs a timestamp divisor.
macro_rules! ping_series {
    ($fields:literal, $table:ident $(, $bound:literal)?) => {
        concat!("SELECT ", $fields, " FROM ", stringify!($table),
            " WHERE node_id = ?1 AND ts >= ?2", $($bound,)?
            " AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1) ORDER BY ts")
    };
}

const PING_ROWS: &str = ping_series!("ts/?3, task_id, latency", ping_record);
const PING_HOURS: &str = ping_series!("ts/?3, task_id, answered, lost, latency, lo, hi", ping_hour, " AND ts < ?4");

#[cfg(test)]
mod fixtures;

mod alerts; mod access_store; mod backup; mod fleet; mod integrations;
mod latency_grid; mod models; mod probes; mod schema; mod status; mod telemetry;
pub(crate) use access_store::SessionGrant;
pub(crate) use integrations::Heartbeat;
pub(crate) use probes::{NodeHistory, ProbeOrigin};
pub(crate) use latency_grid::ProbeScope;
pub(crate) use telemetry::verify_metric_chunk;

// Shared storage vocabulary for domain queries. Keep individual models and
// domain-specific operations explicit in the owning module.
mod sql {
    pub(super) use anyhow::Result;
    pub(super) use chrono::Utc;
    pub(super) use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
    pub(super) use serde::Serialize;
    pub(super) use serde_json::{json, Value};
    pub(super) use std::collections::{BTreeMap, HashMap, HashSet};
    pub(super) use tracing::{info, warn};

    pub(super) use super::{
        apply_changed, apply_count, apply_sql, commit_value, first_match,
        read_optional, read_rows, scalar, select_rows, unique_write,
        verified_lookup, visit_rows, walk, Db,
    };
}

use std::{
    collections::HashMap,
    sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}, Mutex, MutexGuard, RwLock, TryLockError},
    time::Duration,
};

use sql::{Connection, Result, Transaction, TransactionBehavior};
use rusqlite::OpenFlags;
use tokio::runtime::{Handle, RuntimeFlavor};

use crate::{crypto::Keyring, failure_log::Recurring, calendar_zone::Zone};

pub(crate) use schema::put_setting;
pub(crate) use status::{PublishedIncident, PushClaim};
pub(crate) use fleet::{MuteResult, Sequence};
pub(crate) use models::{LiveMeters, ReportWrite, defaults, editor_input, deser_string_or_csv, FleetTotals, GitOpsPushCheck, Span, StatusPageRow, TaskSelection, Transfer};
pub use models::{
    AlertLogInput, DdnsRuleInput, DdnsRuleRow, DomainWatchCheckResult, DomainWatchInput,
    DomainWatchRow, IncidentInput, IncidentRow, Node, NodePatch, NodeSla, NotifyChannelInput,
    NotifyChannelRow, PanelUserInput, PasskeyRecord, PingTask, ProbeDiagSummary, PushCheckInput,
    PushCheckRow, Registration, SessionMeta, StatusPageInput, Traffic, TrafficPatch, WebPushSubRow,
};

/// Maximum duration agent report writes stay buffered in the open batch transaction.
pub(crate) const BATCH: Duration = Duration::from_secs(1);

/// Days in each storage tier. The UI validates against the same maximum.
pub(crate) const MAX_RETENTION_DAYS: i64 = 365;
pub(crate) const DEFAULT_RETENTION_DAYS: i64 = 30;
pub(crate) const DETAIL_DAYS: i64 = 7;
const DETAIL_SECONDS: i64 = DETAIL_DAYS * 86_400;

/// Setting key storing the hourly rollup watermark timestamp.
pub(crate) const ROLLED: &str = "history_rolled";

/// Late-arrival buffer (seconds) before an hour is considered settled for rollup.
const LATE: i64 = 3_660;

const READER_POOL_SIZE: usize = 4;

static HALTED: AtomicBool = AtomicBool::new(false);

/// Signals long-running maintenance loops (`roll_up`, `prune`) to stop cleanly on shutdown.
pub(crate) fn halt() {
    HALTED.store(true, Ordering::Relaxed);
}

pub(crate) fn halted() -> bool {
    HALTED.load(Ordering::Relaxed)
}

/// Extracts the underlying SQLite error code from anywhere in an `anyhow::Error` chain.
pub(crate) fn error_code(err: &anyhow::Error) -> Option<rusqlite::ErrorCode> {
    err.chain().find_map(|cause| cause.downcast_ref::<rusqlite::Error>()?.sqlite_error_code())
}

// Report a domain-specific message only for constraint failures. All other
// database errors retain their original type for internal diagnostics.
fn constraint(message: &'static str) -> impl FnOnce(rusqlite::Error) -> anyhow::Error {
    move |error| {
        let code = error.sqlite_error_code();
        let cause = anyhow::Error::from(error);
        match code {
            Some(rusqlite::ErrorCode::ConstraintViolation) => cause.context(crate::Shown(message.to_owned())),
            _ => cause,
        }
    }
}

fn table_size(conn: &Connection, table: &str) -> Result<i64> {
    scalar(conn, &format!("SELECT COUNT(*) FROM {table}"), [])
}

fn check_capacity(
    tx: &Transaction<'_>,
    table: &'static str,
    limit: i64,
    message: impl FnOnce(i64) -> String,
) -> anyhow::Result<()> {
    validate!(table_size(tx, table)? < limit, "{}", message(limit))
}

/// Sanitizes untrusted agent-reported text by stripping control and HTML/attribute metacharacters.
pub(crate) fn reported_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"' | '\''))
        .take(max_chars)
        .collect()
}

/// Points SQLite temp scratch files at the database directory so `VACUUM` works inside read-only containers.
pub(crate) fn temp_files_beside(database: &str) -> Result<()> {
    let parent = std::path::Path::new(database).parent().filter(|path| !path.as_os_str().is_empty());
    parent.map_or(Ok(()), |path| {
        let escaped = path.to_string_lossy().replace('\'', "''");
        Connection::open_in_memory()?.execute_batch(&format!("PRAGMA temp_store_directory = '{escaped}'")).map_err(Into::into)
    })
}

/// Acquires `mutex`, yielding the Tokio multi-threaded worker slot if contention forces blocking.
pub(crate) fn lock<T>(guard: &Mutex<T>) -> MutexGuard<'_, T> {
    acquire(guard.try_lock(), || guard.lock())
}

pub(crate) fn db_blocking<R>(work: impl FnOnce() -> R) -> R {
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// Shared contention path for mutexes and both modes of a snapshot RwLock.
pub(crate) fn acquire<G>(
    attempt: std::sync::TryLockResult<G>,
    wait: impl FnOnce() -> std::sync::LockResult<G>,
) -> G {
    attempt.unwrap_or_else(|reason| match reason {
        TryLockError::Poisoned(poison) => poison.into_inner(),
        TryLockError::WouldBlock => db_blocking(|| wait().unwrap_or_else(std::sync::PoisonError::into_inner)),
    })
}

pub(crate) fn let_waiters_in() {
    std::thread::sleep(Duration::from_millis(1));
}

fn restrict_db_files(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        crate::storage_io::restrict_owner_file(&format!("{path}{suffix}"));
    }
}

const BUSY_LIMIT: Duration = Duration::from_secs(5);

pub(crate) fn open_read_only(file: &str) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(file, flags)?;
    reader.busy_timeout(BUSY_LIMIT)?;
    reader.execute_batch(schema::CONNECTION_PRAGMAS)?;
    Ok(reader)
}

// A memory database has just the writer. For files the reader handles and
// WAL always travel together, including the independent login connection.
struct ReadPool {
    slots: Box<[Mutex<Connection>]>,
    login: Mutex<Connection>,
    cursor: AtomicUsize,
    wal: String,
}

impl ReadPool {
    fn open(writer: &Connection) -> Result<Option<Self>> {
        let file = main_file(writer);
        if file.is_empty() {
            return anyhow::Ok(Option::None);
        }
        let connect = || open_read_only(&file).map(Mutex::new);
        let slots = (0..READER_POOL_SIZE).map(|_| connect()).collect::<Result<_>>()?;
        Ok(Some(Self {
            slots,
            login: connect()?,
            cursor: AtomicUsize::default(),
            wal: format!("{file}-wal"),
        }))
    }

    fn database(&self) -> &str {
        self.wal.strip_suffix("-wal").expect("WAL path")
    }

    fn checkout(&self) -> MutexGuard<'_, Connection> {
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % self.slots.len();
        let (before, after) = self.slots.split_at(start);
        after.iter().chain(before)
            .find_map(|slot| slot.try_lock().ok())
            .unwrap_or_else(|| lock(&after[0]))
    }
}

pub(crate) fn main_file(conn: &Connection) -> String {
    let filename = |row: &rusqlite::Row<'_>| row.get(2);
    conn.query_row("PRAGMA database_list", [], filename).unwrap_or_default()
}

pub(crate) fn file_bytes(path: &str) -> i64 {
    std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0)
}

pub(crate) fn disk_usage(file: &str) -> i64 {
    file_bytes(file) + file_bytes(&format!("{file}-wal"))
}

type Settings = HashMap<String, String>;

pub(crate) struct CachedState {
    settings: Settings,
    has_passkeys: bool,
    push_relay_tasks: std::collections::HashSet<i64>,
}

fn decode_setting(keyring: &Keyring, key: &str, raw: String) -> String {
    match schema::is_encrypted_setting(key) {
        true => keyring.open(&raw),
        false => raw,
    }
}

pub(crate) fn load_caches(conn: &Connection, keyring: &Keyring) -> Result<CachedState> {
    let settings = read_rows(conn, "SELECT key, value FROM setting", [], |row| {
        let key: String = row.get(0)?;
        let value = decode_setting(keyring, &key, row.get(1)?);
        Ok((key, value))
    })?;
    let has_passkeys = scalar(conn, "SELECT EXISTS(SELECT 1 FROM passkey)", [])?;
    let push_relay_tasks = read_rows(conn, "SELECT id FROM ping_task WHERE TRIM(chain) LIKE 'push:%'", [], |row| row.get(0))?;
    Ok(CachedState { settings, has_passkeys, push_relay_tasks })
}

// A failed explicit COMMIT and a statement-triggered rollback both invalidate
// pending readings. Only the holder of the journal reference can report it.
struct ReportJournal {
    writer: Mutex<Connection>,
    generation: AtomicU64,
    errors: Recurring,
}

// A receipt is local to one pending counter. An aborted batch invalidates
// every receipt at once, without requiring a sweep of the fleet.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportEpoch(u64);

impl ReportEpoch {
    pub(crate) fn revoke_stale(self, receipt: &mut Option<Self>) -> bool {
        receipt.take_if(|stamp| *stamp != self).is_some()
    }
}

impl ReportJournal {
    fn attach(connection: Connection) -> Self {
        ReportJournal {
            writer: Mutex::new(connection),
            generation: AtomicU64::new(0),
            errors: Recurring::new("committing the reports' writes"),
        }
    }

    fn flush(&self, writer: &Connection) -> Result<()> {
        match writer.is_autocommit() {
            true => anyhow::Ok(()),
            false => self.commit(writer),
        }
    }

    fn settled<'a>(&self, guard: MutexGuard<'a, Connection>) -> MutexGuard<'a, Connection> {
        let _ = self.flush(&guard);
        guard
    }

    fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn commit(&self, writer: &Connection) -> Result<()> {
        writer.execute_batch("COMMIT")
            .inspect(|_| { self.errors.succeeded(); })
            .inspect_err(|err| {
                crate::api::integrations::record_report_commit_failure();
                self.errors.failed(err.sqlite_error_code(), err);
                let _ = writer.execute_batch("ROLLBACK");
                self.invalidate();
            })
            .map_err(Into::into)
    }

    fn begin(&self) -> Result<ReportBatch<'_>> {
        let writer = lock(&self.writer);
        if writer.is_autocommit() {
            writer.execute_batch("BEGIN IMMEDIATE")?;
        }
        Ok(ReportBatch { writer, pending: Some(self) })
    }
}

struct ReportBatch<'a> {
    writer: MutexGuard<'a, Connection>,
    pending: Option<&'a ReportJournal>,
}

impl ReportBatch<'_> {
    // Consume the rollback guard before trying to publish an alert.
    fn commit(mut self) -> Result<()> {
        self.pending.take().expect("active report batch").commit(&self.writer)
    }
}

impl Drop for ReportBatch<'_> {
    fn drop(&mut self) {
        if let Some(journal) = self.pending.filter(|_| self.writer.is_autocommit()) {
            journal.invalidate();
        }
    }
}

/// Optional replacement session is issued by the interactive password change only.
pub(crate) struct PasswordChange<'a> {
    pub digest: &'a str,
    pub replacement: Option<SessionGrant<'a>>,
}

/// Main database handle.
///
/// Drop all readers before closing the writer and folding its WAL.
pub(crate) struct Db {
    pool: Option<ReadPool>,
    keyring: Keyring,
    settings: RwLock<Settings>,
    has_passkeys: AtomicBool,
    push_relay_tasks: RwLock<std::collections::HashSet<i64>>,
    restore_epoch: AtomicU64,
    pending_incidents: Mutex<HashMap<i64, std::sync::Weak<PublishedIncident>>>,
    reports: ReportJournal,
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.commit_batch();
    }
}

// The API de-duplicates IDs. Internal callers may submit the same row
// twice; only allocate a set if SQLite reports fewer rows than supplied.
fn covers_selection(ids: &[i64], affected: usize) -> bool {
    affected == ids.len() || ids.iter().collect::<std::collections::HashSet<_>>().len() == affected
}

// One prepared write path for both the live writer and transactions.
// Decide from this statement's row count, never a connection-wide counter.
fn apply_count(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<usize> {
    Ok(conn.prepare_cached(sql)?.execute(values)?)
}

// Only uniqueness/constraint failures carry the editor's public message.
// Keep the actual SQLite error (including its extended code) for callers.
fn unique_write(
    conn: &Connection, sql: &str, args: impl rusqlite::Params, conflict: &'static str,
) -> Result<bool> {
    conn.prepare_cached(sql)?.execute(args).map(|n| n != 0).map_err(constraint(conflict))
}

fn apply_changed(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<bool> {
    apply_count(conn, sql, values).map(|rows| rows != 0)
}

fn apply_sql(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<()> {
    apply_count(conn, sql, values).map(drop)
}

// The caller chooses a read snapshot or the writer (which flushes pending
// telemetry). Keep that decision explicit even for single-statement reads.
fn scalar<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<T> {
    Ok(conn.prepare_cached(sql)?.query_row(args, |row| row.get(0))?)
}

// A unique indexed digest is only a candidate: compare the entire stored
// value before exposing its row to the caller. Digest position varies by projection.
fn verified_lookup<T>(
    db: &Connection,
    query: &'static str,
    column: &'static str,
    digest: &str,
    project: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    let row = read_optional(db, query, [digest], |row| {
        let hash: String = row.get(column)?;
        Ok((hash, project(row)?))
    })?;
    Ok(row.and_then(|(hash, data)| {
        crate::auth::constant_eq(hash.as_bytes(), digest.as_bytes()).then_some(data)
    }))
}

// A successful operation alone does not make its result durable. Only
// hand the value to cache publishers after SQLite has accepted COMMIT.
fn commit_value<T>(tx: Transaction<'_>, value: T) -> Result<T> {
    tx.commit().map(|()| value).map_err(Into::into)
}

fn truncate_wal(conn: &Connection) {
    let _ = scalar::<i64>(conn, "PRAGMA wal_checkpoint(TRUNCATE)", []);
}

fn schema_version(conn: &Connection) -> Result<i64> {
    scalar(conn, "PRAGMA user_version", [])
}

// Stop on either the first decoded match or the first SQLite/decoder failure.
fn first_match<T>(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    inspect: impl FnMut(&rusqlite::Row<'_>) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let mut statement = conn.prepare_cached(sql)?;
    let mut rows = statement.query_and_then(args, inspect)?;
    rows.find_map(Result::transpose).transpose()
}

// Stream aggregates without collecting a Vec per query. A repeated scan
// can hold its prepared statement across nodes, not across transactions.
fn walk(
    query: &mut rusqlite::Statement<'_>,
    args: impl rusqlite::Params,
    consume: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> anyhow::Result<()> {
    query.query_and_then(args, consume)?.collect()
}

fn visit_rows(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    consume: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> anyhow::Result<()> {
    let mut query = conn.prepare_cached(sql)?;
    walk(&mut query, args, consume)
}

// Let the caller choose the collection: lists keep row order, snapshots
// and schema lookups build their final map or set without a staging Vec.
fn read_rows<T, Rows: FromIterator<T>>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    decode: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Rows> {
    let mut statement = conn.prepare_cached(sql)?;
    let rows = statement.query_map(params, decode)?;
    rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

// None is an intentional exclusion; a failed row must still abort the scan.
fn select_rows<T, Rows: FromIterator<T>>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    decode: impl FnMut(&rusqlite::Row<'_>) -> Result<Option<T>>,
) -> Result<Rows> {
    let mut statement = conn.prepare_cached(sql)?;
    let rows = statement.query_and_then(params, decode)?;
    rows.filter_map(Result::transpose).collect()
}

fn read_optional<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    decode: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    use rusqlite::OptionalExtension;
    conn.prepare_cached(sql)?.query_row(params, decode).optional().map_err(Into::into)
}

impl crate::db::Db {
    pub(crate) fn open(path: &str) -> Result<Self> {
        let (conn, keyring) = schema::connect(path)?;
        let pool = ReadPool::open(&conn)?;
        let CachedState { settings, has_passkeys, push_relay_tasks } = load_caches(&conn, &keyring)?;
        let handle = Self {
            pool,
            keyring,
            settings: settings.into(),
            has_passkeys: has_passkeys.into(),
            push_relay_tasks: push_relay_tasks.into(),
            restore_epoch: AtomicU64::new(0),
            pending_incidents: Mutex::default(),
            reports: ReportJournal::attach(conn),
        };
        Ok(handle)
    }

    fn change_one(&self, sql: &'static str, args: impl rusqlite::Params) -> Result<bool> {
        apply_changed(&self.conn(), sql, args)
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.reports.settled(self.current())
    }

    // The callback owns the transaction. A rejected write drops it without
    // committing; cache publication must finish before the writer is released.
    fn with_tx<T>(&self, mode: TransactionBehavior, run: impl FnOnce(Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut writer = self.conn();
        let tx = writer.transaction_with_behavior(mode)?;
        run(tx)
    }

    // Writer still held: never publish rolled-back settings or allow an
    // older transaction to overwrite a later cache entry.
    fn publish<T>(&self, tx: Transaction<'_>, vals: impl IntoIterator<Item = (String, String)>, out: T) -> Result<T> {
        commit_value(tx, out).inspect(|_| self.settings_mut().extend(vals))
    }

    fn commit_issued(&self, tx: Transaction<'_>, table: &str, id: i64) -> Result<i64> {
        let issued = (schema::issued_key(table), id.to_string());
        self.publish(tx, [issued], id)
    }

    fn create_record(&self, tbl: &str, insert: impl FnOnce(&Transaction<'_>) -> Result<i64>) -> Result<i64> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let id = insert(&tx)?;
            self.commit_issued(tx, tbl, id)
        })
    }

    // These inserts have no secondary cache to update after commit.
    fn create_limited(
        &self, tbl: &'static str, limit: i64, msg: impl FnOnce(i64) -> String,
        insert: impl FnOnce(&Transaction<'_>, i64) -> Result<()>,
    ) -> Result<i64> {
        self.create_record(tbl, |tx| {
            check_capacity(tx, tbl, limit, msg)?;
            let allocated = schema::next_id(tx, tbl)?;
            insert(tx, allocated).map(|()| allocated)
        })
    }

    // Deferred editors perform a read before deciding whether to mutate.
    // Commands that need to reserve a writer up front use immediate().
    fn edit<T>(&self, apply: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        self.commit_if(TransactionBehavior::Deferred, |_| true, apply)
    }

    fn immediate<T>(&self, apply: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        self.commit_if(TransactionBehavior::Immediate, |_| true, apply)
    }

    // A logical rejection may follow partial SQL changes. Drop the transaction
    // without committing even on Ok if the domain outcome rejects the change.
    // Operations publishing caches under the lock own their commit separately.
    fn commit_if<T>(
        &self, mode: TransactionBehavior, ok: impl FnOnce(&T) -> bool,
        op: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_tx(mode, |tx| {
            let outcome = op(&tx)?;
            if ok(&outcome) {
                return commit_value(tx, outcome);
            }
            Ok(outcome)
        })
    }

    fn snapshot<T>(&self, read: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut snapshot = self.reader();
        let view = snapshot.transaction()?;
        read(&view)
    }

    pub(crate) fn current(&self) -> MutexGuard<'_, Connection> {
        lock(&self.reports.writer)
    }

    pub(crate) fn auth_reader(&self) -> MutexGuard<'_, Connection> {
        self.pool.as_ref().map_or_else(|| self.conn(), |pool| lock(&pool.login))
    }

    pub(crate) fn commit_batch(&self) -> Result<()> {
        self.reports.flush(&self.current())
    }

    pub(crate) fn report_epoch(&self) -> ReportEpoch {
        ReportEpoch(self.reports.generation.load(Ordering::SeqCst))
    }

    pub(crate) fn reader(&self) -> MutexGuard<'_, Connection> {
        let Some(pool) = &self.pool else { return self.conn() };
        self.flush_if_idle();
        match file_bytes(&pool.wal) {
            bytes if bytes > 4 << 20 => self.checkpoint_readers(pool).unwrap_or_else(|| pool.checkout()),
            _ => pool.checkout(),
        }
    }

    fn flush_if_idle(&self) {
        drop(self.try_settled_writer());
    }

    fn try_settled_writer(&self) -> Option<MutexGuard<'_, Connection>> {
        self.reports.writer.try_lock().ok().map(|writer| self.reports.settled(writer))
    }

    fn checkpoint_readers<'a>(&self, pool: &'a ReadPool) -> Option<MutexGuard<'a, Connection>> {
        // Never wait for a reader while holding the writer. Use the first
        // reader for the caller and only park the others during the checkpoint.
        drop(self.reports.writer.try_lock().ok()?);
        let (head, rest) = pool.slots.split_first()?;
        let first = lock(head);
        let _parked: Vec<_> = rest.iter().map(lock).collect();
        if let Some(writer) = self.try_settled_writer() {
            let _ = writer.busy_timeout(Duration::ZERO);
            truncate_wal(&writer);
            let _ = writer.busy_timeout(BUSY_LIMIT);
        }
        Some(first)
    }

    fn settings_mut(&self) -> std::sync::RwLockWriteGuard<'_, Settings> {
        self.settings.write().unwrap_or_else(|err| err.into_inner())
    }

    pub(crate) fn reload_caches(&self, conn: &Connection) -> Result<()> {
        load_caches(conn, &self.keyring).map(|cached| {
            *self.settings_mut() = cached.settings;
            self.has_passkeys.store(cached.has_passkeys, Ordering::Relaxed);
            *self.push_relay_tasks.write().unwrap_or_else(|e| e.into_inner()) = cached.push_relay_tasks;
        })
    }

    pub(crate) fn is_push_relay_task(&self, task_id: i64) -> bool {
        self.push_relay_tasks.read().unwrap_or_else(|e| e.into_inner()).contains(&task_id)
    }

    pub(crate) fn set_push_relay_task(&self, task_id: i64, is_relay: bool) {
        let mut guard = self.push_relay_tasks.write().unwrap_or_else(|e| e.into_inner());
        match is_relay {
            true => { guard.insert(task_id); }
            false => { guard.remove(&task_id); }
        }
    }

    pub(crate) fn restore_epoch(&self) -> u64 {
        self.restore_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn bump_restore_epoch(&self) -> u64 {
        self.restore_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    pub(crate) fn file(&self) -> String {
        let writer = self.conn();
        main_file(&writer)
    }

    pub(crate) fn retention_days(&self) -> i64 {
        self.read_settings(Self::retention_from)
    }

    pub(crate) fn retention_from(settings: &Settings) -> i64 {
        let days = settings.get("retention_days").and_then(|raw| raw.parse().ok());
        i64::clamp(days.unwrap_or(DEFAULT_RETENTION_DAYS), 1, MAX_RETENTION_DAYS)
    }

    // Only project owned configuration here; never take a DB connection
    // from inside this callback (writers publish while holding the writer).
    pub(crate) fn read_settings<T>(&self, project: impl FnOnce(&Settings) -> T) -> T {
        let settings = self.settings.read().unwrap_or_else(|e| e.into_inner());
        project(&settings)
    }

    pub(crate) fn enabled_by_default(&self, key: &str) -> bool {
        self.read_settings(|settings| !matches!(settings.get(key), Some(value) if value == "off"))
    }

    pub(crate) fn get(&self, key: &str) -> Option<String> {
        self.read_settings(|values| values.get(key).cloned())
    }

    pub(crate) fn hub_zone(&self) -> Zone {
        let selected = self.get("timezone");
        Zone::hub(selected.as_deref())
    }

    pub(crate) fn set(&self, key: &str, value: &str) -> Result<()> {
        self.apply_settings(&[(key, value)], None)
    }

    // Return the publication list from the transaction. Both failure paths
    // (operation or commit) leave the old snapshot intact. Keep the writer
    // lock until the cache is published so two writers cannot swap order.
    fn publish_settings<T>(&self, save: impl FnOnce(&Transaction<'_>, &mut Vec<(String, String)>) -> Result<T>) -> Result<T> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let mut updates = Vec::new();
            let value = save(&tx, &mut updates)?;
            self.publish(tx, updates, value)
        })
    }

    pub(crate) fn apply_settings(&self, edits: &[(&str, &str)], password: Option<PasswordChange<'_>>) -> anyhow::Result<()> {
        self.apply_settings_guarded(edits, password, || true).map(|_| ())
    }

    pub(crate) fn set_alert_checkpoint(&self, key: &str, value: &str, epoch: u64) -> Result<()> {
        self.apply_settings_guarded(&[(key, value)], None, || epoch == self.restore_epoch()).map(|_| ())
    }

    // The writer publishes a single winning pair, using the normal settings
    // encryption and cache path. A concurrent initializer must reread it.
    pub(crate) fn publish_vapid_if_unchanged(
        &self, epoch: u64, observed: Option<&str>, private: &str, public: &str,
    ) -> Result<bool> {
        let edits = [("vapid_private_key", private), ("vapid_public_key", public)];
        let changes = if observed == Some(private) { &edits[1..] } else { &edits[..] };
        self.apply_settings_guarded(changes, None, || {
            self.restore_epoch() == epoch && self.get("vapid_private_key").as_deref() == observed
        })
    }

    fn apply_settings_guarded(
        &self, edits: &[(&str, &str)], password: Option<PasswordChange<'_>>, current: impl FnOnce() -> bool,
    ) -> Result<bool> {
        self.publish_settings(|tx, updates| {
            if !current() { return Ok(false); }
            updates.reserve(edits.len() + 2);
            for &(key, value) in edits {
                let provider = match key {
                    "github_client_id" | "github_client_secret" | "github_redirect_uri"
                    | "github_allowed_users" => Some("github"),
                    "oidc_issuer" | "oidc_client_id" | "oidc_client_secret" | "oidc_admin_subjects"
                    | "oidc_auth_url" | "oidc_token_url" | "oidc_userinfo_url" => Some("oidc"),
                    _other => Option::None,
                };
                let encrypted = schema::is_encrypted_setting(key);
                if let Some(provider) = provider {
                    let previous = schema::setting(tx, key)?
                        .map(|old| decode_setting(&self.keyring, key, old));
                    if previous.as_deref() != Some(value) {
                        Self::rotate_sso_epoch(tx, provider)?;
                    }
                }
                if key == "github_allowed_users" {
                    let ids = crate::auth::GITHUB_IDS;
                    let previous = schema::setting(tx, ids)?.unwrap_or_default();
                    let retained = crate::auth::keep_listed(&previous, value);
                    schema::put_setting(tx, ids, &retained)?;
                    updates.push((ids.to_owned(), retained));
                }
                let sealed = encrypted.then(|| self.keyring.seal(value)).transpose()?;
                schema::put_setting(tx, key, sealed.as_deref().unwrap_or(value))?;
                updates.push((key.to_owned(), value.to_owned()));
            }

            if let Some(change) = password {
                let key = "admin_password_hash";
                schema::put_setting(tx, key, change.digest)?;
                apply_sql(tx, "DELETE FROM session", [])?;
                if let Some(grant) = change.replacement {
                    anyhow::ensure!(grant.password(tx, change.digest)?);
                }
                updates.push((key.to_owned(), change.digest.to_owned()));
            }
            anyhow::Ok(true)
        })
    }

    pub(crate) fn record_backup_attempt(
        &self, finished_at: i64, status: &str, receipt: Option<&str>, slot: Option<&str>,
    ) -> anyhow::Result<()> {
        let time = finished_at.to_string();
        let mut changes = vec![("backup_last_at", time.as_str()), ("backup_last_status", status)];
        if let Some(body) = receipt {
            changes.push(("backup_last_success_at", time.as_str()));
            changes.push(("backup_last_receipt", body));
            if let Some(key) = slot {
                changes.push(("backup_last_slot", key));
            }
        }
        self.apply_settings(&changes, None)
    }

    fn rotate_sso_epoch(conn: &Connection, provider: &str) -> Result<()> {
        schema::put_setting(conn, &format!("{provider}_session_epoch"), &crate::auth::random_token())?;
        apply_sql(conn, "DELETE FROM session WHERE source = ?1", [provider])
    }

    pub(crate) fn allowed_github_account(&self, login: &str, id: &str) -> Result<Option<String>> {
        let conn = self.auth_reader();
        let (list, bindings): (String, String) = conn.query_row(
            "SELECT
                COALESCE((SELECT value FROM setting WHERE key = 'github_allowed_users'), ''),
                COALESCE((SELECT value FROM setting WHERE key = 'github_user_ids'), '')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let allowed = crate::auth::allowed_logins(&list);
        let direct = id.parse::<u64>().is_ok_and(|uid| {
            allowed.iter().any(|name| crate::auth::github_id(name) == Some(uid))
        });
        let account = direct.then_some(id).or_else(|| {
            allowed.iter().find(|name| *name == login)?;
            crate::auth::bound_id(&bindings, login)
        });
        Ok(account.map(str::to_owned))
    }

    pub(crate) fn apply_configuration<T>(&self, apply: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>) -> Result<T> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let result = apply(&tx)?;
            // Read the post-apply cache delta with one prepared statement.
            let marks = ["node", "ping_task", "domain_watch", "push_check", "status_page"].map(schema::issued_key);
            let sql = "SELECT key, value FROM setting WHERE key IN (?1, ?2, ?3, ?4, ?5) OR key GLOB 'theme_config:*'";
            let updates: Vec<(String, String)> = read_rows(&tx, sql, rusqlite::params_from_iter(marks), |row| Ok((row.get(0)?, row.get(1)?)))?;
            let relays: std::collections::HashSet<i64> = read_rows(&tx, "SELECT id FROM ping_task WHERE TRIM(chain) LIKE 'push:%'", [], |row| row.get(0))?;
            self.publish(tx, updates, result).inspect(|_| {
                *self.push_relay_tasks.write().unwrap_or_else(|e| e.into_inner()) = relays;
            })
        })
    }
}
