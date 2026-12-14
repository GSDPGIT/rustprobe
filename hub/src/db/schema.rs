//! SQLite DDL, incremental schema migrations (v1..v26), credential encryption audit, and monotonic ID issuance.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use tracing::info;

use crate::crypto::{Keyring, ENC_PREFIX};

/// Current SQLite `PRAGMA user_version` stamped by this Hub build.
pub(super) const SCHEMA_VERSION: i64 = 26;

/// Settings keys sealed with AEAD at rest and hydrated into memory on load.
pub const ENCRYPTED_SETTINGS: [&str; 12] = [
    "github_client_secret", "totp_secret", "register_key", "oidc_client_secret",
    "notify_telegram_token", "notify_webhook_url", "notify_webhook_headers", "vapid_private_key",
    "backup_s3_secret_key", "backup_webdav_password", "backup_telegram_token", "backup_passphrase",
];

/// Minimum set required before migration of a v1 backup.
pub(super) const V1_TABLES: [&str; 8] = [
    "setting", "node", "traffic", "metric", "ping_task", "ping_node", "ping_record", "session",
];

pub(super) fn managed_tables() -> impl Iterator<Item = &'static str> {
    V1_TABLES.into_iter().chain(ADDED_TABLES)
}

/// Tables introduced after v1.0.0 so legacy backups missing them remain restorable.
const ADDED_TABLES: [&str; 18] = [
    "metric_hour", "ping_hour", "notify_channel", "passkey", "alert_log", "status_page",
    "incident", "api_key", "metric_chunk", "domain_watch", "push_check", "push_sample",
    "panel_user", "status_subscriber", "ddns_rule", "webpush_sub", "webpush_subscription",
    "agent_event",
];

/// Tables whose primary keys are allocated monotonically via `next_id` so deleted IDs are never reused.
pub(crate) const ID_TABLES: [&str; 14] = [
    "node", "ping_task", "notify_channel", "passkey", "status_page", "incident", "api_key",
    "domain_watch", "push_check", "panel_user", "status_subscriber", "ddns_rule",
    "webpush_sub", "webpush_subscription",
];

pub(super) fn is_encrypted_setting(key: &str) -> bool {
    ENCRYPTED_SETTINGS.contains(&key)
}

pub(super) fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

pub(super) fn setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

pub(super) fn put_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO setting (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(super) fn issued(conn: &Connection, table: &str) -> Result<i64> {
    Ok(conn.query_row(
        &format!(
            "SELECT MAX(COALESCE((SELECT CAST(value AS INTEGER) FROM setting WHERE key = ?1), 0),
                        COALESCE((SELECT MAX(id) FROM {table}), 0))"
        ),
        [format!("{table}_id_issued")],
        |r| r.get(0),
    )?)
}

pub(super) fn next_id(tx: &rusqlite::Transaction<'_>, table: &str) -> Result<i64> {
    let id = issued(tx, table)? + 1;
    put_setting(tx, &format!("{table}_id_issued"), &id.to_string())?;
    Ok(id)
}

pub(super) fn columns_of(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn add_column(conn: &Connection, table: &str, column_def: &str) -> Result<()> {
    match conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column_def}"), []) {
        Ok(_) => Ok(()),
        Err(err) if err.to_string().contains("duplicate column name") => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn add_columns(conn: &Connection, table: &str, defs: &[&str]) -> Result<()> {
    for def in defs {
        add_column(conn, table, def)?;
    }
    Ok(())
}

fn schema_contains(conn: &Connection, table: &str, fragment: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1 AND sql LIKE ?2",
        params![table, format!("%{fragment}%")],
        |r| r.get::<_, i64>(0),
    )? > 0)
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
    let parent: Option<String> = conn.query_row(
        "SELECT s.name FROM sqlite_schema s
         WHERE s.type = 'table' AND s.name GLOB 'push_*' AND s.name != 'push_check'
         AND s.name NOT GLOB '*[^a-z_]*'
         AND (SELECT count(*) FROM pragma_table_info(s.name)
              WHERE name IN ('token_enc','token_hash','last_push_at','interval_secs')) = 4",
        [],
        |row| row.get(0),
    ).optional()?;
    let Some(table) = parent else { return verify(conn) };
    let tx = conn.unchecked_transaction()?;
    let stem = &table["push_".len()..];
    let foreign_key: Option<String> = tx.query_row(
        "SELECT \"from\" FROM pragma_foreign_key_list('push_sample')
         WHERE \"table\" = ?1 AND \"to\" = 'id'",
        [&table], |row| row.get(0),
    ).optional()?;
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
    tx.execute(
        "UPDATE setting SET key = 'push_check_id_issued' WHERE key = ?1",
        [format!("{table}_id_issued")],
    )?;
    tx.execute(
        "UPDATE setting SET value = 'RustProbe' WHERE key = 'site_name'
         AND lower(trim(value)) IN (?1, 'aurora ' || ?1)",
        [stem],
    )?;
    if columns_of(&tx, "incident")?.contains("status") {
        tx.execute("UPDATE incident SET status = 'watching' WHERE status = ?1", [format!("{stem}ing")])?;
    }
    let result = verify(&tx)?;
    tx.commit()?;
    Ok(result)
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
    for (table, cols) in CRED_COLUMNS {
        let present = columns_of(conn, table)?;
        for col in cols.iter().filter(|c| present.contains(**c)) {
            let mut stmt = conn.prepare(&format!("SELECT {col} FROM {table} WHERE {col} GLOB 'enc:v1:*'"))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                on_entry(table, row.get_ref(0)?.as_str()?)?;
            }
        }
    }
    Ok(())
}

pub(super) fn check_encrypted_credentials(conn: &Connection, keyring: &Keyring) -> Result<()> {
    visit_encrypted_credentials(conn, |table, sealed| {
        if keyring.open_checked(sealed).is_err() {
            return Err(anyhow::Error::msg(crate::Shown(format!(
                "数据库 {table} 中的加密凭据无法验证，请核对数据库密钥"
            ))));
        }
        Ok(())
    })
}

pub(super) const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 67108864;
PRAGMA cache_size = -4096; PRAGMA wal_autocheckpoint = 256; PRAGMA journal_size_limit = 1048576;

CREATE TABLE IF NOT EXISTS setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS node (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, token TEXT NOT NULL UNIQUE,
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
  rbl_checked_at INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS traffic (
  node_id INTEGER PRIMARY KEY REFERENCES node(id) ON DELETE CASCADE,
  boot_id TEXT NOT NULL DEFAULT '', last_rx INTEGER NOT NULL DEFAULT 0, last_tx INTEGER NOT NULL DEFAULT 0,
  total_rx INTEGER NOT NULL DEFAULT 0, total_tx INTEGER NOT NULL DEFAULT 0,
  month_rx INTEGER NOT NULL DEFAULT 0, month_tx INTEGER NOT NULL DEFAULT 0,
  month_start TEXT NOT NULL DEFAULT '', day_rx INTEGER NOT NULL DEFAULT 0,
  day_tx INTEGER NOT NULL DEFAULT 0, day_start TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS metric (
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  ts INTEGER NOT NULL, cpu REAL NOT NULL, mem_used INTEGER NOT NULL, swap_used INTEGER NOT NULL,
  disk_used INTEGER NOT NULL, net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL,
  tcp INTEGER NOT NULL, udp INTEGER NOT NULL, procs INTEGER NOT NULL,
  net_rx_max INTEGER NOT NULL DEFAULT 0, net_tx_max INTEGER NOT NULL DEFAULT 0,
  cpu_max REAL NOT NULL DEFAULT 0, disk_read INTEGER NOT NULL DEFAULT 0,
  disk_write INTEGER NOT NULL DEFAULT 0, temp REAL NOT NULL DEFAULT 0,
  cpu_steal REAL NOT NULL DEFAULT 0, PRIMARY KEY (node_id, ts)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS ping_task (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, target TEXT NOT NULL,
  interval INTEGER NOT NULL DEFAULT 60, auto_join INTEGER NOT NULL DEFAULT 0,
  sort INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'tcp',
  expect_code INTEGER NOT NULL DEFAULT 0, expect_keyword TEXT NOT NULL DEFAULT '',
  last_cert_days INTEGER, last_status INTEGER, last_jitter INTEGER,
  card_pin INTEGER NOT NULL DEFAULT 0, chain TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS ping_node (
  task_id INTEGER NOT NULL REFERENCES ping_task(id) ON DELETE CASCADE,
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  PRIMARY KEY (task_id, node_id)
);
CREATE INDEX IF NOT EXISTS idx_ping_node_node ON ping_node(node_id, task_id);

CREATE TABLE IF NOT EXISTS ping_record (
  node_id INTEGER NOT NULL, task_id INTEGER NOT NULL, ts INTEGER NOT NULL,
  latency INTEGER NOT NULL, PRIMARY KEY (node_id, ts, task_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metric_hour (
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  ts INTEGER NOT NULL, minutes INTEGER NOT NULL, cpu REAL NOT NULL, cpu_max REAL NOT NULL,
  mem_used INTEGER NOT NULL, swap_used INTEGER NOT NULL, disk_used INTEGER NOT NULL,
  net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL, net_rx_max INTEGER NOT NULL,
  net_tx_max INTEGER NOT NULL, tcp INTEGER NOT NULL, udp INTEGER NOT NULL, procs INTEGER NOT NULL,
  disk_read INTEGER NOT NULL DEFAULT 0, disk_write INTEGER NOT NULL DEFAULT 0,
  temp REAL NOT NULL DEFAULT 0, cpu_steal REAL NOT NULL DEFAULT 0, PRIMARY KEY (node_id, ts)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS ping_hour (
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  task_id INTEGER NOT NULL REFERENCES ping_task(id) ON DELETE CASCADE,
  ts INTEGER NOT NULL, answered INTEGER NOT NULL, lost INTEGER NOT NULL,
  latency INTEGER, lo INTEGER, hi INTEGER, PRIMARY KEY (node_id, ts, task_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS session (
  token_hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL,
  user_id INTEGER NOT NULL DEFAULT 0, username TEXT NOT NULL DEFAULT '',
  role TEXT NOT NULL DEFAULT 'admin', allowed_groups TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT '', source_id TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS notify_channel (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, target TEXT NOT NULL,
  secret TEXT NOT NULL DEFAULT '', groups TEXT NOT NULL DEFAULT '',
  events TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS passkey (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, cred_id TEXT NOT NULL UNIQUE,
  alg INTEGER NOT NULL, public_key BLOB NOT NULL, sign_count INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL, last_used INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS alert_log (
  id INTEGER PRIMARY KEY, created_at INTEGER NOT NULL, event TEXT NOT NULL,
  node_name TEXT NOT NULL DEFAULT '', channel_id INTEGER NOT NULL DEFAULT 0,
  channel_name TEXT NOT NULL DEFAULT '', channel_kind TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'ok', http_code INTEGER NOT NULL DEFAULT 0,
  error_msg TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS status_page (
  id INTEGER PRIMARY KEY, slug TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
  subtitle TEXT NOT NULL DEFAULT '', logo_url TEXT NOT NULL DEFAULT '',
  groups TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
  show_hardware INTEGER NOT NULL DEFAULT 0, show_matrix INTEGER NOT NULL DEFAULT 1,
  custom_domain TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS incident (
  id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
  severity TEXT NOT NULL DEFAULT 'warning', status TEXT NOT NULL DEFAULT 'investigating',
  page_slug TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, resolved_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS api_key (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, prefix TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE, scopes TEXT NOT NULL DEFAULT 'read',
  created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS metric_chunk (
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  hour_ts INTEGER NOT NULL, samples INTEGER NOT NULL, data BLOB NOT NULL,
  PRIMARY KEY (node_id, hour_ts)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS domain_watch (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, domain TEXT NOT NULL,
  port INTEGER NOT NULL DEFAULT 443, expect_dns TEXT NOT NULL DEFAULT '',
  interval_secs INTEGER NOT NULL DEFAULT 3600, domain_days INTEGER, cert_days INTEGER,
  chain_ok INTEGER, dns_ok INTEGER, resolved_ips TEXT NOT NULL DEFAULT '',
  last_error TEXT NOT NULL DEFAULT '', last_check_at INTEGER NOT NULL DEFAULT 0,
  alert_days INTEGER NOT NULL DEFAULT 14, created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS push_check (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_enc TEXT NOT NULL,
  token_hash TEXT NOT NULL UNIQUE, group_name TEXT NOT NULL DEFAULT '',
  interval_secs INTEGER NOT NULL DEFAULT 300, grace_secs INTEGER NOT NULL DEFAULT 60,
  last_push_at INTEGER NOT NULL DEFAULT 0, last_status TEXT NOT NULL DEFAULT 'pending',
  last_ping_ms INTEGER, last_msg TEXT NOT NULL DEFAULT '', down_since INTEGER NOT NULL DEFAULT 0,
  notify INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL,
  public INTEGER NOT NULL DEFAULT 0, node_id INTEGER, chain TEXT NOT NULL DEFAULT '',
  fail_streak INTEGER NOT NULL DEFAULT 0, alert_after INTEGER NOT NULL DEFAULT 3
);

CREATE TABLE IF NOT EXISTS push_sample (
  check_id INTEGER NOT NULL REFERENCES push_check(id) ON DELETE CASCADE,
  ts INTEGER NOT NULL, ok INTEGER NOT NULL, ping_ms INTEGER,
  msg TEXT NOT NULL DEFAULT '', PRIMARY KEY (check_id, ts)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS panel_user (
  id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL,
  role TEXT NOT NULL DEFAULT 'viewer', allowed_groups TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL, last_login_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS status_subscriber (
  id INTEGER PRIMARY KEY, page_slug TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'webhook',
  target_enc TEXT NOT NULL, target_mask TEXT NOT NULL,
  source_hash TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS ddns_rule (
  id INTEGER PRIMARY KEY, node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  provider TEXT NOT NULL DEFAULT 'cloudflare', zone_id TEXT NOT NULL DEFAULT '',
  record_name TEXT NOT NULL, token_enc TEXT NOT NULL, ip_mode TEXT NOT NULL DEFAULT 'ipv4',
  last_ip TEXT NOT NULL DEFAULT '', last_sync_at INTEGER NOT NULL DEFAULT 0,
  last_error TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS webpush_sub (
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL DEFAULT 'admin', endpoint TEXT NOT NULL UNIQUE,
  p256dh TEXT NOT NULL, auth TEXT NOT NULL, created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS webpush_subscription (
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, endpoint TEXT NOT NULL,
  p256dh TEXT NOT NULL, auth TEXT NOT NULL, admin_session TEXT NOT NULL DEFAULT '',
  source_hash TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, UNIQUE(scope, endpoint)
);

CREATE TABLE IF NOT EXISTS agent_event (
  node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, event_key TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '',
  received_at INTEGER NOT NULL, PRIMARY KEY (node_id, kind, event_key)
) WITHOUT ROWID;
"#;

fn seal_plaintext_settings(conn: &Connection, keyring: &Keyring) -> Result<()> {
    for key in ENCRYPTED_SETTINGS {
        if let Some(val) = setting(conn, key)? {
            if !val.is_empty() && !val.starts_with(ENC_PREFIX) {
                put_setting(conn, key, &keyring.seal(&val)?)?;
            }
        }
    }
    Ok(())
}

fn step_v1(conn: &Connection) -> Result<()> {
    add_columns(
        conn,
        "traffic",
        &[
            "day_rx INTEGER NOT NULL DEFAULT 0",
            "day_tx INTEGER NOT NULL DEFAULT 0",
            "day_start TEXT NOT NULL DEFAULT ''",
        ],
    )?;
    add_columns(
        conn,
        "node",
        &[
            "ipv4 TEXT NOT NULL DEFAULT ''",
            "ipv6 TEXT NOT NULL DEFAULT ''",
            "last_seen INTEGER NOT NULL DEFAULT 0",
        ],
    )?;
    let node_cols = columns_of(conn, "node")?;
    if node_cols.contains("token_hash") && !node_cols.contains("token") {
        conn.execute("ALTER TABLE node RENAME COLUMN token_hash TO token", [])?;
        info!("renamed legacy node.token_hash column to node.token");
    }
    if schema_contains(conn, "ping_record", "(node_id, task_id, ts)")? {
        conn.execute_batch(
            "CREATE TABLE ping_record_rekeyed (
               node_id INTEGER NOT NULL, task_id INTEGER NOT NULL,
               ts INTEGER NOT NULL, latency INTEGER NOT NULL,
               PRIMARY KEY (node_id, ts, task_id)
             ) WITHOUT ROWID;
             INSERT INTO ping_record_rekeyed SELECT * FROM ping_record;
             DROP TABLE ping_record;
             ALTER TABLE ping_record_rekeyed RENAME TO ping_record;",
        )?;
        info!("rekeyed ping_record for (node_id, ts, task_id) range scans");
    }
    Ok(())
}

fn step_v18(conn: &Connection, keyring: &Keyring) -> Result<()> {
    add_columns(
        conn,
        "node",
        &[
            "token_hash TEXT NOT NULL DEFAULT ''",
            "watch_targets TEXT NOT NULL DEFAULT ''",
            "probe_extra INTEGER NOT NULL DEFAULT 0",
        ],
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS alert_log (
           id INTEGER PRIMARY KEY, created_at INTEGER NOT NULL, event TEXT NOT NULL,
           node_name TEXT NOT NULL DEFAULT '', channel_id INTEGER NOT NULL DEFAULT 0,
           channel_name TEXT NOT NULL DEFAULT '', channel_kind TEXT NOT NULL DEFAULT '',
           title TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
           status TEXT NOT NULL DEFAULT 'ok', http_code INTEGER NOT NULL DEFAULT 0,
           error_msg TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS status_page (
           id INTEGER PRIMARY KEY, slug TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
           subtitle TEXT NOT NULL DEFAULT '', logo_url TEXT NOT NULL DEFAULT '',
           groups TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
           show_hardware INTEGER NOT NULL DEFAULT 0, show_matrix INTEGER NOT NULL DEFAULT 1,
           created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS incident (
           id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
           severity TEXT NOT NULL DEFAULT 'warning', status TEXT NOT NULL DEFAULT 'investigating',
           page_slug TEXT NOT NULL DEFAULT '', node_ids TEXT NOT NULL DEFAULT '',
           created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
           resolved_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS api_key (
           id INTEGER PRIMARY KEY, name TEXT NOT NULL, prefix TEXT NOT NULL,
           key_hash TEXT NOT NULL UNIQUE, scopes TEXT NOT NULL DEFAULT 'read',
           created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL DEFAULT 0
         );",
    )?;

    let nodes: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, token, token_hash FROM node")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, stored, cur_hash) in nodes {
        let plain = keyring.open(&stored);
        let next_hash = if plain.is_empty() { cur_hash.clone() } else { sha256_hex(&plain) };
        let next_tok = if plain.is_empty() || stored.starts_with(ENC_PREFIX) {
            stored.clone()
        } else {
            keyring.seal(&plain)?
        };
        if next_tok != stored || next_hash != cur_hash {
            conn.execute(
                "UPDATE node SET token = ?2, token_hash = ?3 WHERE id = ?1",
                params![id, next_tok, next_hash],
            )?;
        }
    }

    seal_plaintext_settings(conn, keyring)?;

    let channels: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, target, secret FROM notify_channel")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, target, secret) in channels {
        let new_target = if target.is_empty() || target.starts_with(ENC_PREFIX) {
            None
        } else {
            Some(keyring.seal(&target)?)
        };
        let new_secret = if secret.is_empty() || secret.starts_with(ENC_PREFIX) {
            None
        } else {
            Some(keyring.seal(&secret)?)
        };
        if new_target.is_some() || new_secret.is_some() {
            conn.execute(
                "UPDATE notify_channel SET target = ?2, secret = ?3 WHERE id = ?1",
                params![
                    id,
                    new_target.as_deref().unwrap_or(&target),
                    new_secret.as_deref().unwrap_or(&secret),
                ],
            )?;
        }
    }
    Ok(())
}

fn step_v19(conn: &Connection, keyring: &Keyring) -> Result<()> {
    add_columns(
        conn,
        "node",
        &["rbl_hits TEXT NOT NULL DEFAULT ''", "rbl_checked_at INTEGER NOT NULL DEFAULT 0"],
    )?;
    add_columns(
        conn,
        "session",
        &[
            "user_id INTEGER NOT NULL DEFAULT 0",
            "username TEXT NOT NULL DEFAULT ''",
            "role TEXT NOT NULL DEFAULT 'admin'",
            "allowed_groups TEXT NOT NULL DEFAULT ''",
        ],
    )?;
    add_column(conn, "status_page", "custom_domain TEXT NOT NULL DEFAULT ''")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS metric_chunk (
           node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
           hour_ts INTEGER NOT NULL, samples INTEGER NOT NULL, data BLOB NOT NULL,
           PRIMARY KEY (node_id, hour_ts)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS domain_watch (
           id INTEGER PRIMARY KEY, name TEXT NOT NULL, domain TEXT NOT NULL,
           port INTEGER NOT NULL DEFAULT 443, expect_dns TEXT NOT NULL DEFAULT '',
           interval_secs INTEGER NOT NULL DEFAULT 3600, domain_days INTEGER, cert_days INTEGER,
           chain_ok INTEGER, dns_ok INTEGER, resolved_ips TEXT NOT NULL DEFAULT '',
           last_error TEXT NOT NULL DEFAULT '', last_check_at INTEGER NOT NULL DEFAULT 0,
           alert_days INTEGER NOT NULL DEFAULT 14, created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS push_check (
           id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_enc TEXT NOT NULL,
           token_hash TEXT NOT NULL UNIQUE, group_name TEXT NOT NULL DEFAULT '',
           interval_secs INTEGER NOT NULL DEFAULT 300, grace_secs INTEGER NOT NULL DEFAULT 60,
           last_push_at INTEGER NOT NULL DEFAULT 0, last_status TEXT NOT NULL DEFAULT 'pending',
           last_ping_ms INTEGER, last_msg TEXT NOT NULL DEFAULT '', down_since INTEGER NOT NULL DEFAULT 0,
           notify INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS panel_user (
           id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL,
           role TEXT NOT NULL DEFAULT 'viewer', allowed_groups TEXT NOT NULL DEFAULT '',
           created_at INTEGER NOT NULL, last_login_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS status_subscriber (
           id INTEGER PRIMARY KEY, page_slug TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'webhook',
           target_enc TEXT NOT NULL, target_mask TEXT NOT NULL, source_hash TEXT NOT NULL DEFAULT '',
           created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS ddns_rule (
           id INTEGER PRIMARY KEY, node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
           provider TEXT NOT NULL DEFAULT 'cloudflare', zone_id TEXT NOT NULL DEFAULT '',
           record_name TEXT NOT NULL, token_enc TEXT NOT NULL, ip_mode TEXT NOT NULL DEFAULT 'ipv4',
           last_ip TEXT NOT NULL DEFAULT '', last_sync_at INTEGER NOT NULL DEFAULT 0,
           last_error TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1,
           created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS webpush_sub (
           id INTEGER PRIMARY KEY, scope TEXT NOT NULL DEFAULT 'admin', endpoint TEXT NOT NULL UNIQUE,
           p256dh TEXT NOT NULL, auth TEXT NOT NULL, created_at INTEGER NOT NULL
         );",
    )?;
    seal_plaintext_settings(conn, keyring)
}

/// Applies every pending schema step atomically inside one transaction and stamps `SCHEMA_VERSION`.
pub(super) fn migrate(conn: &Connection, from_ver: i64, keyring: &Keyring) -> Result<()> {
    let tx = conn.unchecked_transaction()?;

    if from_ver < 1 {
        step_v1(&tx)?;
    }
    if from_ver < 2 && schema_contains(&tx, "metric", "load1")? {
        tx.execute("ALTER TABLE metric DROP COLUMN load1", [])?;
    }
    if from_ver < 3 {
        add_column(&tx, "node", "country TEXT NOT NULL DEFAULT ''")?;
    }
    if from_ver < 4 {
        add_columns(&tx, "node", &["notify INTEGER NOT NULL DEFAULT 0", "down_since INTEGER NOT NULL DEFAULT 0"])?;
    }
    if from_ver < 5 {
        add_columns(
            &tx,
            "node",
            &[
                "country_ip TEXT NOT NULL DEFAULT ''",
                "country_pin TEXT NOT NULL DEFAULT ''",
                "ipv4_pin TEXT NOT NULL DEFAULT ''",
                "ipv6_pin TEXT NOT NULL DEFAULT ''",
            ],
        )?;
        tx.execute("UPDATE node SET country_ip = ip WHERE country != ''", [])?;
    }
    if from_ver < 6 {
        add_column(&tx, "ping_task", "auto_join INTEGER NOT NULL DEFAULT 0")?;
    }
    if from_ver < 7 {
        add_column(&tx, "node", "group_name TEXT NOT NULL DEFAULT ''")?;
    }
    if from_ver < 8 {
        add_columns(&tx, "node", &["country_prev_ip TEXT NOT NULL DEFAULT ''", "country_prev TEXT NOT NULL DEFAULT ''"])?;
    }
    if from_ver < 9 {
        add_column(&tx, "ping_task", "sort INTEGER NOT NULL DEFAULT 0")?;
    }
    if from_ver < 10 {
        add_columns(&tx, "metric", &["net_rx_max INTEGER NOT NULL DEFAULT 0", "net_tx_max INTEGER NOT NULL DEFAULT 0"])?;
    }
    if from_ver < 11 {
        add_column(&tx, "metric", "cpu_max REAL NOT NULL DEFAULT 0")?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS metric_hour (
               node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
               ts INTEGER NOT NULL, minutes INTEGER NOT NULL,
               cpu REAL NOT NULL, cpu_max REAL NOT NULL,
               mem_used INTEGER NOT NULL, swap_used INTEGER NOT NULL, disk_used INTEGER NOT NULL,
               net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL,
               net_rx_max INTEGER NOT NULL, net_tx_max INTEGER NOT NULL,
               tcp INTEGER NOT NULL, udp INTEGER NOT NULL, procs INTEGER NOT NULL,
               PRIMARY KEY (node_id, ts)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS ping_hour (
               node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
               task_id INTEGER NOT NULL REFERENCES ping_task(id) ON DELETE CASCADE,
               ts INTEGER NOT NULL, answered INTEGER NOT NULL, lost INTEGER NOT NULL,
               latency INTEGER, lo INTEGER, hi INTEGER,
               PRIMARY KEY (node_id, ts, task_id)
             ) WITHOUT ROWID;",
        )?;
    }
    if from_ver < 12 {
        add_column(&tx, "node", "public_remark TEXT NOT NULL DEFAULT ''")?;
    }
    if from_ver < 13 {
        add_column(&tx, "node", "ip_other TEXT NOT NULL DEFAULT ''")?;
    }
    if from_ver < 14 {
        add_columns(
            &tx,
            "node",
            &["traffic_reset_time INTEGER NOT NULL DEFAULT 0", "billing_timezone TEXT NOT NULL DEFAULT ''"],
        )?;
    }
    if from_ver < 15 {
        add_column(&tx, "node", "traffic_base INTEGER NOT NULL DEFAULT 1024")?;
    }
    if from_ver < 16 {
        let extra_metric_cols = [
            "disk_read INTEGER NOT NULL DEFAULT 0",
            "disk_write INTEGER NOT NULL DEFAULT 0",
            "temp REAL NOT NULL DEFAULT 0",
            "cpu_steal REAL NOT NULL DEFAULT 0",
        ];
        add_columns(&tx, "metric", &extra_metric_cols)?;
        add_columns(&tx, "metric_hour", &extra_metric_cols)?;
        add_columns(
            &tx,
            "ping_task",
            &[
                "kind TEXT NOT NULL DEFAULT 'tcp'",
                "expect_code INTEGER NOT NULL DEFAULT 0",
                "expect_keyword TEXT NOT NULL DEFAULT ''",
                "last_cert_days INTEGER",
                "last_status INTEGER",
            ],
        )?;
        tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_ping_node_node ON ping_node(node_id, task_id);")?;
    }
    if from_ver < 17 {
        add_column(&tx, "node", "mute_until INTEGER NOT NULL DEFAULT 0")?;
        add_column(&tx, "ping_task", "last_jitter INTEGER")?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS notify_channel (
               id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, target TEXT NOT NULL,
               secret TEXT NOT NULL DEFAULT '', groups TEXT NOT NULL DEFAULT '',
               events TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1,
               created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS passkey (
               id INTEGER PRIMARY KEY, name TEXT NOT NULL, cred_id TEXT NOT NULL UNIQUE,
               alg INTEGER NOT NULL, public_key BLOB NOT NULL,
               sign_count INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
               last_used INTEGER NOT NULL DEFAULT 0
             );",
        )?;
    }
    if from_ver < 18 {
        step_v18(&tx, keyring)?;
    }
    if from_ver < 19 {
        step_v19(&tx, keyring)?;
    }
    if from_ver < 20 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS webpush_subscription (
               id INTEGER PRIMARY KEY, scope TEXT NOT NULL, endpoint TEXT NOT NULL,
               p256dh TEXT NOT NULL, auth TEXT NOT NULL, admin_session TEXT NOT NULL DEFAULT '',
               source_hash TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
               UNIQUE(scope, endpoint)
             );
             INSERT OR IGNORE INTO webpush_subscription(id, scope, endpoint, p256dh, auth, created_at)
             SELECT id, 'status:' || scope, endpoint, p256dh, auth, created_at
             FROM webpush_sub WHERE scope <> 'admin'
               AND NOT EXISTS (SELECT 1 FROM setting WHERE key = 'webpush_scope_migrated');
             DELETE FROM webpush_sub WHERE scope = 'admin';",
        )?;
        put_setting(&tx, "webpush_scope_migrated", "1")?;
        add_columns(&tx, "session", &["source TEXT NOT NULL DEFAULT ''", "source_id TEXT NOT NULL DEFAULT ''"])?;
        tx.execute("DELETE FROM session WHERE source = ''", [])?;
        if setting(&tx, "register_key_hash")?.is_none() && setting(&tx, "register_key")?.is_some() {
            put_setting(&tx, "register_key", "")?;
            put_setting(&tx, "register_until", "0")?;
        }
    }
    if from_ver < 21 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_event (
               node_id INTEGER NOT NULL REFERENCES node(id) ON DELETE CASCADE,
               kind TEXT NOT NULL, event_key TEXT NOT NULL,
               detail TEXT NOT NULL DEFAULT '', received_at INTEGER NOT NULL,
               PRIMARY KEY (node_id, kind, event_key)
             ) WITHOUT ROWID;",
        )?;
    }
    if from_ver < 22 {
        if let Some(secret) = setting(&tx, "github_client_secret")?
            .filter(|v| !v.is_empty() && !v.starts_with(ENC_PREFIX))
        {
            put_setting(&tx, "github_client_secret", &keyring.seal(&secret)?)?;
        }
    }
    if from_ver < 23 {
        add_column(&tx, "status_subscriber", "source_hash TEXT NOT NULL DEFAULT ''")?;
        if !columns_of(&tx, "webpush_subscription")?.is_empty() {
            add_column(&tx, "webpush_subscription", "source_hash TEXT NOT NULL DEFAULT ''")?;
        }
    }
    if from_ver < 24 {
        if !columns_of(&tx, "ping_task")?.is_empty() {
            add_columns(&tx, "ping_task", &["card_pin INTEGER NOT NULL DEFAULT 0", "chain TEXT NOT NULL DEFAULT ''"])?;
        }
        if !columns_of(&tx, "push_check")?.is_empty() {
            add_columns(
                &tx,
                "push_check",
                &[
                    "public INTEGER NOT NULL DEFAULT 0",
                    "node_id INTEGER",
                    "chain TEXT NOT NULL DEFAULT ''",
                    "fail_streak INTEGER NOT NULL DEFAULT 0",
                    "alert_after INTEGER NOT NULL DEFAULT 3",
                ],
            )?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS push_sample (
               check_id INTEGER NOT NULL REFERENCES push_check(id) ON DELETE CASCADE,
               ts INTEGER NOT NULL, ok INTEGER NOT NULL, ping_ms INTEGER,
               msg TEXT NOT NULL DEFAULT '',
               PRIMARY KEY (check_id, ts)
             ) WITHOUT ROWID;",
        )?;
    }
    if from_ver < 25 && !columns_of(&tx, "node")?.is_empty() {
        add_column(&tx, "node", "ip_rir_country TEXT NOT NULL DEFAULT ''")?;
    }

    const CONDITIONAL_INDEXES: [(&str, &str, &str); 5] = [
        ("node", "token_hash", "CREATE INDEX IF NOT EXISTS idx_node_token_hash ON node(token_hash);"),
        ("status_page", "custom_domain", "CREATE INDEX IF NOT EXISTS idx_status_page_domain ON status_page(custom_domain);"),
        ("push_check", "token_hash", "CREATE INDEX IF NOT EXISTS idx_push_check_token ON push_check(token_hash);"),
        ("status_subscriber", "source_hash", "CREATE INDEX IF NOT EXISTS idx_status_subscriber_source ON status_subscriber(source_hash);"),
        ("webpush_subscription", "source_hash", "CREATE INDEX IF NOT EXISTS idx_webpush_subscription_source ON webpush_subscription(source_hash);"),
    ];
    for (table, col, ddl) in CONDITIONAL_INDEXES {
        if columns_of(&tx, table)?.contains(col) {
            tx.execute_batch(ddl)?;
        }
    }

    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn heartbeat_rename_preserves_tokens_samples_and_deleted_ids() -> Result<()> {
        let dir = crate::TempDir::new("push-upgrade");
        let file = dir.0.join("pre-v26.db");
        let path = file.to_str().unwrap();
        let db = Db::open(path)?;
        let input = super::super::PushCheckInput { name: "daily".into(), ..Default::default() };
        let (id, token) = db.create_push_check(&input)?;
        let later = db.create_push_check(&input)?.0;
        assert!(db.delete_push_check(later)?);
        drop(db);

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
        drop(conn);

        let db = Db::open(path)?;
        assert_eq!(db.push_check(id, true)?.unwrap().token, token);
        assert_eq!(db.create_push_check(&input)?.0, later + 1);
        let read = || db.conn().query_row("SELECT count(*) FROM push_sample WHERE check_id = ?1", [id], |r| r.get::<_, i64>(0));
        assert_eq!(read()?, 1);
        assert!(db.delete_push_check(id)?);
        assert_eq!(read()?, 0);
        Ok(())
    }

    #[test]
    fn interrupted_v1_upgrade_preserves_schema_and_node_data() {
        let dir = crate::TempDir::new("schema-rollback");
        let path = dir.0.join("legacy.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(include_str!("../testdata/schema-v1.0.0.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO node (name, token, country, created_at) VALUES ('legacy', 'test-token', 'US', 1);
             PRAGMA user_version = 3;
             CREATE TRIGGER stop_upgrade BEFORE UPDATE ON node
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
        )
        .unwrap();
        let snapshot = |conn: &Connection| {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            let token: String = conn.query_row("SELECT token FROM node WHERE name='legacy'", [], |r| r.get(0)).unwrap();
            (version, columns_of(conn, "node").unwrap(), token)
        };
        let original = snapshot(&db);
        drop(db);
        assert!(Db::open(path.to_str().unwrap()).is_err());
        let restored = Connection::open(&path).unwrap();
        assert_eq!(snapshot(&restored), original);
        restored.execute_batch("DROP TRIGGER stop_upgrade").unwrap();
        drop(restored);
        Db::open(path.to_str().unwrap()).unwrap();
    }

    #[test]
    fn upgraded_v1_database_matches_fresh_schema_and_is_idempotent() {
        let dir = crate::TempDir::new("schema-upgrade");
        let path = dir.0.join("v1.db");
        let path_str = path.to_str().unwrap();
        let legacy = Connection::open(&path).unwrap();
        legacy.execute_batch(include_str!("../testdata/schema-v1.0.0.sql")).unwrap();
        drop(legacy);

        let upgraded = Db::open(path_str).unwrap();
        let fresh = Db::open(":memory:").unwrap();

        let upgraded_conn = upgraded.conn();
        let fresh_conn = fresh.conn();
        let ver: i64 = upgraded_conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(ver, SCHEMA_VERSION);

        for table in managed_tables() {
            assert_eq!(
                columns_of(&upgraded_conn, table).unwrap(),
                columns_of(&fresh_conn, table).unwrap(),
                "column mismatch on {table}"
            );
        }
        drop(upgraded_conn);
        drop(upgraded);

        // Downgrading user_version and reopening must remain idempotent.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version = 0").unwrap();
        drop(conn);
        let reopened = Db::open(path_str).unwrap();
        assert_eq!(reopened.nodes().unwrap().len(), 0);
    }

    #[test]
    fn ping_record_rekey_allows_index_seek_without_temp_sorter() {
        let dir = crate::TempDir::new("ping-rekey");
        let path = dir.0.join("legacy.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../testdata/schema-v1.0.0.sql")).unwrap();
        conn.execute("INSERT INTO ping_record VALUES (1, 2, 1000, 15)", []).unwrap();
        drop(conn);

        let db = Db::open(path.to_str().unwrap()).unwrap();
        let writer = db.conn();
        let plan: Vec<String> = writer
            .prepare(&format!("EXPLAIN QUERY PLAN {}", crate::db::PING_ROWS))
            .unwrap()
            .query_map(params![1i64, 0i64, 60i64], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let joined = plan.join(" | ");
        assert!(!joined.contains("USE TEMP B-TREE"), "query plan should avoid temp sort: {joined}");
        let latency: i64 = writer
            .query_row("SELECT latency FROM ping_record WHERE node_id=1 AND task_id=2 AND ts=1000", [], |r| r.get(0))
            .unwrap();
        assert_eq!(latency, 15);
    }
}
