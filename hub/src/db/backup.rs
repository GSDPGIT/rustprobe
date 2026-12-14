//! Storage statistics, online `VACUUM INTO` export, compaction, validation, and atomic restore.

use std::fs::OpenOptions;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tracing::{info, warn};

use super::schema::{
    check_encrypted_credentials, columns_of, issued, managed_tables, migrate, put_setting, ID_TABLES,
    initialize, SCHEMA_VERSION, V1_TABLES,
};
use super::telemetry::oldest_timestamp;
use super::{disk_usage, file_bytes, load_caches, main_file, open_read_only, Db};
use crate::crypto::Keyring;

impl Db {
    /// Returns file size, WAL size, free page bytes, oldest sample timestamp, and per-table row counts.
    pub fn stats(&self) -> Result<Value> {
        let retention = self.retention_days();
        if let Ok(writer) = self.conn.try_lock() {
            self.settle(&writer);
        }
        let (dedicated, writer_guard);
        let conn: &Connection = if !self.readers.is_empty() {
            let db_path = self.wal_path.strip_suffix("-wal").unwrap_or(&self.wal_path);
            dedicated = open_read_only(db_path)?;
            &dedicated
        } else {
            writer_guard = self.conn();
            &writer_guard
        };

        let file = main_file(conn);
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let freelist: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let oldest = oldest_timestamp(conn, &["metric_hour", "ping_hour", "metric", "ping_record"])?;

        let mut rows = Map::new();
        let mut metric_chunks = 0i64;
        for table in managed_tables() {
            let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            if table == "metric_chunk" {
                metric_chunks = count;
            }
            rows.insert(table.to_owned(), json!(count));
        }

        let tsdb_compact = self.get("tsdb_compact").as_deref() != Some("off");
        Ok(json!({
            "path": file,
            "size": file_bytes(&file),
            "wal": file_bytes(&format!("{file}-wal")),
            "free": freelist * page_size,
            "oldest": oldest,
            "oldest_ago": oldest.map(|ts| (Utc::now().timestamp() - ts).max(0)),
            "retention": retention,
            "metric_chunks": metric_chunks,
            "tsdb_compact": tsdb_compact,
            "rows": rows,
        }))
    }

    /// Exports a consistent compacted snapshot to `dest` with `0600` owner-only permissions.
    pub fn backup_into(&self, dest: &str) -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        opts.open(dest)?;
        open_read_only(&self.file())?.execute("VACUUM INTO ?1", [dest])?;
        Ok(())
    }

    /// Runs `VACUUM` + best-effort WAL truncation, returning reclaimed disk bytes.
    pub fn vacuum(&self) -> Result<i64> {
        let conn = self.conn();
        let file = main_file(&conn);
        let before = disk_usage(&file);
        conn.execute_batch("VACUUM")?;
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok((before - disk_usage(&file)).max(0))
    }

    /// Validates and migrates a candidate backup file in-place against the live database's page size and keyring.
    pub fn check_backup(&self, src: &str) -> Result<()> {
        let page_size: i64 = self.conn().query_row("PRAGMA page_size", [], |r| r.get(0))?;
        Self::validate_backup_file(Path::new(src), &self.keyring, Some(page_size))
    }

    /// Validates an offline backup file with a caller-supplied 32-byte encryption key.
    pub fn check_offline_backup(src: &Path, key: [u8; 32]) -> Result<()> {
        Self::validate_backup_file(src, &Keyring::from_bytes(key)?, None)
    }

    fn validate_backup_file(src: &Path, keyring: &Keyring, expected_page_size: Option<i64>) -> Result<()> {
        const INVALID_MSG: &str = "这不是 hub 导出的备份文件";
        let candidate = Connection::open(src)?;
        let integrity: String = candidate
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .context(crate::Shown(INVALID_MSG.to_owned()))?;
        if integrity != "ok" {
            info!("candidate backup failed integrity_check: {integrity}");
            refuse!("备份文件已损坏，数据库完整性检查没有通过");
        }

        let forbidden: i64 = candidate.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('view', 'trigger')",
            [],
            |r| r.get(0),
        )?;
        if forbidden > 0 {
            refuse!("文件里有视图或触发器，不是 hub 导出的备份");
        }

        {
            let mut present = candidate.prepare(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            )?;
            for required in V1_TABLES {
                if !present.exists([required])? {
                    refuse!("{INVALID_MSG}：缺少 {required} 表");
                }
            }
        }

        let version: i64 = candidate.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            refuse!(
                "备份来自更新版本的 hub（数据库版本 {version}，这台只认到 {SCHEMA_VERSION}），先升级 hub 再恢复"
            );
        }

        let src_page_size: i64 = candidate.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        if let Some(target_ps) = expected_page_size.filter(|&ps| ps != src_page_size) {
            refuse!("备份的页大小是 {src_page_size} 字节，这台 hub 是 {target_ps} 字节，无法恢复");
        }

        super::schema::prepare_credentials(&candidate, version, |db| check_encrypted_credentials(db, keyring))?;
        migrate(&candidate, version, keyring)?;
        let _ = candidate.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));

        let reference = Connection::open_in_memory()?;
        initialize(&reference)?;
        let ref_keyring = Keyring::from_bytes([0u8; 32])?;
        migrate(&reference, SCHEMA_VERSION, &ref_keyring)?;
        for table in managed_tables() {
            let want = columns_of(&reference, table)?;
            let got = columns_of(&candidate, table)?;
            let mut missing: Vec<&str> = want.difference(&got).map(String::as_str).collect();
            if !missing.is_empty() {
                missing.sort_unstable();
                refuse!("{INVALID_MSG}：{table} 表缺少字段 {}", missing.join("、"));
            }
        }

        load_caches(&candidate, keyring)?;
        Ok(())
    }

    /// Replaces the live database page-by-page from a validated backup while preserving ID high-water marks.
    pub fn restore_from(&self, src: &str) -> Result<()> {
        let mut conn = self.conn();
        let prev_marks = ID_TABLES.map(|table| issued(&conn, table));
        conn.restore(rusqlite::MAIN_DB, src, None::<fn(rusqlite::backup::Progress)>)?;
        for (table, prev) in ID_TABLES.into_iter().zip(prev_marks) {
            let preserved = prev.and_then(|mark| {
                let high = issued(&conn, table)?.max(mark);
                put_setting(&conn, &format!("{table}_id_issued"), &high.to_string())
            });
            if let Err(err) = preserved {
                warn!("preserving {table} id high mark across restore failed: {err:#}");
            }
        }
        self.reload_caches(&conn)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Node;

    #[test]
    fn offline_upgrade_creates_new_tables_but_rejects_a_damaged_current_backup() -> Result<()> {
        let dir = crate::TempDir::new("legacy-schema");
        let file = dir.0.join("snapshot.db");
        let legacy = Connection::open(&file)?;
        legacy.execute_batch(include_str!("../testdata/schema-v1.0.0.sql"))?;
        legacy.execute_batch("PRAGMA user_version = 3")?;
        drop(legacy);
        Db::check_offline_backup(&file, [0; 32])?;
        Db::check_offline_backup(&file, [0; 32])?;
        Connection::open(&file)?.execute_batch("DROP TABLE push_sample")?;
        assert!(Db::check_offline_backup(&file, [0; 32]).is_err());
        Ok(())
    }

    #[test]
    fn backup_validate_and_restore_round_trip_preserves_id_marks() {
        let dir = crate::TempDir::new("db-backup-rt");
        let live_path = dir.0.join("live.db");
        let snap_path = dir.0.join("snap.db");
        let db = Db::open(live_path.to_str().unwrap()).unwrap();
        let n1 = db.create_node(&Node { name: "alpha".into(), ..Default::default() }, "tok-a").unwrap();
        db.backup_into(snap_path.to_str().unwrap()).unwrap();

        // Advance ID mark after snapshot.
        let n2 = db.create_node(&Node { name: "beta".into(), ..Default::default() }, "tok-b").unwrap();
        assert!(n2 > n1);

        db.check_backup(snap_path.to_str().unwrap()).unwrap();
        db.restore_from(snap_path.to_str().unwrap()).unwrap();
        let nodes = db.nodes().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "alpha");

        // Next allocated ID must still exceed n2.
        let n3 = db.create_node(&Node { name: "gamma".into(), ..Default::default() }, "tok-c").unwrap();
        assert!(n3 > n2);
    }

    #[test]
    fn check_backup_rejects_views_triggers_and_missing_tables() {
        let dir = crate::TempDir::new("db-backup-reject");
        let live = Db::open(dir.0.join("live.db").to_str().unwrap()).unwrap();
        let bad = dir.0.join("bad.db");
        let conn = Connection::open(&bad).unwrap();
        conn.execute_batch("CREATE TABLE only_one (id INTEGER PRIMARY KEY);").unwrap();
        drop(conn);
        assert!(live.check_backup(bad.to_str().unwrap()).is_err());

        let with_view = dir.0.join("view.db");
        live.backup_into(with_view.to_str().unwrap()).unwrap();
        let vc = Connection::open(&with_view).unwrap();
        vc.execute_batch("CREATE VIEW evil AS SELECT 1;").unwrap();
        drop(vc);
        assert!(live.check_backup(with_view.to_str().unwrap()).is_err());
    }
}
