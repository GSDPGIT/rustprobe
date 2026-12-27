//! Storage statistics, online `VACUUM INTO` export, compaction, validation, and atomic restore.

use super::sql::*;
use std::path::Path;

use anyhow::Context;

use super::schema::{
    check_encrypted_credentials, columns_of, issued, managed_tables, migrate, preserve_ids, issued_tables,
    initialize, SCHEMA_VERSION, required_tables,
};
use super::telemetry::oldest_timestamp;
use super::{disk_usage, file_bytes, load_caches, main_file, open_read_only, schema_version, truncate_wal};
use crate::crypto::Keyring;

fn page_bytes(db: &Connection) -> Result<i64> {
    scalar(db, "PRAGMA page_size", [])
}

fn storage_usage(db: &Connection, retention_days: i64, compact: bool) -> Result<Value> {
    let path = main_file(db);
    let pages: i64 = scalar(db, "PRAGMA freelist_count", [])?;
    let first = oldest_timestamp(db)?;
    let counts: BTreeMap<_, i64> = managed_tables().map(|table| {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        Ok((table, scalar(db, &sql, [])?))
    }).collect::<Result<_>>()?;
    Ok(json!({
        "path": path,
        "size": file_bytes(&path),
        "wal": file_bytes(&format!("{path}-wal")),
        "free": pages * page_bytes(db)?,
        "oldest": first,
        "oldest_ago": first.map(|ts| (crate::unix_now() - ts).max(0)),
        "retention": retention_days,
        "metric_chunks": counts.get("metric_chunk").copied().unwrap_or_default(),
        "tsdb_compact": compact,
        "rows": counts,
    }))
}

impl Db {
    /// Read both settings together. File-backed scans keep their own connection
    /// so large table counts never tie up a reader slot used by live charts.
    pub(crate) fn stats(&self) -> Result<Value> {
        let (days, compact) = self.read_settings(|settings| (
            Self::retention_from(settings),
            settings.get("tsdb_compact").is_none_or(|value| value != "off"),
        ));
        self.flush_if_idle();
        match &self.pool {
            Some(pool) => storage_usage(&open_read_only(pool.database())?, days, compact),
            None => storage_usage(&self.conn(), days, compact),
        }
    }

    /// Exports a consistent compacted snapshot to `dest` with `0600` owner-only permissions.
    pub(crate) fn backup_into(&self, dest: &str) -> Result<()> {
        crate::storage_io::private_file(dest)?;
        apply_sql(&open_read_only(&self.file())?, "VACUUM INTO ?1", [dest])
    }

    /// Runs `VACUUM` + best-effort WAL truncation, returning reclaimed disk bytes.
    pub(crate) fn vacuum(&self) -> Result<i64> {
        let writer = self.conn();
        let path = main_file(&writer);
        let before = disk_usage(&path);
        writer.execute_batch("VACUUM")?;
        truncate_wal(&writer);
        Ok((before - disk_usage(&path)).max(0))
    }

    /// Validates and migrates a candidate backup file in-place against the live database's page size and keyring.
    pub(crate) fn check_backup(&self, src: &str) -> Result<()> {
        let page_size = page_bytes(&self.conn())?;
        Self::validate_backup_file(Path::new(src), &self.keyring, Some(page_size))
    }

    /// Validates an offline backup file with a caller-supplied 32-byte encryption key.
    pub(crate) fn check_offline_backup(src: &Path, key: [u8; 32]) -> Result<()> {
        Self::validate_backup_file(src, &Keyring::from_bytes(key)?, None)
    }

    fn validate_backup_file(src: &Path, keyring: &Keyring, expected_page_size: Option<i64>) -> Result<()> {
        const INVALID_MSG: &str = "这不是 hub 导出的备份文件";
        let candidate = Connection::open(src)?;
        let integrity: String = scalar(&candidate, "PRAGMA integrity_check", [])
            .context(crate::Shown(INVALID_MSG.to_owned()))?;
        if integrity != "ok" {
            info!("candidate backup failed integrity_check: {integrity}");
            refuse!("备份文件已损坏，数据库完整性检查没有通过");
        }

        let foreign_objects = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('view', 'trigger'))";
        require!(!scalar::<bool>(&candidate, foreign_objects, [])?, "文件里有视图或触发器，不是 hub 导出的备份");

        {
            let mut present = candidate.prepare(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            )?;
            for required in required_tables() {
                require!(present.exists([required])?, "{INVALID_MSG}：缺少 {required} 表");
            }
        }

        let version = schema_version(&candidate)?;
        require!(version <= SCHEMA_VERSION,
            "备份来自更新版本的 hub（数据库版本 {version}，这台只认到 {SCHEMA_VERSION}），先升级 hub 再恢复");

        let src_page_size = page_bytes(&candidate)?;
        if let Some(target_ps) = expected_page_size.filter(|&ps| ps != src_page_size) {
            refuse!("备份的页大小是 {src_page_size} 字节，这台 hub 是 {target_ps} 字节，无法恢复");
        }

        super::schema::prepare_credentials(&candidate, version, |db| check_encrypted_credentials(db, keyring))?;
        migrate(&candidate, version, keyring)?;
        truncate_wal(&candidate);

        let reference = Connection::open_in_memory()?;
        initialize(&reference)?;
        let ref_keyring = Keyring::from_bytes([0u8; 32])?;
        migrate(&reference, SCHEMA_VERSION, &ref_keyring)?;
        for table in managed_tables() {
            let required = columns_of(&reference, table)?;
            let supplied = columns_of(&candidate, table)?;
            let mut missing: Vec<_> = required.difference(&supplied).map(String::as_str).collect();
            missing.sort_unstable();
            require!(missing.is_empty(), "{INVALID_MSG}：{table} 表缺少字段 {}", missing.join("、"));
        }

        load_caches(&candidate, keyring).map(drop)
    }

    /// Replaces the live database page-by-page from a validated backup while preserving ID high-water marks.
    #[cfg(test)]
    pub(crate) fn restore_from(&self, src: &str) -> Result<()> {
        let mut replaced = false;
        self.restore_from_tracked(src, &mut replaced)
    }

    pub(crate) fn restore_from_tracked(&self, src: &str, replaced: &mut bool) -> Result<()> {
        let mut conn = self.conn();
        let prev_marks = issued_tables().map(|table| (table, issued(&conn, table))).collect::<Vec<_>>();
        conn.restore(rusqlite::MAIN_DB, src, None::<fn(rusqlite::backup::Progress)>)?;
        *replaced = true;
        self.bump_restore_epoch();
        for (table, prev) in prev_marks {
            let preserved = prev.and_then(|mark| preserve_ids(&conn, table, Some(mark)));
            if let Err(err) = preserved {
                warn!("preserving {table} id high mark across restore failed: {err:#}");
            }
        }
        self.reload_caches(&conn)
    }
}

scenarios! {
    @check(dir = crate::scratch::TempDir::new("legacy-schema")) {
        offline_upgrade_creates_new_tables_but_rejects_a_damaged_current_backup {
            let file = dir.0.join("snapshot.db");
            let legacy = Connection::open(&file)?;
            legacy.execute_batch(include_str!("../testdata/schema-v1.0.0.sql"))?;
            legacy.execute_batch("PRAGMA user_version = 3")?;
            drop(legacy);
            Db::check_offline_backup(&file, [0; 32])?;
            Db::check_offline_backup(&file, [0; 32])?;
            Connection::open(&file)?.execute_batch("DROP TABLE push_sample")?;
            assert!(Db::check_offline_backup(&file, [0; 32]).is_err());
        }
    }

    @check(dir = crate::scratch::TempDir::new("db-backup-rt")) {
        backup_validate_and_restore_round_trip_preserves_id_marks {
            let live_path = dir.0.join("live.db");
            let snap_path = dir.0.join("snap.db");
            let db = Db::open(live_path.to_str().unwrap()).unwrap();
            let n1 = db.seed_node("alpha", false, "tok-a");
            let usage = db.stats().unwrap();
            assert_eq!(usage["rows"]["node"], 1);
            assert_eq!(usage["metric_chunks"], usage["rows"]["metric_chunk"]);
            assert_eq!(usage["retention"], db.retention_days());
            db.backup_into(snap_path.to_str().unwrap()).unwrap();

            // Advance ID mark after snapshot.
            let n2 = db.seed_node("beta", false, "tok-b");
            assert!(n2 > n1);
            let record = || db.insert_alert_log(&crate::db::AlertLogInput {
                event: "offline", node_name: "alpha", channel_id: 1, channel_name: "ops",
                channel_kind: "webhook", title: "offline", message: "test", status: "sent",
                http_code: 200, error_msg: "", route_tag: "fixture",
            });
            let previous = record()?;

            db.check_backup(snap_path.to_str().unwrap()).unwrap();
            db.restore_from(snap_path.to_str().unwrap()).unwrap();
            let nodes = db.nodes().unwrap();
            assert_eq!(nodes.iter().map(|node| node.name.as_str()).collect::<Vec<_>>(), ["alpha"]);

            // Next allocated ID must still exceed n2.
            let n3 = db.seed_node("gamma", false, "tok-c");
            assert!(n3 > n2);
            assert!(record()? > previous);
            assert!(db.alert_log(previous)?.is_none());
        }
    }

    @check(dir = crate::scratch::TempDir::new("db-backup-reject")) {
        check_backup_rejects_views_triggers_and_missing_tables {
            let live = Db::open(dir.0.join("live.db").to_str().unwrap()).unwrap();
            for (name, snapshot, ddl) in [
                ("bad.db", false, "CREATE TABLE only_one (id INTEGER PRIMARY KEY);"),
                ("view.db", true, "CREATE VIEW evil AS SELECT 1;"),
                ("trigger.db", true, "CREATE TRIGGER rejected AFTER DELETE ON node BEGIN SELECT 1; END;"),
            ] {
                let path = dir.0.join(name);
                let file = path.to_str().expect("fixture path");
                if snapshot { live.backup_into(file).unwrap(); }
                Connection::open(file).unwrap().execute_batch(ddl).unwrap();
                assert!(live.check_backup(file).is_err(), "{name}");
            }
        }
    }
}
