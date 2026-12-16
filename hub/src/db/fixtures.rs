// Fixture-only operations share one boundary: none are part of the live
// database interface, including direct SQL, session seeding and raw reads.
// Exercise the same field names and missing-value defaults as the editors.
use super::*;
use serde_json::json;

impl Span {
    pub(crate) fn minutes(since: i64, step: i64) -> Self {
        Self { since, step, hourly: false }
    }
}

impl PingTask {
    pub(crate) fn fixture(node: i64, name: &str, target: &str, kind: &str, interval: i64) -> Self {
        serde_json::from_value(json!({
            "name": name, "target": target, "kind": kind,
            "interval": interval, "nodes": [node],
        }))
        .expect("probe editor fixture")
    }
}

impl PushCheckInput {
    pub(crate) fn linked(name: &str, group: &str, node: i64, chain: &str, threshold: i64) -> Self {
        serde_json::from_value(json!({
            "name": name, "group_name": group, "node_id": node,
            "interval_secs": 60, "public": true, "chain": chain,
            "alert_after": threshold,
        }))
        .expect("push editor fixture")
    }
}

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
