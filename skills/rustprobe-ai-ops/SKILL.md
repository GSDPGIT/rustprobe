---
name: rustprobe-ai-ops
description: Inspect server fleet health, 3-carrier latency/packet-loss matrices, AI/streaming unlock status, and recent alerts through RustProbe's read-only POST /mcp endpoint. Use when diagnosing VPS outages, peak-hour packet loss, high RAM/disk usage, expiring renewals, or AI unlock regressions on a RustProbe Hub.
---

# RustProbe Read-Only AI Ops Skill

Use RustProbe's native read-only JSON-RPC 2.0 MCP server (`POST /mcp`) to diagnose server fleets safely without SSH access or write operations.

## Hard Safety Boundaries

- **Strictly read-only**: RustProbe exposes only 5 read-only query tools. Never attempt to run shell commands, restart services, or mutate node configuration via MCP (unapproved tools return JSON-RPC `-32602`).
- **Privacy by construction**: Hub responses strip raw node IPs and agent tokens automatically. Never ask the user to paste `RUSTPROBE_MCP_TOKEN` into public logs or commit it to git.
- **Rate budget**: Respect the `120 req/min` rolling window; batch queries with `list_nodes` before calling `get_node_detail` on specific node IDs.

## Available MCP Tools (`hub/src/mcp.rs`)

1. `list_nodes` — Summary of every node (status, group, country, CPU/RAM/disk/net, expiry, traffic quota).
2. `get_node_detail` (`{ "node_id": <number> }`) — Detailed hardware, live load, services, billing, and traffic breakdown for one node.
3. `get_recent_alerts` (`{ "limit": 20 }`) — Recent outage, threshold, expiry, and certificate alerts.
4. `get_ping_matrix` — 24-hour multi-carrier (China Telecom / Unicom / Mobile & custom probes) latency, jitter, and packet-loss matrix.
5. `get_unlock_status` — Native/broadcast IP classification (RIPEstat) and ChatGPT / Claude / Netflix / Disney+ unlock probe results.

## Standard Triage Workflows

### 1. Daily Fleet Health Check
1. Call `list_nodes` and `get_recent_alerts` (`limit: 30`).
2. Flag: offline nodes, CPU/RAM/disk >= 80%, traffic quota >= 85%, or nodes expiring within 30 days.
3. Call `get_node_detail` only on flagged node IDs.
4. Return a compact Markdown table sorted by severity (`CRITICAL` -> `WARN` -> `OK`) with concrete next checks.

### 2. Peak-Hour Carrier Latency & Packet Loss Audit
1. Call `get_ping_matrix`.
2. Rank nodes by packet loss first, then P99 latency per carrier.
3. Highlight nodes whose route regressed or exceeded 3% loss / 180 ms latency.

### 3. Native IP & AI Unlock Verification
1. Call `get_unlock_status`.
2. Group nodes by `native` vs `broadcast` IP and report ChatGPT / Claude / Netflix availability.
3. Call out any node where an AI provider recently flipped from unlocked to blocked.

### 4. Renewal & Cost Audit
1. Call `list_nodes` and filter nodes with upcoming `expires_at`.
2. Call `get_node_detail` for each expiring node and summarize price, currency, billing cycle, and recent utilization so the operator can decide whether to renew or retire.
