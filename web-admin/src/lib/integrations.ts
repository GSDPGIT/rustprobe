import { readJson } from "./textInput.ts"
import { checkedRegistration } from "../../../web-shared/pushSubscription.ts"
import { api, checked } from "./http.ts"
import type * as Contract from "./types.ts"

export const jsonInit = (method: string, body?: unknown): RequestInit => ({
  method,
  body: body === undefined ? "{}" : JSON.stringify(body),
})

function unwrapList<T>(raw: unknown, ...keys: string[]): T[] {
  if (Array.isArray(raw)) return raw as T[]
  const record = raw && typeof raw === "object" ? raw as Record<string, unknown> : {}
  const key = keys.find(name => Array.isArray(record[name]))
  return key === undefined ? [] : record[key] as T[]
}

export const listReader = <T>(path: string, ...keys: string[]) =>
  async () => unwrapList<T>(await api<unknown>(path), ...keys)

export type LogEntry = Contract.AlertLogItem & { revision: string }

export async function readAlertLogs(): Promise<LogEntry[]> {
  const { logs, revision } = await api<{ logs: Contract.AlertLogItem[]; revision: string }>("/notify-logs", { cache: "no-store" })
  if (!Array.isArray(logs) || typeof revision !== "string" || !revision) throw Error("告警日志版本缺失，请确认 Hub 已更新")
  return logs.map(row => ({ ...row, revision }))
}

export function retryAlertLog({ id, revision }: Pick<LogEntry, "id" | "revision">) {
  return api(`/notify-logs/${id}/retry?revision=${encodeURIComponent(revision)}`, jsonInit("POST"))
}

export function clearAlertLogs({ id, oldest, revision }: { id: number; oldest: number; revision: string }) {
  return api(`/notify-logs?oldest=${oldest}&through=${id}&revision=${encodeURIComponent(revision)}`, { method: "DELETE" })
}

const crudApi = <T, C, U = C>(base: string, ...listKeys: string[]) => ({
    list: listReader<T>(base, ...listKeys),
    create: (body: C) => api<T>(base, jsonInit("POST", body)),
    update: (id: number, body: U) => api<T | void>(`${base}/${id}`, jsonInit("PUT", body)),
    remove: async (id: number): Promise<void> => {
      await api(`${base}/${id}`, { method: "DELETE" })
    },
  })

export const fetchLatencyMatrix = (hours = 24) => api<Contract.LatencyMatrixResponse>(`/latency-matrix?hours=${hours}`)

type PageFields = Pick<Contract.StatusPageItem, "slug" | "title" | "subtitle" | "logo_url" | "custom_domain" | "show_matrix" | "show_hardware"> & {
  node_ids: number[]
}
type Announcement = Pick<Contract.IncidentItem, "page_slug" | "title" | "severity" | "status" | "body"> & { page_id?: number }

const pageRecords = crudApi<Contract.StatusPageItem, PageFields & Pick<Contract.StatusPageItem, "groups" | "nodes">>(
  "/admin/status-pages", "pages", "status_pages",
)
const incidentRecords = crudApi<Contract.IncidentItem, Announcement & Pick<Contract.IncidentItem, "node_ids">>(
  "/admin/incidents", "incidents",
)

function reviewedVersion(item: { revision?: string }, label: string) {
  if (typeof item.revision !== "string" || !/^[a-f0-9]{64}$/.test(item.revision)) throw Error(`${label}版本缺失，请确认 Hub 已更新并刷新列表`)
  return item.revision
}

// A missing or malformed response is not an empty list of publishing scopes.
function reviewedList<T extends { id: number }>(path: string, keys: string[], scope: "slug" | "page_slug", label: string) {
  const required = scope === "slug" ? ["subtitle", "logo_url"] : ["body", "severity", "status"]
  const flags = scope === "slug" ? ["show_hardware", "show_matrix"] : []
  return async (): Promise<T[]> => {
    const data = await api<Record<string, unknown>>(path, { cache: "no-store" })
    const key = keys.find(key => Array.isArray(data?.[key]))
    const items = Array.isArray(data) ? data : key && data[key]
    const ids = new Set<number>()
    if (!Array.isArray(items)) throw Error(`未收到${label}列表`)
    for (const item of items) {
      if (!Number.isSafeInteger(item?.id) || item.id <= 0 || ids.has(item.id) || typeof item.title !== "string" ||
          typeof item[scope] !== "string" || (scope === "slug" && !item.slug.trim())) {
        throw Error(`${label}列表数据不完整或编号重复`)
      }
      const nodes = item.node_ids === undefined ? item.nodes : item.node_ids
      // The page editor sends an explicit selection. Missing scope must
      // never be silently converted into an empty (all public) selection.
      if (required.some(key => typeof item[key] !== "string") || flags.some(key => typeof item[key] !== "boolean") ||
          (scope === "slug" && nodes === undefined) ||
          (nodes !== undefined && (!Array.isArray(nodes) || nodes.some(id => !Number.isSafeInteger(id) || id <= 0)))) {
        throw Error(`${label}列表缺少有效的内容或展示设置`)
      }
      ids.add(item.id)
    }
    return items
  }
}

export const statusPages = {
  list: reviewedList<Contract.StatusPageItem>("/admin/status-pages", ["pages", "status_pages"], "slug", "状态页"),
  async remove(item: Contract.StatusPageItem) {
    await api(`/admin/status-pages/${item.id}?revision=${reviewedVersion(item, "状态页")}`, { method: "DELETE" })
  },
}

export const incidents = {
  list: reviewedList<Contract.IncidentItem>("/admin/incidents", ["incidents"], "page_slug", "公告"),
  async remove(item: Contract.IncidentItem) {
    await api(`/admin/incidents/${item.id}?revision=${reviewedVersion(item, "公告")}`, { method: "DELETE" })
  },
}

// Both endpoints replace the record. Retain targeting not exposed by the form.
export async function saveStatusPage(initial: Partial<Contract.StatusPageItem>, fields: PageFields) {
  const { id, groups } = initial
  const base_revision = id === undefined ? undefined : reviewedVersion(initial, "状态页")
  const payload = { ...fields, groups, nodes: fields.node_ids, base_revision }
  if (id === undefined) await pageRecords.create(payload)
  else await pageRecords.update(id, payload)
}

export async function saveIncident(initial: Partial<Contract.IncidentItem>, fields: Announcement) {
  const { id, node_ids } = initial
  const { page_slug, page_id, title, severity, status, body } = fields
  const base_page_slug = id === undefined ? undefined : initial.page_slug
  const base_revision = id === undefined ? undefined : reviewedVersion(initial, "公告")
  const payload = { page_slug, page_id, base_page_slug, base_revision, title, severity, status, body, node_ids }
  if (id === undefined) await incidentRecords.create(payload)
  else await incidentRecords.update(id, payload)
}

export const fetchFxRates = () =>
  api<Record<string, unknown>>("/rates").then((payload): Contract.FxRates | null => {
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
    const source: Contract.FxRates["source"] = src === "live" || src === "cache" || src === "fallback" ? src : "live"
    return { base: "USD", rates: parsed, source }
  }).catch(() => null)

export const listPathProbeNodes = (signal?: AbortSignal) =>
  api<{ nodes: Contract.PathProbeNode[] }>("/path-probes", { signal }).then((r) => r.nodes)
export const runPathProbe = (body: Contract.PathProbeRequest, signal?: AbortSignal) =>
  api<Contract.PathProbeMeasurement>("/path-probes", { method: "POST", body: JSON.stringify(body), signal })

export const fetchPingTasks = listReader<Contract.PingTask>("/ping-tasks", "tasks")
export const batchNodes = (body: Contract.BatchNodesRequest) => api<Contract.BatchNodesResponse>("/nodes/batch", jsonInit("POST", body))
export const reprobeNode = (id: number) => api<Contract.ReprobeNodeResponse>(`/nodes/${id}/reprobe`, jsonInit("POST"))

export async function login(password: string, username?: string, totpCode?: string): Promise<void> {
  const payload: Record<string, string> = { password }
  const user = username?.trim()
  const code = totpCode?.trim()
  if (user) payload.username = user
  if (code) payload.totp_code = code
  await api("/auth/login", jsonInit("POST", payload))
}

const usersClient = crudApi<Contract.PanelUser, { username: string; password: string; role: Contract.UserRole; allowed_groups: string }, Contract.PanelUserPayload>("/users", "users")
export const listUsers = usersClient.list
export const createUser = usersClient.create
export const updateUser = async (id: number, body: Contract.PanelUserPayload): Promise<void> => {
  await usersClient.update(id, body)
}
export const deleteUser = usersClient.remove

export const {
  list: listDomainWatches,
  create: createDomainWatch,
  update: updateDomainWatch,
  remove: deleteDomainWatch,
} = crudApi<Contract.DomainWatch, Contract.DomainWatchPayload>("/domain-watches", "watches", "domain_watches")
export const checkDomainWatch = (id: number) => api<Contract.DomainWatch | { ok?: boolean }>(`/domain-watches/${id}/check`, jsonInit("POST"))

export const {
  list: listPushChecks,
  create: createPushCheck,
  update: updatePushCheck,
  remove: deletePushCheck,
} = crudApi<Contract.PushCheck, Contract.PushCheckPayload, Contract.PushCheckUpdatePayload>("/push-checks", "checks", "push_checks")

const ddnsClient = crudApi<Contract.DdnsRule, Contract.DdnsRulePayload, Partial<Contract.DdnsRulePayload>>("/ddns-rules", "rules", "ddns_rules")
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

export async function listStatusSubscribers(): Promise<Contract.StatusSubscriber[]> {
  const data = await api<{ subscribers?: unknown; status_subscribers?: unknown }>("/admin/status-subscribers", { cache: "no-store" })
  const rows = Array.isArray(data) ? data : data?.subscribers ?? data?.status_subscribers
  const ids = new Set<number>()
  if (!Array.isArray(rows)) throw Error("未收到访客订阅列表")
  return rows.map(row => {
    if (!Number.isSafeInteger(row?.id) || row.id < 1 || ids.has(row.id) ||
        typeof row.page_slug !== "string" || typeof row.kind !== "string" ||
        typeof row.target_mask !== "string" || !Number.isSafeInteger(row.created_at)) {
      throw Error("访客订阅列表不完整或出现重复编号")
    }
    ids.add(row.id)
    // Old hubs may include part of the delivery path in the stored mask.
    let target_mask = "••••"
    try {
      const url = new URL(row.target_mask)
      if (url.protocol === "https:" || url.protocol === "http:") target_mask = url.origin + "/••••"
    } catch { /* Keep unrecognized destinations hidden. */ }
    const { id, page_slug, kind, created_at, revision } = row
    return { id, page_slug, kind, created_at, revision, target_mask }
  })
}
export async function deleteStatusSubscriber(item: Contract.StatusSubscriber) {
  await api(`/admin/status-subscribers/${item.id}?revision=${reviewedVersion(item, "订阅")}`, { method: "DELETE" })
}

export async function exportGitops(format: Contract.GitopsFormat): Promise<string> {
  const res = await checked(`/admin/gitops/export?format=${encodeURIComponent(format)}`)
  const raw = await res.text()
  if (format === "yaml" && raw.trimStart().startsWith("{")) {
    const obj = readJson(raw)
    if (obj && typeof obj === "object" && "content" in obj && typeof obj.content === "string") return obj.content
  }
  return raw
}

export const importGitops = (format: Contract.GitopsFormat, content: string) =>
  api<Contract.GitopsImportResult>("/admin/gitops/import", jsonInit("POST", { format, content }))

export async function getVapidPublicKey(): Promise<{ public_key: string }> {
  const r = await api<{ public_key?: string; vapid_public_key?: string; key?: string }>("/webpush/vapid-public-key")
  return { public_key: r.public_key ?? r.vapid_public_key ?? r.key ?? "" }
}

export async function subscribeWebPush(body: { scope?: string; endpoint: string; keys: { p256dh: string; auth: string } }) {
  const receipt = await api<{ ok?: boolean }>("/webpush/subscribe", jsonInit("POST", { scope: "admin", ...body }))
  checkedRegistration(receipt)
  return receipt
}

export async function testWebPush() {
  const receipt = await api<{ ok?: boolean; sent?: number; error?: string }>("/webpush/test", jsonInit("POST"))
  if (receipt?.ok !== true || receipt.error || !Number.isSafeInteger(receipt.sent) || !receipt.sent || receipt.sent < 1) {
    throw new Error("未能确认测试通知已投递，请检查设备订阅")
  }
  return receipt
}

export const triggerRemoteBackup = () => api<Contract.RemoteBackupResult>("/db/backup-remote", jsonInit("POST"))
