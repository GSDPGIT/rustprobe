import { matrixReport } from "../../../web-shared/latency.ts"
export { computeNodeHealth as computeAdminNodeHealth } from "../../../web-shared/latency.ts"
import type {
  AdminLatencyHealthSummary,
  IfaceChoice,
  LatencyMatrixResponse,
  Node,
  NodeMetricsResponse,
  PingSeries,
  PingSeriesPoint,
} from "./types.ts"

export const GIB = 1024 ** 3
export const gbOf = (base: number): number => (base === 1000 ? 1000 : 1024) ** 3

const HAN_PREFIX = /^\p{Script=Han}/u
const GREATER_CHINA = new Set(["CN", "HK", "MO"])
const VALID_IFACE = /^[A-Za-z0-9._][A-Za-z0-9._-]*$/
const IPV4_RE = /^\d+\.\d+\.\d+\.\d+$/
const LOOPBACK_V4 = /^127\.\d+\.\d+\.\d+$/
const DOTTED_NUM = /^\d+(\.\d+)*$/

const clamp = (value: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, value))

export function groupCounts(nodes: Pick<Node, "group">[]) {
  const counts = new Map<string, number>()
  for (const { group } of nodes) {
    if (group) counts.set(group, (counts.get(group) ?? 0) + 1)
  }
  return counts
}

export const groupsOf = (nodes: Pick<Node, "group">[]) => [...groupCounts(nodes).keys()]

const compareName = new Intl.Collator("zh-CN", { numeric: true }).compare

function compareLabel(a = "", b = "") {
  if (a === b) return 0
  const scriptOrder = Number(HAN_PREFIX.test(a)) - Number(HAN_PREFIX.test(b))
  return scriptOrder || compareName(a, b) || (a < b ? -1 : 1)
}

type NamedRow = Pick<Node, "id" | "name" | "group">

function compareRows(a: NamedRow, b: NamedRow) {
  if (Boolean(a.group) !== Boolean(b.group)) return a.group ? -1 : 1
  return compareLabel(a.group, b.group) || compareLabel(a.name, b.name) || a.id - b.id
}

export const byName = <T extends NamedRow>(rows: T[]) => [...rows].sort(compareRows)
export const inNameOrder = (rows: NamedRow[]) =>
  rows.every((row, i) => i === 0 || compareRows(rows[i - 1], row) <= 0)

export function keepOrder<T extends { id: number }>(ids: number[], items: T[]): T[] {
  if (!ids.length) return items
  // Remember the position and membership in the same index. New arrivals
  // between known rows follow the preceding row through a reorder.
  const starts = new Map<number, number>()
  for (const id of ids) starts.set(id, -1)
  let first = -1
  let last = -1
  items.forEach(({ id }, index) => {
    if (!starts.has(id)) return
    if (first === -1) first = index
    last = index
    starts.set(id, index)
  })
  if (first === -1) return items
  const ordered = items.slice(0, first)
  for (const id of ids) {
    let i = starts.get(id) ?? -1
    if (i < 0) continue
    ordered.push(items[i++])
    while (i <= last && !starts.has(items[i].id)) ordered.push(items[i++])
  }
  return ordered.concat(items.slice(last + 1))
}

export function moveIdToRank(ids: number[], id: number, targetRank: number): number[] | null {
  if (!Number.isFinite(targetRank) || ids.length === 0) return null
  const currentIdx = ids.indexOf(id)
  if (currentIdx < 0) return null
  const destIdx = clamp(Math.round(targetRank) - 1, 0, ids.length - 1)
  if (destIdx === currentIdx) return null
  const reordered = [...ids]
  reordered.splice(currentIdx, 1)
  reordered.splice(destIdx, 0, id)
  return reordered
}

export function inGroup<T extends Pick<Node, "group">>(nodes: T[], filter: string): T[] {
  if (filter === "all") return nodes
  const target = filter === "none" ? "" : filter.slice(1)
  return nodes.filter((node) => (node.group ?? "") === target)
}

export function isDomesticOrHkNode(node: Pick<Node, "country" | "country_pin">): boolean {
  const picked = node.country_pin?.trim() || node.country || ""
  return GREATER_CHINA.has(picked.trim().toUpperCase())
}

export function selectionState(rows: readonly { id: number }[], chosen: ReadonlySet<number>) {
  if (!chosen.size || !rows.length) return "none"
  const first = chosen.has(rows[0].id)
  for (let i = 1; i < rows.length; i++) {
    if (chosen.has(rows[i].id) !== first) return "partial"
  }
  return first ? "all" : "none"
}

// Preserve insertion order for status pages, including temporarily absent
// IDs. A redundant selection need not invalidate the whole picker.
export function changeSelection(current: Set<number>, rows: readonly (number | { id: number })[], on: boolean) {
  let updated = current
  for (const row of rows) {
    const id = typeof row === "number" ? row : row.id
    if (updated.has(id) === on) continue
    if (updated === current) updated = new Set(current)
    if (on) updated.add(id)
    else updated.delete(id)
  }
  return updated
}

// Preserve server order in the baseline, including members temporarily absent
// from the list. Only newly discovered IDs qualify for automatic assignment.
export function assignment(base: number[], roster?: { id: number }[]) {
  const seen = roster && new Set(roster.map((item) => item.id))
  return { base, seen, chosen: new Set(base) }
}

export function matchingIds(rows: { id: number }[], members: Set<number>, present: boolean) {
  const ids: number[] = []
  for (const { id } of rows) {
    if (members.has(id) === present) ids.push(id)
  }
  return ids
}

export function withArrivals(
  state: ReturnType<typeof assignment>,
  rows: { id: number }[],
  autoJoin: boolean,
) {
  const { seen, base, chosen } = state
  if (!seen) return state
  const fresh = matchingIds(rows, seen, false)
  if (!fresh.length) return state
  return {
    seen: changeSelection(seen, fresh, true),
    base: autoJoin ? base.concat(fresh) : base,
    chosen: autoJoin ? changeSelection(chosen, fresh, true) : chosen,
  }
}

export function changes<T extends object>(initial: T, values: Partial<T>): Partial<T> {
  const diff: Partial<T> = {}
  for (const [k, v] of Object.entries(values) as [keyof T, T[keyof T]][]) {
    if (v !== initial[k]) diff[k] = v
  }
  return diff
}

export function normalizeGroupsCsv(raw: string | string[] | undefined): string {
  const tokens = Array.isArray(raw) ? raw : (raw ?? "").split(",")
  return [...new Set(tokens.map((item) => item.trim()).filter(Boolean))].join(",")
}

export function trafficCorrection(
  pristine: Record<string, string>,
  typed: Record<string, string>,
  gb: number,
): Record<string, number> {
  const patch: Record<string, number> = {}
  for (const [field, value] of Object.entries(changes(pristine, typed))) {
    if (value !== undefined && String(value).trim() !== "") {
      patch[field] = Math.round(Number(value) * gb)
    }
  }
  return patch
}

export function shortAddress(address: string): string {
  if (address.length <= 22) return address
  const segments = [...address.matchAll(/[^:]+/g)]
  if (segments.length < 5) return address
  const leftEnd = segments[1].index! + segments[1][0].length
  const rightStart = segments[segments.length - 2].index!
  return `${address.slice(0, leftEnd)}…${address.slice(rightStart)}`
}

// Parse one candidate once: the UI needs both the canonical public
// installation site and the independent local-tunnel exception.
function classifySite(input: string) {
  let url: URL
  try {
    url = new URL(input)
  } catch {
    return { local: false, publicSite: "" }
  }
  const { protocol, hostname: host, username, password, pathname, search, hash } = url
  const localhost = host === "localhost" || host.endsWith(".localhost")
  const local = (protocol === "https:" || protocol === "http:") &&
    (localhost || host === "[::1]" || LOOPBACK_V4.test(host))
  const allowed = protocol === "https:" && !localhost && !IPV4_RE.test(host) && !host.startsWith("[") &&
    !username && !password && pathname === "/" && !search && !hash
  return { local, publicSite: allowed ? url.origin : "" }
}

export const provisioningSite = (site: string) => classifySite(site).publicSite
export const loopbackOrigin = (origin: string) => classifySite(origin).local

export const provisionRefusal = (origin: string, site: string) => {
  if (site && !provisioningSite(site)) return "hub 的 --site 不是 https 域名，改正后才能添加或安装节点。"
  const { local, publicSite } = classifySite(origin)
  if (publicSite || (local && site)) return ""
  return local ? "从隧道或回环地址进面板时，要给 hub 加 --site 指定节点可达的 https 域名。"
    : "请通过 HTTPS 域名访问面板后添加或安装节点。"
}

// An entire rollout compares against the same target version.
function versionCheck(latest: string) {
  const target = DOTTED_NUM.test(latest) ? latest.split(".").map(Number) : null
  return (current: string) => {
    if (!current || !latest || current === latest) return false
    if (!target || !DOTTED_NUM.test(current)) return true
    const parts = current.split(".")
    for (let i = 0; i < Math.max(target.length, parts.length); i++) {
      const actual = Number(parts[i] ?? 0)
      const wanted = target[i] ?? 0
      if (actual !== wanted) return actual < wanted
    }
    return false
  }
}

export const behind = (current: string, latest: string) => versionCheck(latest)(current)

export function outdatedAgents<T extends { agent_version: string }>(nodes: T[], latest: string) {
  const stale = versionCheck(latest)
  return nodes.filter(n => stale(n.agent_version))
}

const splitIfaces = (csv: string) => csv.split(",").map(s => s.trim()).filter(Boolean)
type InterfaceIssue = { list: keyof IfaceChoice; name: string }

export function compileIfaces(choice: IfaceChoice): { error?: InterfaceIssue; spec: string | null } {
  const only = splitIfaces(choice.only)
  const skip = splitIfaces(choice.skip)
  const invalid = (part: string) => !VALID_IFACE.test(part)
  const included = only.find(invalid)
  if (included) return { error: { list: "only", name: included }, spec: null }
  const excluded = skip.find(invalid)
  if (excluded) return { error: { list: "skip", name: excluded }, spec: null }
  return { spec: only.concat(skip.map(name => `-${name}`)).join(",") }
}

export const badIfaceName = (choice: IfaceChoice) => compileIfaces(choice).error
export const ifaceSpec = (choice: IfaceChoice) => compileIfaces(choice).spec

export const ifaceChoice = (spec: string): IfaceChoice => {
  const lists = { only: [] as string[], skip: [] as string[] }
  for (const name of splitIfaces(spec)) {
    if (name.startsWith("-")) lists.skip.push(name.slice(1))
    else lists.only.push(name)
  }
  return { only: lists.only.join(","), skip: lists.skip.join(",") }
}

export const currentIface = ({ metrics }: Pick<Node, "metrics">) => metrics ? metrics.iface ?? "" : undefined

// Keep the stream signature and its input type on one field list. join()
// treats missing optional text as empty, and stringifies watch arrays as CSV.
const staticColumns = [
  "id", "name", "public", "online", "agent_version", "group", "country",
  "ip", "ipv4", "ipv6", "ipv4_pin", "ipv6_pin", "notify",
  "mute_until", "watch_targets", "probe_extra",
] as const

export function staticNodeKey(node: Pick<Node, (typeof staticColumns)[number]>): string {
  return staticColumns.map((field) => {
    if (field === "public" || field === "online") return Number(node[field])
    if (field === "notify") return Number(Boolean(node.notify))
    if (field === "mute_until" || field === "probe_extra") return node[field] ?? 0
    return node[field]
  }).join("\u001f")
}

export function normalizePingSeries(
  res: Pick<NodeMetricsResponse, "ping" | "probes" | "pings">,
): PingSeries[] {
  if (!Array.isArray(res.ping) || !res.ping.length) return Array.isArray(res.pings) ? res.pings : []

  const series = new Map<number, PingSeries & { points: PingSeriesPoint[] }>()
  for (const { task_id: id, ts, latency, loss } of res.ping) {
    let group = series.get(id)
    if (!group) {
      const name = res.probes?.[String(id)] ?? `探测 ${id}`
      group = { id, task_id: id, name, points: [] }
      series.set(id, group)
    }
    group.points.push({ ts, latency, loss })
  }
  for (const { points } of series.values()) points.sort((a, b) => a.ts - b.ts)
  return [...series.values()]
}

export function summarizeLatencyHealth(
  nodes: readonly Node[],
  matrix: LatencyMatrixResponse | null,
): AdminLatencyHealthSummary {
  if (!matrix || matrix.tasks.length === 0 || nodes.length === 0) {
    return { fleetAvgScore: null, items: [], lowestScore: [], topJitter: [], topLoss: [] }
  }
  const taskIds = matrix.tasks.map((t) => t.id)
  const cellsByNode = new Map(matrix.nodes.map((row) => [row.node_id, row.cells]))

  const { overview } = matrixReport(nodes, cellsByNode, taskIds)
  return {
    ...overview,
    lowestScore: overview.items
      .filter((e) => e.health.score < 85)
      .sort((a, b) => a.health.score - b.health.score)
      .slice(0, 3),
  }
}
