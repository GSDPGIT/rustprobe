//! Named notification channels and bounded alert delivery audit log storage.

use super::sql::*;
use super::models::{AlertLogInput, AlertLogRow, NotifyChannelInput, NotifyChannelRow};
use ring::hmac;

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

    // Store only a keyed comparison value. Neither the address nor credentials
    // belong in alert history, even after the original channel is deleted.
    pub(crate) fn alert_route_tag(&self, id: i64, fields: &[&str], groups: &[String]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.keyring.raw_bytes());
        let mut tag = hmac::Context::with_key(&key);
        tag.update(b"rustprobe:alert-route:v1\0");
        tag.update(&id.to_be_bytes());
        tag.update(&(fields.len() as u64).to_be_bytes());
        for field in fields.iter().copied().chain(groups.iter().map(String::as_str)) {
            tag.update(&(field.len() as u64).to_be_bytes());
            tag.update(field.as_bytes());
        }
        hex::encode(tag.sign().as_ref())
    }

    #[cfg(test)]
    pub fn insert_alert_log(&self, entry: &AlertLogInput<'_>) -> Result<i64> {
        self.record_delivery(entry, self.restore_epoch())?.ok_or_else(|| anyhow::anyhow!("database changed"))
    }

    pub(crate) fn record_delivery(&self, entry: &AlertLogInput<'_>, epoch: u64) -> Result<Option<i64>> {
        let insert = "INSERT INTO alert_log
                      (id, created_at, event, node_name, channel_id, channel_name, channel_kind,
                       title, message, status, http_code, error_msg, route_tag)
                      VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";
        // Trim by rank, not by subtracting IDs: a restore can leave gaps.
        // With fewer than MAX_ALERT_LOGS entries the subquery yields NULL.
        let trim = "DELETE FROM alert_log WHERE id < (
                        SELECT id FROM alert_log ORDER BY id DESC LIMIT 1 OFFSET ?1
                    )";
        self.immediate(|tx| {
            // Restore uses this same writer. Never publish an old receipt or
            // advance the new database's watermark after a restore.
            if self.restore_epoch() != epoch {
                return Ok(None);
            }
            // An old open tab can still request a retry after clear or restore.
            let id = super::schema::next_id(tx, "alert_log")?;
            apply_sql(tx, insert, params![
                id, crate::unix_now(), entry.event, entry.node_name,
                entry.channel_id, entry.channel_name, entry.channel_kind,
                entry.title, entry.message, entry.status, entry.http_code, entry.error_msg, entry.route_tag,
            ])?;
            apply_sql(tx, trim, [Self::MAX_ALERT_LOGS - 1])?;
            Ok(Some(id))
        })
    }

    pub fn alert_logs(&self, limit: usize) -> Result<Vec<AlertLogRow>> {
        let cap = limit.clamp(1, Self::MAX_ALERT_LOGS as usize) as i64;
        read_rows(&self.reader(), AlertLogRow::RECENT, [cap], AlertLogRow::decode)
    }

    pub(crate) fn clear_alert_logs_in(&self, oldest: i64, through: i64, epoch: u64) -> Result<bool> {
        // Hold the writer across the restore check and delete. A page read
        // from the previous database must never clear the replacement.
        let conn = self.conn();
        if oldest <= 0 || through < oldest || self.restore_epoch() != epoch {
            return Ok(false);
        }
        apply_changed(&conn, "DELETE FROM alert_log WHERE id BETWEEN ?1 AND ?2
            AND EXISTS (SELECT 1 FROM alert_log WHERE id = ?2)", [oldest, through])
    }
}
