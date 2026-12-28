import { readUrl } from "./textInput.ts"
import { matrixReport } from "../../../web-shared/latency.ts"
import { capacityPercent, mountCoverage } from "../../../web-shared/storage.ts"
export { capacityPercent }
export { computeNodeHealth as computeAdminNodeHealth } from "../../../web-shared/latency.ts"
import type * as Contract from "./types.ts"

export const gbOf = (base: number): number => (base === 1000 ? 1000 : 1024) ** 3
export const GIB = gbOf(1024)

export function displayMounts(disks?: Contract.DiskMount[]) {
  const rows = Array.isArray(disks) ? disks.filter(d =>
    typeof d?.mount === "string" && d.mount.length > 0 && typeof d.fs === "string"
  ) : []
  return { rows, partial: disks != null && (!Array.isArray(disks) || rows.length !== disks.length) }
}

export function highestDiskUsage(m: Pick<Contract.Metrics, "disk_total" | "disk_used" | "disks">) {
  let peak = capacityPercent(m.disk_used, m.disk_total)
  if (peak === 100 || !Array.isArray(m.disks)) return peak
  for (const disk of m.disks) {
    if (!disk) continue
    const pct = capacityPercent(disk.used, disk.total)
    if (pct !== undefined && (peak === undefined || pct > peak)) peak = pct
    if (peak === 100) break
  }
  return peak
}

export function diskListSummary(shown: number, count?: number) {
  if (!shown) return { label: "磁盘总量", note: "" }
  const label = `磁盘与挂载分区 (${shown})`
  const coverage = mountCoverage(shown, count)
  if (!coverage) return { label, note: "" }
  if (coverage.count === null) {
    return { label, note: "已达到代理上报上限，部分分区可能未列出。" }
  }
  return {
    label: `磁盘与挂载分区 (${shown} / ${count})`,
    note: coverage.sampled
      ? "按名称显示前 15 个分区，最后一项为其余分区中使用率最高的一个。总量包含未列出的分区。"
      : "分区明细不完整。",
  }
}

const HAN_PREFIX = /^\p{Script=Han}/u
const GREATER_CHINA = new Set(["CN", "HK", "MO"])
const VALID_IFACE = /^[A-Za-z0-9._][A-Za-z0-9._-]*$/
const IPV4_RE = /^\d+\.\d+\.\d+\.\d+$/
const LOOPBACK_V4 = /^127\.\d+\.\d+\.\d+$/
const DOTTED_NUM = /^\d+(\.\d+)*$/

const clamp = (value: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, value))

export { groupCounts, groupsOf } from "../../../web-shared/groups.ts"

const compareName = new Intl.Collator("zh-CN", { numeric: true }).compare

function compareLabel(a = "", b = "") {
  if (a === b) return 0
  const scriptOrder = Number(HAN_PREFIX.test(a)) - Number(HAN_PREFIX.test(b))
  return scriptOrder || compareName(a, b) || (a < b ? -1 : 1)
}

type NamedRow = Pick<Contract.Node, "id" | "name" | "group">

function compareRows(a: NamedRow, b: NamedRow) {
  if (Boolean(a.group) !== Boolean(b.group)) return a.group ? -1 : 1
  return compareLabel(a.group, b.group) || compareLabel(a.name, b.name) || a.id - b.id
}

export const byName = <T extends NamedRow>(rows: T[]) => [...rows].sort(compareRows)
export const inNameOrder = (rows: NamedRow[]) =>
  rows.every((row, i) => i === 0 || compareRows(rows[i - 1], row) <= 0)

export function keepOrder<T extends { id: number }>(ids: readonly number[], items: T[]): T[] {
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

export function inGroup<T extends Pick<Contract.Node, "group">>(nodes: T[], filter: string): T[] {
  const target = filter === "none" ? "" : filter.slice(1)
  return filter === "all" ? nodes : nodes.filter(row => (row.group ?? "") === target)
}

export function isDomesticOrHkNode(node: Pick<Contract.Node, "country" | "country_pin">): boolean {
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

export function matchingIds(rows: { id: number }[], members: ReadonlySet<number>, present: boolean) {
  const matched: number[] = []
  for (const { id } of rows) if (members.has(id) === present) matched.push(id)
  return matched
}

export function withArrivals(
  state: ReturnType<typeof assignment>,
  rows: { id: number }[],
  autoJoin: boolean,
) {
  const { seen, base, chosen } = state
  if (!seen) return state
  const fresh = matchingIds(rows, seen, false)
  return fresh.length === 0 ? state : {
    seen: changeSelection(seen, fresh, true),
    base: autoJoin ? base.concat(fresh) : base,
    chosen: autoJoin ? changeSelection(chosen, fresh, true) : chosen,
  }
}

export function changes<T extends object>(base: T, next: Partial<T>): Partial<T> {
  const diff: Partial<T> = {}
  for (const [k, v] of Object.entries(next) as [keyof T, T[keyof T]][]) {
    if (v !== base[k]) diff[k] = v
  }
  return diff
}

export function normalizeGroupsCsv(raw: string | string[] | undefined): string {
  const tokens = Array.isArray(raw) ? raw : (raw ?? "").split(",")
  return [...new Set(tokens.map((item) => item.trim()).filter(Boolean))].join(",")
}

type MeterFields = Record<string, string>
export function trafficCorrection(pristine: MeterFields, typed: MeterFields, gb: number) {
  const patch: Record<string, number> = {}
  for (const [field, value] of Object.entries(typed)) {
    if (value === pristine[field] || value === undefined || !String(value).trim()) continue
    patch[field] = Math.round(Number(value) * gb)
  }
  return patch
}

export function shortAddress(addr: string): string {
  if (addr.length <= 22) return addr
  const segments = [...addr.matchAll(/[^:]+/g)]
  if (segments.length < 5) return addr
  const leftEnd = segments[1].index! + segments[1][0].length
  const rightStart = segments[segments.length - 2].index!
  return `${addr.slice(0, leftEnd)}…${addr.slice(rightStart)}`
}

// Parse one candidate once: the UI needs both the canonical public
// installation site and the independent local-tunnel exception.
function classifySite(input: string) {
  const url = readUrl(input)
  if (!url) return { local: false, publicSite: "" }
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
  const configured = site ? provisioningSite(site) : ""
  if (site && !configured) return "hub 的 --site 不是 https 域名，改正后才能添加或安装节点。"
  const { local, publicSite } = classifySite(origin)
  if (publicSite || (local && configured)) return ""
  if (local) return "从隧道或回环地址进面板时，要给 hub 加 --site 指定节点可达的 https 域名。"
  return "请通过 HTTPS 域名访问面板后添加或安装节点。"
}

// An entire rollout compares against the same target version.
function versionCheck(latest: string) {
  const target = DOTTED_NUM.test(latest) ? latest.split(".").map(Number) : null
  return (current: string) => {
    if (!current || !latest || current === latest) return false
    if (!target || !DOTTED_NUM.test(current)) return true
    const parts = current.split(".")
    const len = Math.max(target.length, parts.length)
    const diffIdx = Array.from({ length: len }, (_, i) => i).find(i => Number(parts[i] ?? 0) !== (target[i] ?? 0))
    return diffIdx !== undefined && Number(parts[diffIdx] ?? 0) < (target[diffIdx] ?? 0)
  }
}

export const behind = (current: string, latest: string) => versionCheck(latest)(current)

export function outdatedAgents<T extends { agent_version: string }>(nodes: T[], latest: string) {
  const stale = versionCheck(latest)
  return nodes.filter(n => stale(n.agent_version))
}

const splitIfaces = (csv: string) => csv.split(",").map(s => s.trim()).filter(Boolean)
type InterfaceIssue = { list: keyof Contract.IfaceChoice; name: string }

export function compileIfaces(choice: Contract.IfaceChoice): { error?: InterfaceIssue; spec: string | null } {
  const only = splitIfaces(choice.only)
  const skip = splitIfaces(choice.skip)
  const invalid = (part: string) => !VALID_IFACE.test(part)
  const included = only.find(invalid)
  if (included) return { error: { list: "only", name: included }, spec: null }
  const excluded = skip.find(invalid)
  if (excluded) return { error: { list: "skip", name: excluded }, spec: null }
  return { spec: only.concat(skip.map(name => `-${name}`)).join(",") }
}

export const badIfaceName = (choice: Contract.IfaceChoice) => compileIfaces(choice).error
export const ifaceSpec = (choice: Contract.IfaceChoice) => compileIfaces(choice).spec

export const ifaceChoice = (spec: string): Contract.IfaceChoice => {
  const lists = { only: [] as string[], skip: [] as string[] }
  for (const name of splitIfaces(spec)) {
    if (name.startsWith("-")) lists.skip.push(name.slice(1))
    else lists.only.push(name)
  }
  return { only: lists.only.join(","), skip: lists.skip.join(",") }
}

export const currentIface = ({ metrics }: Pick<Contract.Node, "metrics">) => metrics ? metrics.iface ?? "" : undefined

// Keep the stream signature and its input type on one field list. join()
// treats missing optional text as empty, and stringifies watch arrays as CSV.
const staticColumns = [
  "id", "name", "public", "online", "agent_version", "group", "country",
  "ip", "ipv4", "ipv6", "ipv4_pin", "ipv6_pin", "notify",
  "mute_until", "watch_targets", "probe_extra"] as const

export const staticNodeKey = (node: Pick<Contract.Node, (typeof staticColumns)[number]>): string =>
  staticColumns.map((field) => {
    if (field === "public" || field === "online") return Number(node[field])
    if (field === "notify") return Number(Boolean(node.notify))
    if (field === "mute_until" || field === "probe_extra") return node[field] ?? 0
    return node[field]
  }).join("\u001f")

export function normalizePingSeries(
  res: Pick<Contract.NodeMetricsResponse, "ping" | "probes" | "pings">,
): Contract.PingSeries[] {
  if (!Array.isArray(res.ping) || !res.ping.length) return Array.isArray(res.pings) ? res.pings : []

  const series = new Map<number, Contract.PingSeries & { points: Contract.PingSeriesPoint[] }>()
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
  nodes: readonly Contract.Node[],
  matrix: Contract.LatencyMatrixResponse | null,
): Contract.AdminLatencyHealthSummary {
  if (!matrix || matrix.tasks.length === 0 || nodes.length === 0) {
    return { fleetAvgScore: null, items: [], lowestScore: [], topJitter: [], topLoss: [] }
  }
  const taskIds = matrix.tasks.map((t) => t.id)
  const cellsByNode = new Map(matrix.nodes.map((row) => [row.node_id, row.cells]))

  const { overview } = matrixReport(nodes, cellsByNode, taskIds)
  const lowestScore = overview.items
    .filter(item => item.health.score < 85)
    .sort((a, b) => a.health.score - b.health.score)
    .slice(0, 3)
  return { ...overview, lowestScore }
}
