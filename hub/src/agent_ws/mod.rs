//! Agent WebSocket ingestion, typed telemetry reports, geo/RIR enrichment,
//! and hub-to-agent control frame dispatch.

use crate::{db::{Node, Traffic}, App};
use serde_json::{json, Value};
use std::sync::Arc;

mod geo;
mod ingest;
mod report;

pub(crate) use geo::{backfill_rir_countries, forget_locate, public, refresh_node_rir_country};
pub(crate) use ingest::{
    bearer, lock_traffic_persist, push_node_config, push_ping_tasks, push_reprobe,
    send_ops_exec, upgrade_agent, Agent, Reading, SignedCommand,
};
pub(crate) use report::{ContainerInfo, OpsIdentity, OpsReply, Report, SmartInfo, MAX_SERVICES};

pub(crate) fn rpc(method: &str, params: Value) -> Value {
    let mut frame = json!({"jsonrpc": "2.0", "method": method});
    frame["params"] = params;
    frame
}

/// A point-in-time view, not a session handle. Consumers keep the immutable
/// sample while the registry remains available for incoming reports.
pub(crate) struct Captured<'a> {
    pub node: &'a Node,
    pub report: Option<Arc<Report>>,
    pub online: bool,
    pub seen: i64,
    pub interval: Option<u64>,
}

impl<'a> Captured<'a> {
    fn read(node: &'a Node, live: Option<&Agent>) -> Self {
        Self {
            node,
            report: live.and_then(|agent| agent.metrics.clone()),
            online: live.is_some(),
            seen: live.and_then(Agent::reported_at).unwrap_or(node.last_seen),
            interval: live.and_then(Agent::interval),
        }
    }

    pub fn one(app: &App, node: &'a Node) -> Self {
        Self::read(node, app.agents().get(&node.id))
    }

    pub fn fleet(app: &App, nodes: &'a [Node]) -> Vec<Self> {
        let registry = app.agents();
        nodes.iter().map(|node| Self::read(node, registry.get(&node.id))).collect()
    }

    pub fn metered(app: &App, rows: &'a [(Node, Traffic)]) -> Vec<(Self, &'a Traffic)> {
        let registry = app.agents();
        rows.iter().map(|(node, meter)| (Self::read(node, registry.get(&node.id)), meter)).collect()
    }

    pub fn capacities(&self) -> [i64; 3] {
        let [mem, swap, disk] = self.report.as_deref().map(Report::capacities).unwrap_or_default();
        [
            mem.unwrap_or(self.node.mem_total),
            swap.unwrap_or(self.node.swap_total),
            disk.unwrap_or(self.node.disk_total),
        ]
    }
}
