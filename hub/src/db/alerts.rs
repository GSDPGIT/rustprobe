//! Named notification channels and bounded alert delivery audit log storage.

use super::sql::*;
use super::models::{AlertLogInput, AlertLogRow, NotifyChannelInput, NotifyChannelRow};

impl Db {
    projections_api! {
        conn Vec notify_channels() => NotifyChannelRow::ORDERED using keyring;
        conn Option notify_channel(id: i64) => NotifyChannelRow::BY_ID using keyring;
        conn Option alert_log(id: i64) => AlertLogRow::BY_ID;
    }

    pub const MAX_NOTIFY_CHANNELS: i64 = 64;
    pub const MAX_ALERT_LOGS: i64 = 500;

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

    delete_by_id!(delete_notify_channel, notify_channel);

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

    pub fn clear_alert_logs(&self) -> Result<()> {
        apply_sql(&self.conn(), "DELETE FROM alert_log", [])
    }
}
