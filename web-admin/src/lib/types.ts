export type Source = "manual" | "interface" | "exit" | "connection"
export type UserRole = "admin" | "operator" | "viewer"
export type PingKind = "tcp" | "http" | "icmp"
export type NotifyChannelKind = "telegram" | "bark" | "feishu" | "dingtalk" | "wecom" | "discord" | "webhook"
export type IncidentSeverity = "info" | "warning" | "maintenance" | "critical"
export type IncidentStatus = "investigating" | "identified" | "monitoring" | "scheduled" | "resolved"
export type DdnsProvider = "cloudflare" | "dnspod" | "aliyun" | "webhook"
export type DdnsIpMode = "ipv4" | "ipv6" | "both"
export type GitopsFormat = "yaml" | "json"
export type BatchAction = "delete" | "set_public" | "set_group" | "set_notify" | "set_billing" | "set_mute" | "bind_ping_tasks" | "unbind_ping_tasks" | "reprobe"

export interface DiskMount { mount: string; fs: string; total: number; used: number }
export interface ContainerInfo { name: string; image?: string; state: string; status?: string; cpu?: number; mem?: number }
export interface GpuInfo { name: string; util: number; mem_used: number; mem_total: number; temp?: number; power_w?: number }
export interface SmartInfo { device: string; model: string; health: "ok" | "warn" | "crit"; temp?: number; wear_pct?: number; power_hours?: number }
export interface RouteInfo { carrier: string; detail: string; line: string; rtt_ms?: number | null }
export interface ServiceStatus { detail: string; kind: string; name: string; ok: boolean; target: string }
export interface UnlockInfo { region: string; service: string; status: "ok" | "org" | "no" | string }
export interface PveInfo { lxc_running: number; lxc_total: number; qemu_running: number; qemu_total: number }
export interface UpsInfo { charge_pct: number; load_pct: number; power_w: number; runtime_secs: number; status: string }
export interface ZfsPool { alloc: number; health: string; name: string; size: number }

export interface Metrics {
  iface?: string; uptime: number; cpu: number; cpu_steal?: number; cpu_iowait?: number; load: [number, number, number]
  mem_total: number; mem_used: number; mem_cached?: number; swap_total: number; swap_used: number
  disk_total: number; disk_used: number; disk_read?: number; disk_write?: number; disks?: DiskMount[]; temp?: number
  containers_running?: number; containers_total?: number; containers?: ContainerInfo[]; gpus?: GpuInfo[]; oom_kills?: number
  pve?: PveInfo | null; routes?: RouteInfo[]; services?: ServiceStatus[]; smart?: SmartInfo[]
  ssh_failed?: number | null; ssh_status?: "file" | "journal" | "unavailable"; unlocks?: UnlockInfo[]; ups?: UpsInfo | null; zfs?: ZfsPool[]
  net_rx: number; net_tx: number; total_rx: number; total_tx: number; month_rx: number; month_tx: number; tcp: number; udp: number; procs: number
}

export interface Node {
  last_seen?: number
  id: number; name: string; public: boolean; online: boolean; last_seen_ago: number | null; metrics: Metrics | null
  mute_until?: number; sla_30d?: number | null; uptime_bars?: number[] | null
  os: string; kernel: string; arch: string; virt: string; cpu_name: string; cpu_cores: number
  mem_total: number; swap_total: number; disk_total: number; agent_version: string
  price: number; currency: string; billing_cycle: string; expires_at: string | null; expires_in: number | null
  traffic_limit: number; traffic_base: number; traffic_mode: string; traffic_reset_day: number; traffic_reset_time?: number; billing_timezone?: string
  total_rx: number; total_tx: number; month_rx: number; month_tx: number; month_used: number; month_start: string
  hostname?: string; country: string; group?: string; country_pin?: string; country_auto?: string
  ip?: string; ipv4?: string; ipv6?: string; ipv4_pin?: string; ipv6_pin?: string
  addresses?: { address: string; source: Source }[]; ipv4_auto?: string; ipv6_auto?: string; interval?: number | null
  remark?: string; public_remark?: string; notify?: boolean; watch_targets?: string | string[]
  probe_extra?: number; net_diag?: string; rbl_hits?: string[]; rbl_checked_at?: number
}

export interface Me {
  authed: boolean; role?: UserRole; username?: string; allowed_groups?: string[]
  github?: boolean; github_enabled?: boolean; totp_enabled?: boolean; passkey_enabled?: boolean
  oidc_enabled?: boolean; oidc_name?: string; site_name: string; public_page: boolean; site: string
}

export interface PingTask {
  id: number; name: string; target: string; interval: number; kind?: PingKind
  expect_code?: number; expect_keyword?: string; last_cert_days?: number | null; last_status?: number | null; last_jitter?: number | null
  nodes: number[]; auto_join: boolean; card_pin?: boolean; chain?: string
}

export interface MetricPoint {
  ts: number; minutes?: number; cpu: number; cpu_max?: number; cpu_steal?: number; temp?: number
  mem_used: number; swap_used: number; disk_used: number; disk_read?: number; disk_write?: number
  net_rx: number; net_tx: number; net_rx_max?: number; net_tx_max?: number; tcp?: number; udp?: number; procs?: number
}

export interface PingSeriesPoint { ts: number; latency?: number | null; avg?: number | null; ms?: number | null; loss?: number }
export interface PingSeries { id?: number; task_id?: number; name: string; target?: string; kind?: PingKind; points?: PingSeriesPoint[]; records?: PingSeriesPoint[] }
export interface NodePingPoint { ts: number; task_id: number; latency: number | null; loss?: number }
export interface NodeMetricsResponse { metrics: MetricPoint[]; ping?: NodePingPoint[]; probes?: Record<string, string>; loss?: Record<string, number>; step?: number; pings?: PingSeries[] }
export interface LatencyMatrixCell { latest: number | null; avg: number | null; loss: number; jitter?: number | null }
export interface LatencyMatrixResponse {
  hours: number
  tasks: { id: number; name: string; kind: PingKind; cert_days: number | null; last_status: number | null; last_jitter?: number | null }[]
  nodes: { node_id: number; cells: Record<string, LatencyMatrixCell> }[]
}

export interface AdminNodeHealth { score: number; avgMs: number | null; avgJitter: number; avgLoss: number; validCount: number; totalCount: number }
export interface AdminLatencyHealthSummary {
  fleetAvgScore: number | null
  items: { node: Node; health: AdminNodeHealth }[]
  lowestScore: { node: Node; health: AdminNodeHealth }[]
  topJitter: { node: Node; health: AdminNodeHealth }[]
  topLoss: { node: Node; health: AdminNodeHealth }[]
}

export type BatchNodesRequest =
  | { ids: number[]; action: "delete" }
  | { ids: number[]; action: "set_public"; public: boolean }
  | { ids: number[]; action: "set_group"; group: string }
  | { ids: number[]; action: "set_notify"; notify: boolean }
  | { ids: number[]; action: "set_billing"; billing_cycle: string; currency: string }
  | { ids: number[]; action: "set_mute"; mute_until: number }
  | { ids: number[]; action: "bind_ping_tasks"; task_ids: number[] }
  | { ids: number[]; action: "unbind_ping_tasks"; task_ids: number[] }
  | { ids: number[]; action: "reprobe" }

export interface BatchNodesResponse { ok?: boolean; affected?: number; rir_updated?: number; agent_notified?: number }
export interface ReprobeNodeResponse { ok: boolean; ip_rir_country: string; agent_notified: boolean }
export interface NotifyChannel { id: number; name: string; kind: NotifyChannelKind; target: string; secret_set: boolean; groups: string; events: string; enabled: boolean }
export interface NotifyChannelPayload { name: string; kind: NotifyChannelKind; target: string; secret?: string; clear_secret?: boolean; groups: string; events: string; enabled: boolean }
export interface PasskeyItem { id: number; name: string; created_at: number; last_used?: number | null }
export interface OpsProcess { pid: number; name: string; cpu: number; mem: number }
export interface OpsPort { proto: string; local: string; pid: number; name: string }
export interface OpsExecResponse { req_id?: string; ok: boolean; status?: "not_dispatched" | "unknown" | "finished" | "rejected"; error: string; data?: { processes?: OpsProcess[]; ports?: OpsPort[]; message?: string } }
export interface OpsBatchItemResult { node_id: number; ok: boolean; error?: string; data?: { message?: string } }

export interface StatusPageItem { id: number; slug: string; title: string; subtitle: string; logo_url: string; custom_domain?: string; groups?: string; node_ids?: number[]; nodes?: number[]; show_hardware: boolean; show_matrix: boolean; created_at?: number }
export interface StatusSubscriber { id: number; page_slug: string; kind: string; target_mask: string; created_at: number }
export interface IncidentItem { id: number; node_ids?: number[]; page_slug: string; title: string; severity: IncidentSeverity; status: IncidentStatus; body: string; created_at: number; updated_at?: number; resolved_at?: number | null }
export interface AlertLogItem { id: number; created_at: number; event: string; node_name: string; channel_id: number | null; channel_name: string; channel_kind: string; title: string; message: string; status: string; http_code: number | null; error_msg: string }
export interface ApiKeyItem { id: number; name: string; prefix: string; scopes: string; created_at: number; last_used_at?: number | null }
export interface PanelUser { id: number; username: string; role: UserRole; allowed_groups: string | string[]; created_at: number; last_login_at?: number }
export interface PanelUserPayload { username?: string; password?: string; role: UserRole; allowed_groups: string }
export interface DomainWatchPayload { name: string; domain: string; port: number; expect_dns: string; interval_secs: number; alert_days: number }
export interface DomainWatch extends DomainWatchPayload { id: number; domain_days?: number | null; cert_days?: number | null; chain_ok?: boolean | number | null; dns_ok?: boolean | number | null; resolved_ips?: string; last_error?: string; last_check_at?: number; created_at?: number }
export interface PushMonitorPayload { name: string; group_name?: string; interval_secs: number; grace_secs: number; notify?: boolean; public?: boolean; node_id?: number | null; chain?: string; alert_after?: number }
export interface PushMonitorUpdatePayload extends Partial<Omit<PushMonitorPayload, "name">> { name: string }
export interface PushMonitor extends PushMonitorPayload { id: number; token?: string; push_url?: string; url?: string; last_push_at: number; last_status: string; last_ping_ms?: number | null; last_msg?: string; down_since?: number; created_at?: number; fail_streak?: number }
export interface DdnsRulePayload { node_id: number; provider: DdnsProvider; zone_id: string; record_name: string; token?: string; ip_mode: DdnsIpMode; enabled: boolean }
export interface DdnsRule { id: number; node_id: number; provider: DdnsProvider; zone_id: string; record_name: string; token_set?: boolean; ip_mode: DdnsIpMode; last_ip: string; last_sync_at: number; last_error: string; enabled: boolean | number; created_at?: number }
export interface GitopsImportResult { ok: boolean; applied?: Record<string, number> }
export interface DbInfo { path: string; size: number; wal: number; free: number; oldest_ago: number | null; retention: number; rows: Record<string, number>; metric_chunks?: number; tsdb_compact?: boolean }
export interface RemoteBackupResult { ok: boolean; bytes?: number; target?: string; filename?: string; sha256?: string; uploaded_at?: number; message?: string }
export interface ConfigField { key: string; type: "string" | "text" | "number" | "boolean" | "select"; label?: string; help?: string; default: unknown; options?: { value: string; label?: string }[]; min?: number; max?: number; step?: number }
export interface ConfigTitle { type: "title"; label: string }
export interface IfaceChoice { only: string; skip: string }
export interface FxRates { base: "USD"; rates: Record<string, number>; source: "live" | "cache" | "fallback" }
export interface PathProbeTarget { id: string; download: boolean }
export interface PathProbeNode { id: number; name: string; alias: string; targets: PathProbeTarget[] }
export interface PathProbeRequest { nodes: number[]; target: string; mode: "latency" | "download" }
export interface PathProbeMeasurement { end_to_end_us: number | null; exit_rtt_us: number | null; bytes: number | null; elapsed_us: number | null; error: string | null }
