//! Named notification channels and bounded alert delivery audit log storage.

use super::sql::*;
use super::models::{AlertLogInput, AlertLogRow, NotifyChannelInput, NotifyChannelRow};

impl Db {
    pub const MAX_NOTIFY_CHANNELS: i64 = 64;
    pub const MAX_ALERT_LOGS: i64 = 500;

    pub fn notify_channels(&self) -> Result<Vec<NotifyChannelRow>> {
        read_rows(&self.conn(), NotifyChannelRow::ORDERED, [], |row| NotifyChannelRow::decode(row, &self.keyring))
    }

    pub fn notify_channel(&self, id: i64) -> Result<Option<NotifyChannelRow>> {
        read_optional(&self.conn(), NotifyChannelRow::BY_ID, [id], |row| NotifyChannelRow::decode(row, &self.keyring))
    }

    sealed_resource! {
        notify_channel (self, input: NotifyChannelInput),
        create create_notify_channel, update update_notify_channel,
        limit MAX_NOTIFY_CHANNELS, "通知通道最多创建 {} 个",
        secret secret = &input.secret, replace !input.secret.is_empty() || input.clear_secret,
        error anyhow::Error::from,
        {
            name: input.name,
            kind: input.kind,
            target: self.keyring.seal(&input.target)?,
            groups: input.groups,
            events: input.events,
            enabled: input.enabled,
        }
    }

    pub fn delete_notify_channel(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM notify_channel WHERE id = ?1", [id])? > 0)
    }

    pub fn insert_alert_log(&self, entry: &AlertLogInput<'_>) -> Result<i64> {
        let conn = self.conn();
        apply_sql(
            &conn,
            "INSERT INTO alert_log
               (created_at, event, node_name, channel_id, channel_name, channel_kind,
                title, message, status, http_code, error_msg)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                Utc::now().timestamp(),
                entry.event,
                entry.node_name,
                entry.channel_id,
                entry.channel_name,
                entry.channel_kind,
                entry.title,
                entry.message,
                entry.status,
                entry.http_code,
                entry.error_msg,
            ],
        )?;
        let id = conn.last_insert_rowid();
        apply_sql(
            &conn,
            "DELETE FROM alert_log WHERE id NOT IN (SELECT id FROM alert_log ORDER BY id DESC LIMIT ?1)",
            [Self::MAX_ALERT_LOGS],
        )?;
        Ok(id)
    }

    pub fn alert_logs(&self, limit: usize) -> Result<Vec<AlertLogRow>> {
        let cap = limit.clamp(1, Self::MAX_ALERT_LOGS as usize) as i64;
        read_rows(&self.reader(), AlertLogRow::RECENT, [cap], AlertLogRow::decode)
    }

    pub fn alert_log(&self, id: i64) -> Result<Option<AlertLogRow>> {
        read_optional(&self.conn(), AlertLogRow::BY_ID, [id], AlertLogRow::decode)
    }

    pub fn clear_alert_logs(&self) -> Result<()> {
        apply_sql(&self.conn(), "DELETE FROM alert_log", [])
    }
}
