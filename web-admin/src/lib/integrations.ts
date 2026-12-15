import { api, failure, send } from "./http.ts"
import type {
  BatchNodesRequest,
  BatchNodesResponse,
  DdnsRule,
  DdnsRulePayload,
  DomainWatch,
  DomainWatchPayload,
  FxRates,
  GitopsFormat,
  GitopsImportResult,
  IncidentItem,
  LatencyMatrixResponse,
  PanelUser,
  PanelUserPayload,
  PathProbeMeasurement,
  PathProbeNode,
  PathProbeRequest,
  PingTask,
  PushCheck,
  PushCheckPayload,
  PushCheckUpdatePayload,
  RemoteBackupResult,
  ReprobeNodeResponse,
  StatusPageItem,
  StatusSubscriber,
  UserRole,
} from "./types.ts"

export const jsonInit = (method: string, body?: unknown): RequestInit => ({
  method,
  body: body === undefined ? "{}" : JSON.stringify(body),
})

function unwrapList<T>(raw: unknown, ...keys: string[]): T[] {
  if (Array.isArray(raw)) return raw as T[]
  if (raw && typeof raw === "object") {
    const rec = raw as Record<string, unknown>
    for (const key of keys) if (Array.isArray(rec[key])) return rec[key] as T[]
  }
  return []
}

export const listReader = <T>(path: string, ...keys: string[]) =>
  async () => unwrapList<T>(await api<unknown>(path), ...keys)

function crudApi<T, C, U = C>(base: string, ...listKeys: string[]) {
  return {
    list: listReader<T>(base, ...listKeys),
    create: (body: C) => api<T>(base, jsonInit("POST", body)),
    update: (id: number, body: U) => api<T | void>(`${base}/${id}`, jsonInit("PUT", body)),
    remove: async (id: number): Promise<void> => {
      await api(`${base}/${id}`, { method: "DELETE" })
    },
  }
}

export const fetchLatencyMatrix = (hours = 24) => api<LatencyMatrixResponse>(`/latency-matrix?hours=${hours}`)

type PageFields = Pick<StatusPageItem, "slug" | "title" | "subtitle" | "logo_url" | "custom_domain" | "show_matrix" | "show_hardware"> & {
  node_ids: number[]
}
type Announcement = Pick<IncidentItem, "page_slug" | "title" | "severity" | "status" | "body">

export const statusPages = crudApi<StatusPageItem, PageFields & Pick<StatusPageItem, "groups" | "nodes">>(
  "/admin/status-pages", "pages", "status_pages",
)
export const incidents = crudApi<IncidentItem, Announcement & Pick<IncidentItem, "node_ids">>(
  "/admin/incidents", "incidents",
)

// Both endpoints replace the record. Retain targeting not exposed by the form.
export async function saveStatusPage({ id, groups }: Partial<StatusPageItem>, fields: PageFields) {
  const payload = { ...fields, groups, nodes: fields.node_ids }
  if (id === undefined) await statusPages.create(payload)
  else await statusPages.update(id, payload)
}

export async function saveIncident({ id, node_ids }: Partial<IncidentItem>, fields: Announcement) {
  const { page_slug, title, severity, status, body } = fields
  const payload = { page_slug, title, severity, status, body, node_ids }
  if (id === undefined) await incidents.create(payload)
  else await incidents.update(id, payload)
}

export async function fetchFxRates(): Promise<FxRates | null> {
  try {
    const payload = await api<Record<string, unknown>>("/rates")
    const rawMap = payload?.rates
    if (!rawMap || typeof rawMap !== "object") return null
    const parsed: Record<string, number> = {}
    for (const [key, val] of Object.entries(rawMap as Record<string, unknown>)) {
      const code = key.trim().toUpperCase()
      const n = typeof val === "number" ? val : typeof val === "string" ? Number(val) : NaN
      if (code && Number.isFinite(n) && n > 0) parsed[code] = n
    }
    if (!Object.keys(parsed).length) return null
    parsed.USD ??= 1
    const src = payload.source
    const source: FxRates["source"] = src === "live" || src === "cache" || src === "fallback" ? src : "live"
    return { base: "USD", rates: parsed, source }
  } catch {
    return null
  }
}

export const listPathProbeNodes = (signal?: AbortSignal) =>
  api<{ nodes: PathProbeNode[] }>("/path-probes", { signal }).then((r) => r.nodes)
export const runPathProbe = (body: PathProbeRequest, signal?: AbortSignal) =>
  api<PathProbeMeasurement>("/path-probes", { method: "POST", body: JSON.stringify(body), signal })

export const fetchPingTasks = async () => unwrapList<PingTask>(await api("/ping-tasks"), "tasks")
export const batchNodes = (body: BatchNodesRequest) => api<BatchNodesResponse>("/nodes/batch", jsonInit("POST", body))
export const reprobeNode = (id: number) => api<ReprobeNodeResponse>(`/nodes/${id}/reprobe`, jsonInit("POST"))

export async function login(password: string, username?: string, totpCode?: string): Promise<void> {
  const payload: Record<string, string> = { password }
  const user = username?.trim()
  const code = totpCode?.trim()
  if (user) payload.username = user
  if (code) payload.totp_code = code
  await api("/auth/login", jsonInit("POST", payload))
}

const usersClient = crudApi<PanelUser, { username: string; password: string; role: UserRole; allowed_groups: string }, PanelUserPayload>("/users", "users")
export const listUsers = usersClient.list
export const createUser = usersClient.create
export const updateUser = async (id: number, body: PanelUserPayload): Promise<void> => {
  await usersClient.update(id, body)
}
export const deleteUser = usersClient.remove

const watchesClient = crudApi<DomainWatch, DomainWatchPayload>("/domain-watches", "watches", "domain_watches")
export const listDomainWatches = watchesClient.list
export const createDomainWatch = watchesClient.create
export const updateDomainWatch = watchesClient.update
export const deleteDomainWatch = watchesClient.remove
export const checkDomainWatch = (id: number) => api<DomainWatch | { ok?: boolean }>(`/domain-watches/${id}/check`, jsonInit("POST"))

const pushClient = crudApi<PushCheck, PushCheckPayload, PushCheckUpdatePayload>("/push-checks", "checks", "push_checks")
export const listPushChecks = pushClient.list
export const createPushCheck = pushClient.create
export const updatePushCheck = pushClient.update
export const deletePushCheck = pushClient.remove

export function pushCheckCurl(site: string, check: Pick<PushCheck, "token" | "push_url" | "url">): string {
  const origin = site.replace(/\/$/, "")
  const raw =
    check.push_url?.trim() ||
    check.url?.trim() ||
    `${origin}/api/push/${check.token?.trim() || "<TOKEN>"}`
  const resolved = raw.startsWith("/") ? `${origin}${raw}` : raw
  return `curl -fsS "${resolved.includes("?") ? resolved : `${resolved}?status=ok`}"`
}

const shSingleQuote = (s: string) => `'${s.replace(/'/g, "'\\''")}'`

export function pushCheckE2EScript(origin: string, token: string, targetUrl = "https://www.google.com/generate_204"): string {
  const base = origin.replace(/\/$/, "")
  const raw = token.trim()
  const endpoint = /^https?:\/\//.test(raw)
    ? raw.split("?")[0]
    : raw.startsWith("/")
      ? `${base}${raw.split("?")[0]}`
      : `${base}/api/push/${raw || "<TOKEN>"}`
  const target = targetUrl.trim() || "https://www.google.com/generate_204"
  return [
    "#!/usr/bin/env bash",
    "# RustProbe 家庭→中转→落地 HTTP/TLS/Reality 端到端探测脚本（建议每 60s 执行）",
    `TARGET=${shSingleQuote(target)}`,
    `PUSH_URL=${shSingleQuote(endpoint)}`,
    '# 如需经本地代理 / Reality / Clash 出站，取消下行注释：',
    '# PROXY="socks5h://127.0.0.1:10808"',
    'CURL_ARGS=(-o /dev/null -sS --max-time 8 -w "%{http_code} %{time_total}")',
    '[ -n "${PROXY:-}" ] && CURL_ARGS+=(-x "$PROXY")',
    "",
    'OUT=$(LC_ALL=C curl "${CURL_ARGS[@]}" "$TARGET" 2>/dev/null)',
    "RC=$?",
    'CODE=$(printf "%s" "$OUT" | awk \'{print $1}\')',
    'MS=$(LC_ALL=C printf "%s" "$OUT" | awk \'{printf "%.0f", ($2 + 0) * 1000}\')',
    "",
    'if [ "$RC" -eq 0 ] && [ -n "$CODE" ] && [ "$CODE" -ge 200 ] && [ "$CODE" -lt 400 ]; then',
    '  curl -fsS --max-time 6 "${PUSH_URL}?status=ok&ping=${MS}" >/dev/null',
    "else",
    '  MSG=$([ "$RC" -ne 0 ] && echo "curl_err_${RC}" || echo "http_${CODE:-0}")',
    '  curl -fsS --max-time 6 "${PUSH_URL}?status=fail&ping=${MS:-0}&msg=${MSG}" >/dev/null',
    "fi",
    "",
    "# 1) crontab 每 60s 调度: * * * * * /usr/local/bin/rustprobe-e2e-probe.sh >/dev/null 2>&1",
    "# 2) 或使用 systemd timer (OnUnitActiveSec=60s) 定时触发上述脚本",
  ].join("\n")
}

const ddnsClient = crudApi<DdnsRule, DdnsRulePayload, Partial<DdnsRulePayload>>("/ddns-rules", "rules", "ddns_rules")
export const listDdnsRules = async (nodeId?: number) => {
  const all = await ddnsClient.list()
  return nodeId !== undefined ? all.filter((r) => r.node_id === nodeId) : all
}
export const createDdnsRule = ddnsClient.create
export const updateDdnsRule = ddnsClient.update
export const deleteDdnsRule = ddnsClient.remove
export const syncDdnsRule = (id: number) =>
  api<{ ok?: boolean; ip?: string; last_ip?: string; error?: string }>(`/ddns-rules/${id}/sync`, jsonInit("POST"))

export const checkNodeRbl = (id: number) =>
  api<{ ok?: boolean; rbl_hits?: string[]; hits?: string[]; checked_at?: number }>(`/nodes/${id}/rbl-check`, jsonInit("POST"))

const subsClient = crudApi<StatusSubscriber, never>("/admin/status-subscribers", "subscribers", "status_subscribers")
export const listStatusSubscribers = subsClient.list
export const deleteStatusSubscriber = subsClient.remove

export async function exportGitops(format: GitopsFormat): Promise<string> {
  const res = await send(`/api/admin/gitops/export?format=${encodeURIComponent(format)}`)
  if (!res.ok) throw await failure(res)
  const raw = await res.text()
  if (format === "yaml" && raw.trimStart().startsWith("{")) {
    try {
      const obj = JSON.parse(raw) as { content?: string }
      if (typeof obj.content === "string") return obj.content
    } catch {}
  }
  return raw
}

export const importGitops = (format: GitopsFormat, content: string) =>
  api<GitopsImportResult>("/admin/gitops/import", jsonInit("POST", { format, content }))

export async function getVapidPublicKey(): Promise<{ public_key: string }> {
  const r = await api<{ public_key?: string; vapid_public_key?: string; key?: string }>("/webpush/vapid-public-key")
  return { public_key: r.public_key ?? r.vapid_public_key ?? r.key ?? "" }
}

export const subscribeWebPush = (body: { scope?: string; endpoint: string; keys: { p256dh: string; auth: string } }) =>
  api<{ ok?: boolean }>("/webpush/subscribe", jsonInit("POST", { scope: "admin", ...body }))

export const testWebPush = () => api<{ ok?: boolean; sent?: number }>("/webpush/test", jsonInit("POST"))

export const scriptableEndpoint = (site: string) => `${site.replace(/\/$/, "")}/api/v1/scriptable.js`

export function buildScriptableWidget(site: string, apiKey = "rustprobe_YOUR_WIDGET_KEY", siteTitle = "RustProbe"): string {
  const origin = site.replace(/\/$/, "")
  const token = apiKey.trim() || "rustprobe_YOUR_WIDGET_KEY"
  const title = siteTitle.trim() || "RustProbe"
  return [
    "// RustProbe iOS Scriptable 桌面小组件",
    `const HUB_URL = ${JSON.stringify(origin)};`,
    `const API_KEY = ${JSON.stringify(token)};`,
    `const SITE_TITLE = ${JSON.stringify(title)};`,
    "",
    "const req = new Request(`${HUB_URL}/api/v1/widget`);",
    "req.headers = { Authorization: `Bearer ${API_KEY}` };",
    "req.timeoutInterval = 8;",
    "const data = await req.loadJSON();",
    "const nodes = Array.isArray(data.nodes) ? data.nodes : [];",
    "const online = typeof data.summary?.online === 'number' ? data.summary.online : nodes.filter((n) => n.online).length;",
    "const total = typeof data.summary?.total === 'number' ? data.summary.total : nodes.length;",
    "",
    "const w = new ListWidget();",
    "w.backgroundColor = new Color('#0f172a');",
    "w.setPadding(12, 14, 12, 14);",
    "",
    "const head = w.addText(`${data.site_name || SITE_TITLE} · ${online}/${total} 在线`);",
    "head.font = Font.boldSystemFont(13);",
    "head.textColor = new Color('#f8fafc');",
    "w.addSpacer(6);",
    "",
    "for (const n of nodes.slice(0, 4)) {",
    "  const row = w.addStack();",
    "  row.layoutHorizontally();",
    "  const dot = row.addText(n.online ? '● ' : '○ ');",
    "  dot.font = Font.systemFont(11);",
    "  dot.textColor = new Color(n.online ? '#10b981' : '#ef4444');",
    "  const name = row.addText(n.name);",
    "  name.font = Font.mediumSystemFont(11);",
    "  name.textColor = new Color('#e2e8f0');",
    "  name.lineLimit = 1;",
    "  row.addSpacer();",
    "  const cpu = n.metrics && typeof n.metrics.cpu === 'number' ? `${Math.round(n.metrics.cpu)}%` : '--';",
    "  const stat = row.addText(cpu);",
    "  stat.font = Font.monospacedSystemFont(11, 'regular');",
    "  stat.textColor = new Color('#94a3b8');",
    "  w.addSpacer(3);",
    "}",
    "",
    "if (config.runsInWidget) Script.setWidget(w);",
    "else await w.presentMedium();",
    "Script.complete();",
  ].join("\n")
}

export const triggerRemoteBackup = () => api<RemoteBackupResult>("/db/backup-remote", jsonInit("POST"))
