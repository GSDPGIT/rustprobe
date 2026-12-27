//! SQLite DDL, incremental schema migrations (v1..v27), credential encryption audit, and monotonic ID issuance.

use super::sql::*;
use std::collections::hash_map::Entry;

pub(super) use crate::auth::sha256 as sha256_hex;

use crate::crypto::{Keyring, ENC_PREFIX};

/// Current SQLite `PRAGMA user_version` stamped by this Hub build.
pub(super) const SCHEMA_VERSION: i64 = 27;

// Keep version, credential checks and DDL in one ordered entry point.
// No schema write precedes successful verification of existing credentials.
pub(super) fn connect(path: &str) -> Result<(Connection, Keyring)> {
    let writer = Connection::open(path)?;
    let version = super::schema_version(&writer)?;
    anyhow::ensure!(version <= SCHEMA_VERSION, "数据库版本 {version} 高于此 Hub 支持的 {SCHEMA_VERSION}");
    let key = prepare_credentials(&writer, version, |store| {
        let ring = Keyring::load_or_create(path, || {
            visit_encrypted_credentials(store, |_, _| {
                anyhow::bail!("数据库已有加密凭据，请提供原数据库 .key 或 RUSTPROBE_SECRET_KEY")
            })
        })?;
        check_encrypted_credentials(store, &ring)?;
        Ok(ring)
    })?;
    let empty = scalar(&writer, "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table')", [])?;
    initialize(&writer)?;
    super::restrict_db_files(path);
    migrate(&writer, if empty { SCHEMA_VERSION } else { version }, &key)?;
    for name in issued_tables() {
        preserve_ids(&writer, name, None)?;
    }
    Ok((writer, key))
}

/// Settings keys sealed with AEAD at rest and hydrated into memory on load.
pub const ENCRYPTED_SETTINGS: [&str; 12] = [
    "github_client_secret", "totp_secret", "register_key", "oidc_client_secret",
    "notify_telegram_token", "notify_webhook_url", "notify_webhook_headers", "vapid_private_key",
    "backup_s3_secret_key", "backup_webdav_password", "backup_telegram_token", "backup_passphrase",
];

// Restore order, minimum backup contents and ID preservation are facets
// of the same inventory. A table should never be added to just one list.
// The second column marks monotone IDs, not merely an integer primary key.
const ORIGINAL: &[(&str, bool)] = &[
    ("setting", false), ("node", true), ("traffic", false), ("metric", false),
    ("ping_task", true), ("ping_node", false), ("ping_record", false), ("session", false),
];
const EXTENSIONS: &[(&str, bool)] = &[
    ("metric_hour", false), ("ping_hour", false), ("notify_channel", true), ("passkey", true),
    ("alert_log", false), ("status_page", true), ("incident", true), ("api_key", true),
    ("metric_chunk", false), ("domain_watch", true), ("push_check", true), ("push_sample", false),
    ("panel_user", true), ("status_subscriber", true), ("ddns_rule", true),
    ("webpush_sub", true), ("webpush_subscription", true), ("agent_event", false),
];

pub(super) fn required_tables() -> impl Iterator<Item = &'static str> {
    ORIGINAL.iter().map(|&(name, _)| name)
}

pub(super) fn managed_tables() -> impl Iterator<Item = &'static str> {
    required_tables().chain(EXTENSIONS.iter().map(|&(name, _)| name))
}

pub(super) fn issued_tables() -> impl Iterator<Item = &'static str> {
    ORIGINAL.iter().chain(EXTENSIONS).filter_map(|&(name, monotone)| monotone.then_some(name))
}

pub(super) fn is_encrypted_setting(key: &str) -> bool {
    ENCRYPTED_SETTINGS.contains(&key)
}

pub(super) fn setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    super::read_optional(conn, "SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0))
}

pub(crate) fn put_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    let sql = "INSERT INTO setting (key, value) VALUES (?1, ?2)
               ON CONFLICT(key) DO UPDATE SET value = excluded.value";
    apply_sql(conn, sql, [key, value])
}

// Startup, restore and transactional allocation must all honor the same
// high-water mark, including when the latest row has since been deleted.
pub(super) fn issued_key(table: &str) -> String {
    format!("{table}_id_issued")
}

fn watermark(conn: &Connection, table: &str) -> Result<(String, i64)> {
    let key = issued_key(table);
    let saved = "SELECT CAST(value AS INTEGER) FROM setting WHERE key = ?1";
    let sql = format!("SELECT MAX(COALESCE(({saved}), 0), COALESCE(MAX(id), 0)) FROM {table}");
    let high = scalar(conn, &sql, [&key])?;
    Ok((key, high))
}

pub(super) fn preserve_ids(conn: &Connection, table: &str, previous: Option<i64>) -> Result<()> {
    let (key, current) = watermark(conn, table)?;
    let high = previous.map_or(current, |old| old.max(current));
    put_setting(conn, &key, &high.to_string())
}

pub(super) fn issued(conn: &Connection, table: &str) -> Result<i64> {
    watermark(conn, table).map(|(_, high)| high)
}

pub(super) fn next_id(tx: &Transaction<'_>, table: &str) -> Result<i64> {
    let (key, high) = watermark(tx, table)?;
    let next = high.checked_add(1).ok_or_else(|| anyhow::anyhow!("{table}: ID exhausted"))?;
    put_setting(tx, &key, &next.to_string())?;
    Ok(next)
}

const TABLE_COLUMNS: &str = "SELECT name FROM pragma_table_info(?1)";

pub(super) fn columns_of(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    read_rows(conn, TABLE_COLUMNS, [table], |row| row.get(0))
}

const EMPTY: &str = "TEXT NOT NULL DEFAULT ''";
const ZERO: &str = "INTEGER NOT NULL DEFAULT 0";
const REAL_ZERO: &str = "REAL NOT NULL DEFAULT 0";

fn schema_contains(conn: &Connection, table: &str, fragment: &str) -> Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1 AND sql LIKE ?2)";
    scalar(conn, sql, (table, format!("%{fragment}%")))
}

// DDL and the validation that follows it must commit together. These
// callers also run on a restore candidate before a Db pool exists.
fn schema_transaction<T>(conn: &Connection, apply: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let transaction = conn.unchecked_transaction()?;
    let checked = apply(&transaction)?;
    commit_value(transaction, checked)
}

/// Identify the pre-v26 heartbeat table by its schema, not a product name.
/// Run before creating tables, or an empty replacement could hide existing rows.
/// A missing/wrong key must roll back the rename as well as the ID watermark.
pub(super) fn prepare_credentials<T>(
    conn: &Connection,
    version: i64,
    verify: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    if version >= 26 {
        return verify(conn);
    }
    let parent: Option<String> = read_optional(conn,
        "SELECT s.name FROM sqlite_schema s
         WHERE s.type = 'table' AND s.name GLOB 'push_*' AND s.name != 'push_check'
         AND s.name NOT GLOB '*[^a-z_]*'
         AND (SELECT count(*) FROM pragma_table_info(s.name)
              WHERE name IN ('token_enc','token_hash','last_push_at','interval_secs')) = 4",
        [],
        |row| row.get(0),
    )?;
    let Some(table) = parent else { return verify(conn) };
    schema_transaction(conn, |tx| {
        let stem = &table["push_".len()..];
        let foreign_key: Option<String> = read_optional(tx,
            "SELECT \"from\" FROM pragma_foreign_key_list('push_sample')
             WHERE \"table\" = ?1 AND \"to\" = 'id'",
            [&table], |row| row.get(0),
        )?;
        // Only interpolate validated identifiers; the input can be an uploaded backup.
        anyhow::ensure!(table.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'), "invalid table name");
        tx.execute_batch(&format!(
            "DROP INDEX IF EXISTS idx_{table}_token;
             ALTER TABLE {table} RENAME TO push_check;"
        ))?;
        if let Some(key) = foreign_key {
            anyhow::ensure!(key == format!("{stem}_id"), "unexpected heartbeat reference");
            tx.execute_batch(&format!("ALTER TABLE push_sample RENAME COLUMN {key} TO check_id"))?;
        }
        apply_sql(tx,
            "UPDATE setting SET key = 'push_check_id_issued' WHERE key = ?1",
            [issued_key(&table)],
        )?;
        apply_sql(tx,
            "UPDATE setting SET value = 'RustProbe' WHERE key = 'site_name'
             AND lower(trim(value)) = ?1",
            [stem],
        )?;
        if columns_of(tx, "incident")?.contains("status") {
            apply_sql(tx,"UPDATE incident SET status = 'watching' WHERE status = ?1", [format!("{stem}ing")])?;
        }
        verify(tx)
    })
}

/// Iterates over every sealed `enc:v1:*` value stored in settings or credential tables.
pub(super) fn visit_encrypted_credentials(
    conn: &Connection,
    mut on_entry: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    let setting_cols = columns_of(conn, "setting")?;
    if setting_cols.contains("key") && setting_cols.contains("value") {
        for key in ENCRYPTED_SETTINGS {
            if let Some(val) = setting(conn, key)?.filter(|v| v.starts_with(ENC_PREFIX)) {
                on_entry("setting", &val)?;
            }
        }
    }
    const CRED_COLUMNS: [(&str, &[&str]); 7] = [
        ("node", &["token"]),
        ("notify_channel", &["target", "secret"]),
        ("push_check", &["token_enc"]),
        ("status_subscriber", &["target_enc"]),
        ("ddns_rule", &["token_enc"]),
        ("webpush_sub", &["p256dh", "auth"]),
        ("webpush_subscription", &["p256dh", "auth"]),
    ];
    CRED_COLUMNS.into_iter().try_for_each(|(table, cols)| {
        let present = columns_of(conn, table)?;
        cols.iter().filter(|c| present.contains(**c)).try_for_each(|col| {
            let sql = format!("SELECT {col} FROM {table} WHERE {col} GLOB 'enc:v1:*'");
            walk(&mut conn.prepare(&sql)?, [], |row| on_entry(table, row.get_ref(0)?.as_str()?))
        })
    })
}

pub(super) fn check_encrypted_credentials(conn: &Connection, keyring: &Keyring) -> Result<()> {
    visit_encrypted_credentials(conn, |table, sealed| {
        validate!(keyring.open_checked(sealed).is_ok(), "数据库 {table} 中的加密凭据无法验证，请核对数据库密钥")
    })
}

// Startup and restore share the canonical DDL. Restore runs only the table
// groups introduced after the backup version so missing required tables in
// a current database are still detected by validation.
// Each archive has one owner, a cascading reference and a composite
// primary key. References, column order and rowid policy are part of the
// restore contract. The raw ping record is intentionally not an archive.
// Keep the common rowid contract in one place. Non-integer or custom
// primary keys stay explicit and archive ownership is declared separately.
macro_rules! table {
    ($table:ident, $($body:expr),+) => {
        concat!("CREATE TABLE IF NOT EXISTS ", stringify!($table), " (", $($body,)+ ");")
    };
}

macro_rules! owner {
    ($field:ident => $parent:ident) => { owner!($field, "NOT NULL", $parent) };
    ($field:ident, $constraint:literal, $parent:ident) => {
        concat!(stringify!($field), " INTEGER ", $constraint, " REFERENCES ", stringify!($parent), "(id) ON DELETE CASCADE")
    };
}

macro_rules! tables {
    ($($table:ident => $columns:expr),+ $(,)?) => {
        concat!($(table!($table, "id INTEGER PRIMARY KEY, ", $columns),)+)
    };
}

macro_rules! archive {
    ($name:ident, $owner:ident => $parent:ident, $body:expr, $key:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS ", stringify!($name), " (",
            owner!($owner => $parent), ", ",
            $body, ", PRIMARY KEY (", stringify!($owner), ", ", $key, ")) WITHOUT ROWID;"
        )
    };
}

macro_rules! metrics {
    ($table:ident, $prefix:literal, $peaks:expr) => {
        archive!($table, node_id => node, concat!(
            "ts INTEGER NOT NULL, ", $prefix,
            "mem_used INTEGER NOT NULL, swap_used INTEGER NOT NULL, disk_used INTEGER NOT NULL, ",
            "net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL, ", $peaks,
            "disk_read INTEGER NOT NULL DEFAULT 0, disk_write INTEGER NOT NULL DEFAULT 0, ",
            "temp REAL NOT NULL DEFAULT 0, cpu_steal REAL NOT NULL DEFAULT 0"
        ), "ts")
    };
}

// Detail and hourly rows use the same process counters, in different positions.
macro_rules! counters {
    (process) => { "tcp INTEGER NOT NULL, udp INTEGER NOT NULL, procs INTEGER NOT NULL, " };
    (peaks $default:literal) => {
        concat!("net_rx_max INTEGER NOT NULL", $default, ", net_tx_max INTEGER NOT NULL", $default, ", ")
    };
}

macro_rules! connection_pragmas {
    () => { "PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 67108864; PRAGMA cache_size = -4096;" };
}

pub(super) const CONNECTION_PRAGMAS: &str = connection_pragmas!();

// Rebuilds and new databases must agree on the time-first index. Do not
// use IF NOT EXISTS on a temporary rekey table left by a failed migration.
macro_rules! ping_records {
    ($create:literal) => {
        concat!($create,
            " (node_id INTEGER NOT NULL, task_id INTEGER NOT NULL, ",
            "ts INTEGER NOT NULL, latency INTEGER NOT NULL, ",
            "PRIMARY KEY (node_id, ts, task_id)) WITHOUT ROWID;"
        )
    };
}

macro_rules! probe_by_node {
    () => { "CREATE INDEX IF NOT EXISTS idx_ping_node_node ON ping_node(node_id, task_id);" };
}

const CORE: &str = concat!(r#"
PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
"#, connection_pragmas!(), r#"
PRAGMA wal_autocheckpoint = 256; PRAGMA journal_size_limit = 1048576;

"#, table!(setting, "key TEXT PRIMARY KEY, value TEXT NOT NULL"),
tables!(node => r#"
  name TEXT NOT NULL, token TEXT NOT NULL UNIQUE,
  sort INTEGER NOT NULL DEFAULT 0, public INTEGER NOT NULL DEFAULT 1,
  price REAL NOT NULL DEFAULT 0, currency TEXT NOT NULL DEFAULT 'USD',
  billing_cycle TEXT NOT NULL DEFAULT 'monthly', expires_at TEXT,
  remark TEXT NOT NULL DEFAULT '', traffic_limit INTEGER NOT NULL DEFAULT 0,
  traffic_base INTEGER NOT NULL DEFAULT 1024, traffic_mode TEXT NOT NULL DEFAULT 'sum',
  traffic_reset_day INTEGER NOT NULL DEFAULT 1, traffic_reset_time INTEGER NOT NULL DEFAULT 0,
  billing_timezone TEXT NOT NULL DEFAULT '', hostname TEXT NOT NULL DEFAULT '',
  os TEXT NOT NULL DEFAULT '', kernel TEXT NOT NULL DEFAULT '',
  arch TEXT NOT NULL DEFAULT '', virt TEXT NOT NULL DEFAULT '',
  cpu_name TEXT NOT NULL DEFAULT '', cpu_cores INTEGER NOT NULL DEFAULT 0,
  mem_total INTEGER NOT NULL DEFAULT 0, swap_total INTEGER NOT NULL DEFAULT 0,
  disk_total INTEGER NOT NULL DEFAULT 0, agent_version TEXT NOT NULL DEFAULT '',
  ip TEXT NOT NULL DEFAULT '', ipv4 TEXT NOT NULL DEFAULT '',
  ipv6 TEXT NOT NULL DEFAULT '', ip_other TEXT NOT NULL DEFAULT '',
  country TEXT NOT NULL DEFAULT '', country_ip TEXT NOT NULL DEFAULT '',
  country_prev_ip TEXT NOT NULL DEFAULT '', country_prev TEXT NOT NULL DEFAULT '',
  country_pin TEXT NOT NULL DEFAULT '', ip_rir_country TEXT NOT NULL DEFAULT '',
  group_name TEXT NOT NULL DEFAULT '', public_remark TEXT NOT NULL DEFAULT '',
  ipv4_pin TEXT NOT NULL DEFAULT '', ipv6_pin TEXT NOT NULL DEFAULT '',
  last_seen INTEGER NOT NULL DEFAULT 0, notify INTEGER NOT NULL DEFAULT 0,
  down_since INTEGER NOT NULL DEFAULT 0, mute_until INTEGER NOT NULL DEFAULT 0,
  token_hash TEXT NOT NULL DEFAULT '', watch_targets TEXT NOT NULL DEFAULT '',
  probe_extra INTEGER NOT NULL DEFAULT 0, rbl_hits TEXT NOT NULL DEFAULT '',
  rbl_checked_at INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL"#),
table!(traffic, owner!(node_id, "PRIMARY KEY", node), r#",
  boot_id TEXT NOT NULL DEFAULT '', last_rx INTEGER NOT NULL DEFAULT 0, last_tx INTEGER NOT NULL DEFAULT 0,
  total_rx INTEGER NOT NULL DEFAULT 0, total_tx INTEGER NOT NULL DEFAULT 0,
  month_rx INTEGER NOT NULL DEFAULT 0, month_tx INTEGER NOT NULL DEFAULT 0,
  month_start TEXT NOT NULL DEFAULT '', day_rx INTEGER NOT NULL DEFAULT 0,
  day_tx INTEGER NOT NULL DEFAULT 0, day_start TEXT NOT NULL DEFAULT ''"#),
metrics!(metric, "cpu REAL NOT NULL, ",
    concat!(counters!(process), counters!(peaks " DEFAULT 0"), "cpu_max REAL NOT NULL DEFAULT 0, ")
), tables!(ping_task => r#"
  name TEXT NOT NULL, target TEXT NOT NULL,
  interval INTEGER NOT NULL DEFAULT 60, auto_join INTEGER NOT NULL DEFAULT 0,
  sort INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'tcp',
  expect_code INTEGER NOT NULL DEFAULT 0, expect_keyword TEXT NOT NULL DEFAULT '',
  last_cert_days INTEGER, last_status INTEGER, last_jitter INTEGER,
  card_pin INTEGER NOT NULL DEFAULT 0, chain TEXT NOT NULL DEFAULT ''"#),
table!(ping_node, owner!(task_id => ping_task), ", ", owner!(node_id => node), ", PRIMARY KEY (task_id, node_id)"),
probe_by_node!(), ping_records!("CREATE TABLE IF NOT EXISTS ping_record"));

const HOURLY: &str = concat!(
    metrics!(metric_hour, "minutes INTEGER NOT NULL, cpu REAL NOT NULL, cpu_max REAL NOT NULL, ",
        concat!(counters!(peaks ""), counters!(process))),
    archive!(ping_hour, node_id => node, concat!(
        owner!(task_id => ping_task),
        ", ts INTEGER NOT NULL, answered INTEGER NOT NULL, lost INTEGER NOT NULL,
        latency INTEGER, lo INTEGER, hi INTEGER"), "ts, task_id")
);

const SESSIONS: &str = table!(session, r#"
  token_hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL,
  user_id INTEGER NOT NULL DEFAULT 0, username TEXT NOT NULL DEFAULT '',
  role TEXT NOT NULL DEFAULT 'admin', allowed_groups TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT '', source_id TEXT NOT NULL DEFAULT ''"#);

const CHANNELS: &str = tables!(
    notify_channel => r#"
        name TEXT NOT NULL, kind TEXT NOT NULL, target TEXT NOT NULL,
        secret TEXT NOT NULL DEFAULT '', groups TEXT NOT NULL DEFAULT '',
        events TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL"#,
    passkey => r#"
        name TEXT NOT NULL, cred_id TEXT NOT NULL UNIQUE,
        alg INTEGER NOT NULL, public_key BLOB NOT NULL, sign_count INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL, last_used INTEGER NOT NULL DEFAULT 0"#,
);

const PUBLISHING: &str = tables!(
    alert_log => r#"
        created_at INTEGER NOT NULL, event TEXT NOT NULL,
        node_name TEXT NOT NULL DEFAULT '', channel_id INTEGER NOT NULL DEFAULT 0,
        channel_name TEXT NOT NULL DEFAULT '', channel_kind TEXT NOT NULL DEFAULT '',
        title TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'ok', http_code INTEGER NOT NULL DEFAULT 0,
        error_msg TEXT NOT NULL DEFAULT '', route_tag TEXT NOT NULL DEFAULT ''"#,
    status_page => r#"
        slug TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
        subtitle TEXT NOT NULL DEFAULT '', logo_url TEXT NOT NULL DEFAULT '',
        groups TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
        show_hardware INTEGER NOT NULL DEFAULT 0, show_matrix INTEGER NOT NULL DEFAULT 1,
        custom_domain TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL"#,
    incident => r#"
        title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
        severity TEXT NOT NULL DEFAULT 'warning', status TEXT NOT NULL DEFAULT 'investigating',
        page_slug TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, resolved_at INTEGER NOT NULL DEFAULT 0"#,
    api_key => r#"
        name TEXT NOT NULL, prefix TEXT NOT NULL,
        key_hash TEXT NOT NULL UNIQUE, scopes TEXT NOT NULL DEFAULT 'read',
        created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL DEFAULT 0"#,
);

const INTEGRATIONS: &str = concat!(
    archive!(metric_chunk, node_id => node,
        "hour_ts INTEGER NOT NULL, samples INTEGER NOT NULL, data BLOB NOT NULL", "hour_ts"),
    tables!(
    domain_watch => r#"
        name TEXT NOT NULL, domain TEXT NOT NULL,
        port INTEGER NOT NULL DEFAULT 443, expect_dns TEXT NOT NULL DEFAULT '',
        interval_secs INTEGER NOT NULL DEFAULT 3600, domain_days INTEGER, cert_days INTEGER,
        chain_ok INTEGER, dns_ok INTEGER, resolved_ips TEXT NOT NULL DEFAULT '',
        last_error TEXT NOT NULL DEFAULT '', last_check_at INTEGER NOT NULL DEFAULT 0,
        alert_days INTEGER NOT NULL DEFAULT 14, created_at INTEGER NOT NULL"#,
    push_check => r#"
        name TEXT NOT NULL, token_enc TEXT NOT NULL,
        token_hash TEXT NOT NULL UNIQUE, group_name TEXT NOT NULL DEFAULT '',
        interval_secs INTEGER NOT NULL DEFAULT 300, grace_secs INTEGER NOT NULL DEFAULT 60,
        last_push_at INTEGER NOT NULL DEFAULT 0, last_status TEXT NOT NULL DEFAULT 'pending',
        last_ping_ms INTEGER, last_msg TEXT NOT NULL DEFAULT '', down_since INTEGER NOT NULL DEFAULT 0,
        notify INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL,
        public INTEGER NOT NULL DEFAULT 0, node_id INTEGER, chain TEXT NOT NULL DEFAULT '',
        fail_streak INTEGER NOT NULL DEFAULT 0, alert_after INTEGER NOT NULL DEFAULT 3"#,
));

const SAMPLES: &str = archive!(push_sample, check_id => push_check,
    "ts INTEGER NOT NULL, ok INTEGER NOT NULL, ping_ms INTEGER, msg TEXT NOT NULL DEFAULT ''", "ts");

const SUBSCRIPTIONS: &str = tables!(
    panel_user => r#"
        username TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL,
        role TEXT NOT NULL DEFAULT 'viewer', allowed_groups TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL, last_login_at INTEGER NOT NULL DEFAULT 0"#,
    status_subscriber => r#"
        page_slug TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'webhook',
        target_enc TEXT NOT NULL, target_mask TEXT NOT NULL,
        source_hash TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL"#,
    ddns_rule => concat!(owner!(node_id => node), r#",
        provider TEXT NOT NULL DEFAULT 'cloudflare', zone_id TEXT NOT NULL DEFAULT '',
        record_name TEXT NOT NULL, token_enc TEXT NOT NULL, ip_mode TEXT NOT NULL DEFAULT 'ipv4',
        last_ip TEXT NOT NULL DEFAULT '', last_sync_at INTEGER NOT NULL DEFAULT 0,
        last_error TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL"#),
    webpush_sub => r#"
        scope TEXT NOT NULL DEFAULT 'admin', endpoint TEXT NOT NULL UNIQUE,
        p256dh TEXT NOT NULL, auth TEXT NOT NULL, created_at INTEGER NOT NULL"#,
);

const WEB_PUSH: &str = tables!(
    webpush_subscription => r#"
        scope TEXT NOT NULL, endpoint TEXT NOT NULL,
        p256dh TEXT NOT NULL, auth TEXT NOT NULL, admin_session TEXT NOT NULL DEFAULT '',
        source_hash TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, UNIQUE(scope, endpoint)"#,
);

const EVENTS: &str = archive!(agent_event, node_id => node,
    "kind TEXT NOT NULL, event_key TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', received_at INTEGER NOT NULL",
    "kind, event_key");

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    let stages = [
        CORE, HOURLY, SESSIONS, CHANNELS, PUBLISHING, INTEGRATIONS,
        SAMPLES, SUBSCRIPTIONS, WEB_PUSH, EVENTS,
    ];
    stages.into_iter().try_for_each(|sql| conn.execute_batch(sql).map_err(Into::into))
}

fn seal_existing(value: &str, keyring: &Keyring) -> Result<Option<String>> {
    (!value.is_empty() && !value.starts_with(ENC_PREFIX)).then(|| keyring.seal(value)).transpose()
}

fn seal_settings(conn: &Connection, keyring: &Keyring, keys: &[&str]) -> Result<()> {
    keys.iter().try_for_each(|&name| {
        let Some(current) = setting(conn, name)? else { return Ok(()) };
        seal_existing(&current, keyring)?.map_or(Ok(()), |value| put_setting(conn, name, &value))
    })
}

// A migration owns one schema snapshot per touched table. Update only
// after successful DDL, including the v1 rename before v18 adds token_hash.
struct Changes<'a> {
    conn: &'a Connection,
    columns: HashMap<&'static str, HashSet<String>>,
}

impl Changes<'_> {
    fn add(&mut self, table: &'static str, fields: &[(&str, &str)]) -> Result<()> {
        self.append(table, fields, false)
    }

    fn append(&mut self, table: &'static str, fields: &[(&str, &str)], optional: bool) -> Result<()> {
        let columns = match self.columns.entry(table) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => {
                let query = "SELECT lower(name) FROM pragma_table_info(?1)";
                let names: HashSet<String> = read_rows(self.conn, query, [table], |row| row.get(0))?;
                if optional && names.is_empty() {
                    return Ok(());
                }
                slot.insert(names)
            }
        };
        for &(name, spec) in fields {
            if !columns.contains(name) {
                self.conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {name} {spec}"), [])?;
                columns.insert(name.to_owned());
            }
        }
        Ok(())
    }

    fn upgrade_initial_layout(&mut self) -> Result<()> {
        let legacy = self.columns.get_mut("node").filter(|cols| cols.contains("token_hash") && !cols.contains("token"));
        if let Some(columns) = legacy {
            self.conn.execute_batch("ALTER TABLE node RENAME COLUMN token_hash TO token")?;
            columns.remove("token_hash");
            columns.insert("token".to_owned());
            info!("renamed legacy node.token_hash column to node.token");
        }
        let conn = self.conn;
        if schema_contains(conn, "ping_record", "(node_id, task_id, ts)")? {
            conn.execute_batch(concat!(
                ping_records!("CREATE TABLE ping_record_rekeyed"),
                "INSERT INTO ping_record_rekeyed (node_id, task_id, ts, latency)
                    SELECT node_id, task_id, ts, latency FROM ping_record;
                 DROP TABLE ping_record;
                 ALTER TABLE ping_record_rekeyed RENAME TO ping_record;"
            ))?;
            info!("rekeyed ping_record for (node_id, ts, task_id) range scans");
        }
        Ok(())
    }
}

fn step_v18(conn: &Connection, keyring: &Keyring) -> Result<()> {
    conn.execute_batch(PUBLISHING)?;

    // Materialize each source before updating the same table. Do not read
    // through the active UPDATE cursor or re-seal already migrated values.
    let triples = |sql| read_rows::<_, Vec<_>>(conn, sql, [], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    });
    let mut store_node = conn.prepare_cached("UPDATE node SET token = ?2, token_hash = ?3 WHERE id = ?1")?;
    for (id, stored, hash) in triples("SELECT id, token, token_hash FROM node")? {
        let plain = keyring.open(&stored);
        if !plain.is_empty() {
            let digest = sha256_hex(&plain);
            let needs_seal = !stored.starts_with(ENC_PREFIX);
            if needs_seal || hash != digest {
                let token = if needs_seal { keyring.seal(&plain)? } else { stored };
                store_node.execute((id, token, digest))?;
            }
        }
    }
    seal_settings(conn, keyring, &ENCRYPTED_SETTINGS)?;
    let mut store_channel = conn.prepare_cached(
        "UPDATE notify_channel SET target = ?2, secret = ?3 WHERE id = ?1",
    )?;
    for (id, target, secret) in triples("SELECT id, target, secret FROM notify_channel")? {
        let a = seal_existing(&target, keyring)?;
        let b = seal_existing(&secret, keyring)?;
        if a.is_some() || b.is_some() {
            store_channel.execute(params![id, a.unwrap_or(target), b.unwrap_or(secret)])?;
        }
    }
    Ok(())
}

/// Applies every pending schema step atomically inside one transaction and stamps `SCHEMA_VERSION`.
pub(super) fn migrate(conn: &Connection, from_ver: i64, keyring: &Keyring) -> Result<()> {
    schema_transaction(conn, |tx| {
        apply_steps(tx, from_ver, keyring)?;
        tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}")).map_err(Into::into)
    })
}

fn apply_steps(tx: &Connection, from_ver: i64, keyring: &Keyring) -> Result<()> {
    let mut changes = Changes { conn: tx, columns: HashMap::new() };

    for version in (1..=SCHEMA_VERSION).filter(|&v| v > from_ver) {
        match version {
            1 => {
                changes.add("traffic", &[("day_rx", ZERO), ("day_tx", ZERO), ("day_start", EMPTY)])?;
                changes.add("node", &[("ipv4", EMPTY), ("ipv6", EMPTY), ("last_seen", ZERO)])?;
                changes.upgrade_initial_layout()?;
            }
            2 if schema_contains(tx, "metric", "load1")? => {
                tx.execute("ALTER TABLE metric DROP COLUMN load1", [])?;
            }
            3 => changes.add("node", &[("country", EMPTY)])?,
            4 => changes.add("node", &[("notify", ZERO), ("down_since", ZERO)])?,
            5 => {
                changes.add("node", &[
                    ("country_ip", EMPTY), ("country_pin", EMPTY),
                    ("ipv4_pin", EMPTY), ("ipv6_pin", EMPTY),
                ])?;
                tx.execute("UPDATE node SET country_ip = ip WHERE country != ''", [])?;
            }
            6 => changes.add("ping_task", &[("auto_join", ZERO)])?,
            7 => changes.add("node", &[("group_name", EMPTY)])?,
            8 => changes.add("node", &[("country_prev_ip", EMPTY), ("country_prev", EMPTY)])?,
            9 => changes.add("ping_task", &[("sort", ZERO)])?,
            10 => changes.add("metric", &[("net_rx_max", ZERO), ("net_tx_max", ZERO)])?,
            11 => {
                changes.add("metric", &[("cpu_max", REAL_ZERO)])?;
                tx.execute_batch(HOURLY)?;
            }
            12 => changes.add("node", &[("public_remark", EMPTY)])?,
            13 => changes.add("node", &[("ip_other", EMPTY)])?,
            14 => changes.add("node", &[("traffic_reset_time", ZERO), ("billing_timezone", EMPTY)])?,
            15 => changes.add("node", &[("traffic_base", "INTEGER NOT NULL DEFAULT 1024")])?,
            16 => {
                for table in ["metric", "metric_hour"] {
                    changes.add(table, &[
                        ("disk_read", ZERO), ("disk_write", ZERO),
                        ("temp", REAL_ZERO), ("cpu_steal", REAL_ZERO),
                    ])?;
                }
                changes.add("ping_task", &[
                    ("kind", "TEXT NOT NULL DEFAULT 'tcp'"),
                    ("expect_code", ZERO), ("expect_keyword", EMPTY),
                    ("last_cert_days", "INTEGER"), ("last_status", "INTEGER"),
                ])?;
                tx.execute_batch(probe_by_node!())?;
            }
            17 => {
                changes.add("node", &[("mute_until", ZERO)])?;
                changes.add("ping_task", &[("last_jitter", "INTEGER")])?;
                tx.execute_batch(CHANNELS)?;
            }
            18 => {
                changes.add("node", &[("token_hash", EMPTY), ("watch_targets", EMPTY), ("probe_extra", ZERO)])?;
                step_v18(tx, keyring)?;
            }
            19 => {
                changes.add("node", &[("rbl_hits", EMPTY), ("rbl_checked_at", ZERO)])?;
                changes.add("session", &[
                    ("user_id", ZERO), ("username", EMPTY),
                    ("role", "TEXT NOT NULL DEFAULT 'admin'"), ("allowed_groups", EMPTY),
                ])?;
                changes.add("status_page", &[("custom_domain", EMPTY)])?;
                tx.execute_batch(INTEGRATIONS)?;
                tx.execute_batch(SUBSCRIPTIONS)?;
                seal_settings(tx, keyring, &ENCRYPTED_SETTINGS)?;
            }
            20 => {
                tx.execute_batch(WEB_PUSH)?;
                tx.execute_batch(
                    "INSERT OR IGNORE INTO webpush_subscription(id, scope, endpoint, p256dh, auth, created_at)
                     SELECT id, 'status:' || scope, endpoint, p256dh, auth, created_at
                     FROM webpush_sub WHERE scope <> 'admin'
                       AND NOT EXISTS (SELECT 1 FROM setting WHERE key = 'webpush_scope_migrated');
                     DELETE FROM webpush_sub WHERE scope = 'admin';",
                )?;
                put_setting(tx, "webpush_scope_migrated", "1")?;
                changes.add("session", &[("source", EMPTY), ("source_id", EMPTY)])?;
                tx.execute("DELETE FROM session WHERE source = ''", [])?;
                if setting(tx, "register_key_hash")?.is_none() && setting(tx, "register_key")?.is_some() {
                    put_setting(tx, "register_key", "")?;
                    put_setting(tx, "register_until", "0")?;
                }
            }
            21 => tx.execute_batch(EVENTS)?,
            22 => seal_settings(tx, keyring, &["github_client_secret"])?,
            23 => {
                let source = &[("source_hash", EMPTY)];
                changes.add("status_subscriber", source)?;
                changes.append("webpush_subscription", source, true)?;
            }
            24 => {
                changes.append("ping_task", &[("card_pin", ZERO), ("chain", EMPTY)], true)?;
                changes.append("push_check", &[
                    ("public", ZERO), ("node_id", "INTEGER"), ("chain", EMPTY),
                    ("fail_streak", ZERO), ("alert_after", "INTEGER NOT NULL DEFAULT 3"),
                ], true)?;
                tx.execute_batch(SAMPLES)?;
            }
            25 => changes.append("node", &[("ip_rir_country", EMPTY)], true)?,
            27 => changes.append("alert_log", &[("route_tag", EMPTY)], true)?,
            _ => {} // No column changes for v2 without load1, or for v26.
        }
    }

    for (table, column, index) in [
        ("node", "token_hash", "idx_node_token_hash"),
        ("status_page", "custom_domain", "idx_status_page_domain"),
        ("push_check", "token_hash", "idx_push_check_token"),
        ("status_subscriber", "source_hash", "idx_status_subscriber_source"),
        ("webpush_subscription", "source_hash", "idx_webpush_subscription_source"),
    ] {
        if columns_of(tx, table)?.contains(column) {
            tx.execute(&format!("CREATE INDEX IF NOT EXISTS {index} ON {table}({column})"), [])?;
        }
    }

    Ok(())
}

scenarios! {
    shared {
        use crate::db::{schema_version, PushCheckInput};

        fn legacy(file: &std::path::Path) -> Result<Connection> {
            let connection = Connection::open(file)?;
            connection.execute_batch(include_str!("../testdata/schema-v1.0.0.sql"))?;
            Ok(connection)
        }
    }

    @check {
        exhausted_ids_never_wrap_or_reset_the_watermark {
            let mut conn = Connection::open_in_memory()?;
            initialize(&conn)?;
            preserve_ids(&conn, "node", Some(i64::MAX))?;
            let tx = conn.transaction()?;
            assert!(next_id(&tx, "node").is_err());
            assert_eq!(issued(&tx, "node")?, i64::MAX);
            tx.rollback()?;
            preserve_ids(&conn, "node", Some(1))?;
            assert_eq!(issued(&conn, "node")?, i64::MAX);
        }
    }

    @check(dir = crate::scratch::TempDir::new("alert-upgrade")) {
        upgrade_keeps_legacy_logs_unbound_and_new_routes_across_reopen {
            let file = dir.0.join("v26.db");
            let path = file.to_str().expect("fixture path");
            {
                let db = Db::open(path)?;
                db.conn().execute_batch("
                    ALTER TABLE alert_log DROP COLUMN route_tag;
                    INSERT INTO alert_log(created_at,event,message) VALUES (1,'offline','original');
                    PRAGMA user_version = 26;
                ")?;
            }
            let tag = {
                let db = Db::open(path)?;
                let old = db.alert_log(1)?.unwrap();
                assert_eq!(old.message, "original");
                assert!(old.route_tag.is_empty());
                let tag = db.alert_route_tag(1, &["webhook", "fixture"], &[]);
                db.conn().execute("INSERT INTO alert_log(created_at,event,route_tag)
                    VALUES (2,'offline',?1)", [&tag])?;
                tag
            };
            let db = Db::open(path)?;
            assert_eq!(db.alert_log(2)?.unwrap().route_tag, tag);
            assert_eq!(db.alert_route_tag(1, &["webhook", "fixture"], &[]), tag);
            assert_eq!(serde_json::to_value(db.alert_log(1)?)?["route_recorded"], false);
        }
    }

    @check(dir = crate::scratch::TempDir::new("push-upgrade")) {
        heartbeat_rename_preserves_tokens_samples_and_deleted_ids {
            let file = dir.0.join("pre-v26.db");
            let path = file.to_str().expect("fixture path");
            let input = PushCheckInput { name: "daily".into(), ..PushCheckInput::default() };
            let (id, later, token) = {
                let db = Db::open(path)?;
                let (id, token) = db.create_push_check(&input)?;
                let later = db.create_push_check(&input)?.0;
                assert!(db.delete_push_check(later)?);
                (id, later, token)
            };
            {
                let conn = Connection::open(path)?;
                conn.execute("INSERT INTO push_sample (check_id, ts, ok) VALUES (?1, 123, 1)", [id])?;
                conn.execute_batch(
                    "DROP INDEX idx_push_check_token;
                 ALTER TABLE push_check RENAME TO push_watch;
                 ALTER TABLE push_sample RENAME COLUMN check_id TO watch_id;
                 UPDATE setting SET key='push_watch_id_issued' WHERE key='push_check_id_issued';
                 PRAGMA user_version = 25;"
                )?;
                let rejected = prepare_credentials(&conn, 25, |_| -> Result<()> { anyhow::bail!("wrong key") });
                assert!(rejected.is_err());
                assert!(columns_of(&conn, "push_sample")?.contains("watch_id"));
            }

            let db = Db::open(path)?;
            assert_eq!(db.push_check(id, true)?.unwrap().token, token);
            assert_eq!(db.create_push_check(&input)?.0, later + 1);
            let read = || db.conn().query_row("SELECT count(*) FROM push_sample WHERE check_id = ?1", [id], |r| r.get::<_, i64>(0));
            assert_eq!(read()?, 1);
            assert!(db.delete_push_check(id)?);
            assert_eq!(read()?, 0);
        }
    }

    @check(dir = crate::scratch::TempDir::new("schema-rollback")) {
        interrupted_v1_upgrade_preserves_schema_and_node_data {
            let path = dir.0.join("legacy.db");
            let db = legacy(&path)?;
            db.execute_batch(
                "INSERT INTO node (name, token, country, created_at) VALUES ('legacy', 'test-token', 'US', 1);
             PRAGMA user_version = 3;
             CREATE TRIGGER stop_upgrade BEFORE UPDATE ON node
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
            )?;
            let snapshot = |conn: &Connection| -> Result<_> {
                let version = schema_version(conn)?;
                let token: String = scalar(conn, "SELECT token FROM node WHERE name='legacy'", [])?;
                Ok((version, columns_of(conn, "node")?, token))
            };
            let original = snapshot(&db)?;
            drop(db);
            assert!(Db::open(path.to_str().expect("fixture path")).is_err());
            let restored = Connection::open(&path)?;
            assert_eq!(snapshot(&restored)?, original);
            restored.execute_batch("DROP TRIGGER stop_upgrade")?;
            drop(restored);
            Db::open(path.to_str().expect("fixture path"))?;
        }
    }

    @check(dir = crate::scratch::TempDir::new("schema-upgrade")) {
        upgraded_v1_database_matches_fresh_schema_and_is_idempotent {
            let path = dir.0.join("v1.db");
            let path_str = path.to_str().expect("fixture path");
            legacy(&path)?;

            let upgraded = Db::open(path_str)?;
            let fresh = Db::memory();

            let upgraded_conn = upgraded.conn();
            let fresh_conn = fresh.conn();
            let ver = schema_version(&upgraded_conn)?;
            assert_eq!(ver, SCHEMA_VERSION);

            for table in managed_tables() {
                assert_eq!(
                    columns_of(&upgraded_conn, table)?,
                    columns_of(&fresh_conn, table)?,
                    "column mismatch on {table}"
                );
            }
            drop(upgraded_conn);
            drop(upgraded);

            // Downgrading user_version and reopening must remain idempotent.
            Connection::open(&path)?.execute_batch("PRAGMA user_version = 0")?;
            let reopened = Db::open(path_str)?;
            assert_eq!(reopened.nodes().unwrap().len(), 0);
        }
    }

    @check(dir = crate::scratch::TempDir::new("ping-rekey")) {
        ping_record_rekey_allows_index_seek_without_temp_sorter {
            let path = dir.0.join("legacy.db");
            legacy(&path)?.execute("INSERT INTO ping_record VALUES (1, 2, 1000, 15)", [])?;

            let db = Db::open(path.to_str().expect("fixture path"))?;
            let connection = db.conn();
            let explain = format!("EXPLAIN QUERY PLAN {}", crate::db::PING_ROWS);
            let plan: Vec<String> = read_rows(&connection, &explain, [1i64, 0, 60], |row| row.get(3))?;
            let joined = plan.join(" | ");
            assert!(!joined.contains("USE TEMP B-TREE"), "query plan should avoid temp sort: {joined}");
            let query = "SELECT latency FROM ping_record WHERE node_id=1 AND task_id=2 AND ts=1000";
            let latency: i64 = scalar(&connection, query, [])?;
            assert_eq!(latency, 15);
        }
    }
}
