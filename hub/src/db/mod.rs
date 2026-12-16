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
                        .map_err($error)?;
                    Ok(())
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

mod alerts; mod access_store; mod backup; mod fleet; mod integrations;
mod latency_grid; mod models; mod probes; mod schema; mod status; mod telemetry;
pub(crate) use integrations::Heartbeat;
pub(crate) use probes::{NodeHistory, ProbeOrigin};
pub(crate) use latency_grid::ProbeScope;

// Shared storage vocabulary for domain queries. Keep individual models and
// domain-specific operations explicit in the owning module.
mod sql {
    pub(super) use anyhow::Result;
    pub(super) use chrono::Utc;
    pub(super) use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
    pub(super) use serde_json::{json, Value};
    pub(super) use std::collections::{BTreeMap, HashMap, HashSet};
    pub(super) use tracing::{info, warn};

    pub(super) use super::{verified_lookup, apply_changed, apply_sql, read_optional, read_rows, scalar, visit_rows, walk, Db};
}

use std::{
    collections::HashMap,
    sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}, Mutex, MutexGuard, RwLock, TryLockError},
    time::Duration,
};

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use tokio::runtime::RuntimeFlavor;

use crate::{crypto::Keyring, failure_log::Recurring, calendar_zone::Zone};

pub(crate) use status::PushClaim;
pub(crate) use fleet::{MuteResult, Sequence};
pub(crate) use models::{defaults, editor_input, deser_string_or_csv, sorted_selection, FleetTotals, GitOpsPushCheck, IncidentBody, Span, StatusPageRow, TaskSelection, Transfer};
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
const LATE: i64 = 3_600 + 60;

const READER_POOL_SIZE: usize = 4;

// The two cursors must use the same assignment filter and ordering:
// a removed task must disappear from both raw and archived series.
macro_rules! ping_series {
    ($fields:literal, $table:ident $(, $bound:literal)?) => {
        concat!("SELECT ts/?3, task_id, ", $fields, " FROM ", stringify!($table),
            " WHERE node_id = ?1 AND ts >= ?2", $($bound,)?
            " AND task_id IN (SELECT task_id FROM ping_node WHERE node_id = ?1) ORDER BY ts")
    };
}

const PING_ROWS: &str = ping_series!("latency", ping_record);
const PING_HOURS: &str = ping_series!("answered, lost, latency, lo, hi", ping_hour, " AND ts < ?4");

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
    move |error| match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => {
            anyhow::Error::from(error).context(crate::Shown(message.to_owned()))
        }
        _ => error.into(),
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
) -> Result<()> {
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
    let directory = std::path::Path::new(database).parent().filter(|path| !path.as_os_str().is_empty());
    if let Some(path) = directory {
        let escaped = path.to_string_lossy().replace('\'', "''");
        Connection::open_in_memory()?.execute_batch(&format!("PRAGMA temp_store_directory = '{escaped}'"))?;
    }
    Ok(())
}

/// Acquires `mutex`, yielding the Tokio multi-threaded worker slot if contention forces blocking.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    acquire(mutex.try_lock(), || mutex.lock())
}

pub(crate) fn db_blocking<R>(work: impl FnOnce() -> R) -> R {
    if tokio::runtime::Handle::try_current().is_ok_and(|rt| matches!(rt.runtime_flavor(), RuntimeFlavor::MultiThread)) {
        tokio::task::block_in_place(work)
    } else {
        work()
    }
}

/// Shared contention path for mutexes and both modes of a snapshot RwLock.
pub(crate) fn acquire<G>(
    attempt: std::sync::TryLockResult<G>,
    wait: impl FnOnce() -> std::sync::LockResult<G>,
) -> G {
    match attempt {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poison)) => poison.into_inner(),
        Err(TryLockError::WouldBlock) => db_blocking(|| wait().unwrap_or_else(|poison| poison.into_inner())),
    }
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
            return Ok(None);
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
}

pub(crate) fn load_caches(conn: &Connection, keyring: &Keyring) -> Result<CachedState> {
    let settings = read_rows(conn, "SELECT key, value FROM setting", [], |row| {
        let key: String = row.get(0)?;
        let raw: String = row.get(1)?;
        let value = if schema::is_encrypted_setting(&key) { keyring.open(&raw) } else { raw };
        Ok((key, value))
    })?;
    let has_passkeys = scalar(conn, "SELECT EXISTS(SELECT 1 FROM passkey)", [])?;
    Ok(CachedState { settings, has_passkeys })
}

// A failed explicit COMMIT and a statement-triggered rollback both invalidate
// pending readings. Only the holder of the journal reference can report it.
struct ReportJournal {
    writer: Mutex<Connection>,
    rollback: Rollback,
    errors: Recurring,
}

// The generation guards delayed completions, while the latch is
// consumed once by the ledger under its own lock.
#[derive(Default)]
struct Rollback {
    unseen: AtomicBool,
    generation: AtomicU64,
}

impl ReportJournal {
    fn attach(connection: Connection) -> Self {
        Self {
            writer: Mutex::new(connection),
            rollback: Rollback::default(),
            errors: Recurring::new("committing the reports' writes"),
        }
    }

    fn settled<'a>(&self, guard: MutexGuard<'a, Connection>) -> MutexGuard<'a, Connection> {
        if !guard.is_autocommit() {
            let _ = self.commit(&guard);
        }
        guard
    }

    fn invalidate(&self) {
        self.rollback.unseen.store(true, Ordering::SeqCst);
        self.rollback.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn commit(&self, writer: &Connection) -> Result<()> {
        writer.execute_batch("COMMIT").inspect_err(|err| {
            self.errors.failed(err.sqlite_error_code(), err);
            let _ = writer.execute_batch("ROLLBACK");
            self.invalidate();
        })?;
        self.errors.succeeded();
        Ok(())
    }

    fn begin(&self) -> Result<Batch<'_>> {
        let writer = lock(&self.writer);
        if writer.is_autocommit() {
            writer.execute_batch("BEGIN IMMEDIATE")?;
        }
        Ok(Batch { writer, pending: Some(self) })
    }
}

struct Batch<'a> {
    writer: MutexGuard<'a, Connection>,
    pending: Option<&'a ReportJournal>,
}

impl Batch<'_> {
    // Consume the rollback guard before trying to publish an alert.
    fn commit(mut self) -> Result<()> {
        self.pending.take().expect("active report batch").commit(&self.writer)
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if let Some(journal) = self.pending.filter(|_| self.writer.is_autocommit()) {
            journal.invalidate();
        }
    }
}

/// Optional replacement session is issued by the interactive password change only.
pub(crate) struct PasswordChange<'a> {
    pub digest: &'a str,
    pub replacement: Option<(&'a str, i64)>,
}

/// Main database handle.
///
/// Drop all readers before closing the writer and folding its WAL.
pub(crate) struct Db {
    pool: Option<ReadPool>,
    keyring: Keyring,
    settings: RwLock<Settings>,
    has_passkeys: AtomicBool,
    reports: ReportJournal,
}

impl Drop for Db { fn drop(&mut self) { self.commit_batch(); } }

// The API de-duplicates IDs. Internal callers may submit the same row
// twice; only allocate a set if SQLite reports fewer rows than supplied.
fn covers_selection(ids: &[i64], affected: usize) -> bool {
    affected == ids.len() || ids.iter().collect::<std::collections::HashSet<_>>().len() == affected
}

// One prepared write path for both the live writer and transactions.
// Decide from this statement's row count, never a connection-wide counter.
fn apply_changed(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<bool> {
    let mut statement = conn.prepare_cached(sql)?;
    Ok(statement.execute(values)? != 0)
}

fn apply_sql(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<()> {
    apply_changed(conn, sql, values).map(drop)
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

fn truncate_wal(conn: &Connection) {
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
}

fn schema_version(conn: &Connection) -> Result<i64> {
    scalar(conn, "PRAGMA user_version", [])
}

// Stream aggregates without collecting a Vec per query. A repeated scan
// can hold its prepared statement across nodes, not across transactions.
fn walk(
    query: &mut rusqlite::Statement<'_>,
    args: impl rusqlite::Params,
    mut consume: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> Result<()> {
    let mut rows = query.query(args)?;
    while let Some(row) = rows.next()? {
        consume(row)?;
    }
    Ok(())
}

fn visit_rows(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    consume: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> Result<()> {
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
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_optional<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    decode: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    use rusqlite::OptionalExtension;
    let mut statement = conn.prepare_cached(sql)?;
    Ok(statement.query_row(params, decode).optional()?)
}

impl Db {
    pub(crate) fn open(path: &str) -> Result<Self> {
        let (conn, keyring) = schema::connect(path)?;
        let pool = ReadPool::open(&conn)?;
        let CachedState { settings, has_passkeys } = load_caches(&conn, &keyring)?;
        Ok(Self {
            pool,
            keyring,
            settings: settings.into(),
            has_passkeys: has_passkeys.into(),
            reports: ReportJournal::attach(conn),
        })
    }

    fn change_one(&self, sql: &'static str, args: impl rusqlite::Params) -> Result<bool> {
        apply_changed(&self.conn(), sql, args)
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.reports.settled(self.current())
    }

    // The callback owns the transaction. A rejected write drops it without
    // committing; cache publication must finish before the writer is released.
    fn with_tx<T>(
        &self,
        mode: TransactionBehavior,
        run: impl FnOnce(Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut writer = self.conn();
        let tx = writer.transaction_with_behavior(mode)?;
        run(tx)
    }

    // Writer still held: never publish rolled-back settings or allow an
    // older transaction to overwrite a later cache entry.
    fn publish<T>(
        &self,
        tx: Transaction<'_>,
        values: impl IntoIterator<Item = (String, String)>,
        outcome: T,
    ) -> Result<T> {
        tx.commit()?;
        self.settings_mut().extend(values);
        Ok(outcome)
    }

    fn commit_issued(&self, tx: Transaction<'_>, table: &str, id: i64) -> Result<i64> {
        let issued = (format!("{table}_id_issued"), id.to_string());
        self.publish(tx, [issued], id)
    }

    // Some creates also return a value generated once inside the transaction.
    // The watermark must be published before the writer becomes available.
    fn issue<T>(
        &self, table: &str, save: impl FnOnce(&Transaction<'_>) -> Result<(i64, T)>,
    ) -> Result<(i64, T)> {
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            let created = save(&tx)?;
            self.commit_issued(tx, table, created.0).map(|_| created)
        })
    }

    fn create_record(
        &self, table: &str, insert: impl FnOnce(&Transaction<'_>) -> Result<i64>,
    ) -> Result<i64> {
        self.issue(table, |tx| insert(tx).map(|id| (id, ()))).map(|(id, ())| id)
    }

    // These inserts have no secondary cache to update after commit.
    fn create_limited(
        &self,
        table: &'static str,
        limit: i64,
        message: impl FnOnce(i64) -> String,
        insert: impl FnOnce(&Transaction<'_>, i64) -> Result<()>,
    ) -> Result<i64> {
        self.create_record(table, |tx| {
            check_capacity(tx, table, limit, message)?;
            let allocated = schema::next_id(tx, table)?;
            insert(tx, allocated)?;
            Ok(allocated)
        })
    }

    fn write<T>(
        &self,
        mode: TransactionBehavior,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.commit_if(mode, |_| true, operation)
    }

    // A logical rejection may follow partial SQL changes. Drop the transaction
    // without committing even on Ok if the domain outcome rejects the change.
    // Operations publishing caches under the lock own their commit separately.
    fn commit_if<T>(
        &self,
        mode: TransactionBehavior,
        accepted: impl FnOnce(&T) -> bool,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_tx(mode, |tx| {
            let outcome = operation(&tx)?;
            if accepted(&outcome) {
                tx.commit()?;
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

    pub(crate) fn commit_batch(&self) {
        drop(self.conn());
    }

    pub(crate) fn batch_lost(&self) -> bool {
        self.reports.rollback.unseen.swap(false, Ordering::SeqCst)
    }

    pub(crate) fn rollback_gen(&self) -> u64 {
        self.reports.rollback.generation.load(Ordering::SeqCst)
    }

    pub(crate) fn reader(&self) -> MutexGuard<'_, Connection> {
        let Some(pool) = &self.pool else { return self.conn() };
        self.flush_if_idle();
        if file_bytes(&pool.wal) > 4 << 20 {
            if let Some(first) = self.checkpoint_readers(pool) {
                return first;
            }
        }
        pool.checkout()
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
        let caches = load_caches(conn, &self.keyring)?;
        *self.settings_mut() = caches.settings;
        self.has_passkeys.store(caches.has_passkeys, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    pub(crate) fn file(&self) -> String {
        main_file(&self.conn())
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
    fn publish_settings<T>(
        &self,
        save: impl FnOnce(&Transaction<'_>, &mut Vec<(String, String)>) -> Result<T>,
    ) -> Result<T> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            let mut updates = Vec::new();
            let value = save(&tx, &mut updates)?;
            self.publish(tx, updates, value)
        })
    }

    pub(crate) fn apply_settings(
        &self,
        edits: &[(&str, &str)],
        password: Option<PasswordChange<'_>>,
    ) -> Result<()> {
        self.publish_settings(|tx, updates| {
            updates.reserve(edits.len() + 2);
            for &(key, value) in edits {
                let provider = match key {
                    "github_client_id" | "github_client_secret" | "github_redirect_uri"
                    | "github_allowed_users" => Some("github"),
                    "oidc_issuer" | "oidc_client_id" | "oidc_client_secret" | "oidc_admin_subjects"
                    | "oidc_auth_url" | "oidc_token_url" | "oidc_userinfo_url" => Some("oidc"),
                    _ => None,
                };
                let encrypted = schema::is_encrypted_setting(key);
                if let Some(provider) = provider {
                    let previous = schema::setting(tx, key)?
                        .map(|old| if encrypted { self.keyring.open(&old) } else { old });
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
                if let Some((token, expires)) = change.replacement {
                    anyhow::ensure!(Self::insert_password_session(tx, token, expires, change.digest)?);
                }
                updates.push((key.to_owned(), change.digest.to_owned()));
            }
            Ok(())
        })
    }

    pub(crate) fn record_backup_attempt(
        &self,
        finished_at: i64,
        status: &str,
        receipt: Option<&str>,
    ) -> Result<()> {
        let time = finished_at.to_string();
        let changes = [
            ("backup_last_at", time.as_str()), ("backup_last_status", status),
            ("backup_last_success_at", time.as_str()), ("backup_last_receipt", receipt.unwrap_or_default()),
        ];
        self.apply_settings(if receipt.is_some() { &changes } else { &changes[..2] }, None)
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
        if let Ok(uid) = id.parse::<u64>() {
            if allowed.iter().filter_map(|e| crate::auth::github_id(e)).any(|x| x == uid) {
                return Ok(Some(id.to_owned()));
            }
        }
        Ok(allowed
            .iter()
            .any(|name| name == login)
            .then(|| crate::auth::bound_id(&bindings, login).map(str::to_owned))
            .flatten())
    }

    pub(crate) fn apply_configuration<T>(
        &self,
        apply: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.publish_settings(|tx, updates| {
            let result = apply(tx)?;
            for table in ["node", "ping_task", "domain_watch", "push_check", "status_page"] {
                let key = format!("{table}_id_issued");
                if let Some(val) = schema::setting(tx, &key)? {
                    updates.push((key, val));
                }
            }
            let sql = "SELECT key, value FROM setting WHERE key GLOB 'theme_config:*'";
            visit_rows(tx, sql, [], |row| {
                updates.push((row.get(0)?, row.get(1)?));
                Ok(())
            })?;
            Ok(result)
        })
    }
}

// Fixture-only operations share one boundary: none are part of the live
// database interface, including direct SQL, session seeding and raw reads.
#[cfg(test)]
impl Db {
    #[track_caller]
    pub(crate) fn memory() -> Self {
        Self::open(":memory:").expect("initialize isolated test database")
    }

    #[track_caller]
    pub(crate) fn seed_node(&self, name: &str, public: bool, token: &str) -> i64 {
        let node = Node { name: name.to_owned(), public, ..Node::default() };
        self.create_node(&node, token).expect("insert fixture node")
    }

    pub(crate) fn create_session(&self, token_hash: &str, expires_at: i64) -> Result<()> {
        self.create_user_session(token_hash, expires_at, 0, "admin", "admin", "")
    }

    pub(crate) fn create_user_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        user_id: i64,
        username: &str,
        role: &str,
        allowed_groups: &str,
    ) -> Result<()> {
        apply_sql(
            &self.conn(),
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, allowed_groups, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'test')",
            rusqlite::params![token_hash, expires_at, user_id, username, role, allowed_groups],
        )
    }

    pub(crate) fn update_node(&self, id: i64, patch: &NodePatch) -> Result<bool> {
        self.update_nodes(&[id], patch)
    }

    pub(crate) fn stored_traffic(&self, node_id: i64) -> Traffic {
        let sql = concat!("SELECT ", models::counter_columns!(), " FROM traffic t WHERE node_id = ?1");
        let decode = |row: &rusqlite::Row<'_>| Traffic::read(row, 0, None);
        self.conn().query_row(sql, [node_id], decode).expect("traffic row exists")
    }

    pub(crate) fn push_check(&self, id: i64, reveal_token: bool) -> Result<Option<PushCheckRow>> {
        self.push_check_in(&self.reader(), id, reveal_token)
    }

    pub(crate) fn execute_for_test(&self, sql: &str) {
        let writer = self.conn();
        writer.execute_batch(sql).expect("execute fixture SQL");
        let _ = self.reload_caches(&writer);
    }

    pub(crate) fn insert_metric(&self, node_id: i64, sample: &crate::tsdb::MetricSample) -> Result<()> {
        self.reports.begin()?.insert_metric(node_id, sample)
    }
}
