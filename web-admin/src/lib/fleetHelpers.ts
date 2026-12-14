import type {
  AdminLatencyHealthSummary,
  AdminNodeHealth,
  IfaceChoice,
  LatencyMatrixCell,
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

export function groupsOf(nodes: Pick<Node, "group">[]): string[] {
  const seen = new Set<string>()
  for (const node of nodes) {
    if (node.group) seen.add(node.group)
  }
  return [...seen]
}

export function byName<T extends Pick<Node, "id" | "name" | "group">>(nodes: T[]): T[] {
  const zhCollator = new Intl.Collator("zh-CN", { numeric: true })
  const cmpText = (left = "", right = ""): number => {
    const scriptDiff = (HAN_PREFIX.test(left) ? 1 : 0) - (HAN_PREFIX.test(right) ? 1 : 0)
    if (scriptDiff !== 0) return scriptDiff
    const collated = zhCollator.compare(left, right)
    if (collated !== 0) return collated
    return left < right ? -1 : left > right ? 1 : 0
  }
  return [...nodes].sort(
    (a, b) =>
      (a.group ? 0 : 1) - (b.group ? 0 : 1) ||
      cmpText(a.group, b.group) ||
      cmpText(a.name, b.name) ||
      a.id - b.id,
  )
}

export function keepOrder<T extends { id: number }>(ids: number[], items: T[]): T[] {
  const lookup = new Map(items.map((row) => [row.id, row]))
  const known = new Set(ids)
  const firstIdx = items.findIndex((row) => known.has(row.id))
  if (firstIdx < 0) return items
  const lastIdx = items.findLastIndex((row) => known.has(row.id))

  const arranged: T[] = []
  for (const id of ids) {
    const match = lookup.get(id)
    if (match) arranged.push(match)
  }

  let anchor = items[firstIdx]
  for (let i = firstIdx + 1; i < lastIdx; i++) {
    const row = items[i]
    if (!known.has(row.id)) {
      arranged.splice(arranged.indexOf(anchor) + 1, 0, row)
    }
    anchor = row
  }

  return [...items.slice(0, firstIdx), ...arranged, ...items.slice(lastIdx + 1)]
}

export function moveIdToRank(ids: number[], id: number, targetRank: number): number[] | null {
  if (!Number.isFinite(targetRank) || ids.length === 0) return null
  const currentIdx = ids.indexOf(id)
  if (currentIdx < 0) return null
  const destIdx = clamp(Math.round(targetRank) - 1, 0, ids.length - 1)
  if (destIdx === currentIdx) return null
  const reordered = [...ids]
  const [moved] = reordered.splice(currentIdx, 1)
  reordered.splice(destIdx, 0, moved)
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

// Preserve server order in the baseline, including members temporarily absent
// from the list. Only newly discovered IDs qualify for automatic assignment.
export function assignment(base: number[], roster?: { id: number }[]) {
  const seen = roster && new Set(roster.map((item) => item.id))
  return { base, seen, chosen: new Set(base) }
}

export function withArrivals(
  state: ReturnType<typeof assignment>,
  rows: { id: number }[],
  autoJoin: boolean,
) {
  const { seen, base, chosen } = state
  if (!seen) return state
  const fresh: number[] = []
  for (const { id } of rows) {
    if (!seen.has(id)) fresh.push(id)
  }
  if (!fresh.length) return state
  return {
    seen: new Set([...seen, ...fresh]),
    base: autoJoin ? base.concat(fresh) : base,
    chosen: autoJoin ? new Set([...chosen, ...fresh]) : chosen,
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
  const segments = [...address.matchAll(/[^:]+/g)]
  if (address.length <= 22 || segments.length < 5) return address
  const leftEnd = segments[1].index! + segments[1][0].length
  const rightStart = segments[segments.length - 2].index!
  return `${address.slice(0, leftEnd)}…${address.slice(rightStart)}`
}

export function provisioningSite(site: string): string {
  try {
    const parsed = new URL(site)
    const host = parsed.hostname
    const isLocalOrIp =
      host.startsWith("[") ||
      IPV4_RE.test(host) ||
      host === "localhost" ||
      host.endsWith(".localhost")
    if (
      parsed.protocol !== "https:" ||
      isLocalOrIp ||
      parsed.username ||
      parsed.password ||
      parsed.pathname !== "/" ||
      parsed.search ||
      parsed.hash
    ) {
      return ""
    }
    return parsed.origin
  } catch {
    return ""
  }
}

export function loopbackOrigin(origin: string): boolean {
  try {
    const { protocol, hostname } = new URL(origin)
    if (protocol !== "https:" && protocol !== "http:") return false
    return (
      hostname === "localhost" ||
      hostname.endsWith(".localhost") ||
      hostname === "[::1]" ||
      LOOPBACK_V4.test(hostname)
    )
  } catch {
    return false
  }
}

export function provisionRefusal(origin: string, site: string): string {
  if (site && !provisioningSite(site)) {
    return "hub 的 --site 不是 https 域名，改正后才能添加或安装节点。"
  }
  const isLoopback = loopbackOrigin(origin)
  if (provisioningSite(origin) || (isLoopback && site)) return ""
  return isLoopback
    ? "从隧道或回环地址进面板时，要给 hub 加 --site 指定节点可达的 https 域名。"
    : "请通过 HTTPS 域名访问面板后添加或安装节点。"
}

function parseSemver(ver: string): number[] | null {
  return DOTTED_NUM.test(ver) ? ver.split(".").map(Number) : null
}

export function behind(current: string, latest: string): boolean {
  if (!current || !latest) return false
  const curParts = parseSemver(current)
  const latParts = parseSemver(latest)
  if (!curParts || !latParts) return current !== latest
  const len = Math.max(curParts.length, latParts.length)
  for (let i = 0; i < len; i++) {
    const delta = (curParts[i] ?? 0) - (latParts[i] ?? 0)
    if (delta !== 0) return delta < 0
  }
  return false
}

export function outdatedAgents<T extends { agent_version: string }>(nodes: T[], latest: string): T[] {
  return nodes.filter((node) => behind(node.agent_version, latest))
}

const splitIfaces = (csv: string): string[] => csv.split(",").map((s) => s.trim()).filter(Boolean)

export function badIfaceName(choice: IfaceChoice): { list: keyof IfaceChoice; name: string } | undefined {
  for (const list of ["only", "skip"] as const) {
    const invalid = splitIfaces(choice[list]).find((name) => !VALID_IFACE.test(name))
    if (invalid !== undefined) return { list, name: invalid }
  }
  return undefined
}

export function ifaceSpec(choice: IfaceChoice): string | null {
  if (badIfaceName(choice)) return null
  return [...splitIfaces(choice.only), ...splitIfaces(choice.skip).map((n) => `-${n}`)].join(",")
}

export function ifaceChoice(spec: string): IfaceChoice {
  const included: string[] = []
  const excluded: string[] = []
  for (const entry of splitIfaces(spec)) {
    if (entry.startsWith("-")) excluded.push(entry.slice(1))
    else included.push(entry)
  }
  return { only: included.join(","), skip: excluded.join(",") }
}

export function currentIface(node: Pick<Node, "metrics">): string | undefined {
  return node.metrics ? (node.metrics.iface ?? "") : undefined
}

type StaticNodeFields = Pick<
  Node,
  | "id"
  | "name"
  | "public"
  | "online"
  | "agent_version"
  | "group"
  | "country"
  | "ip"
  | "ipv4"
  | "ipv6"
  | "ipv4_pin"
  | "ipv6_pin"
  | "notify"
  | "mute_until"
  | "watch_targets"
  | "probe_extra"
>

export function staticNodeKey(node: StaticNodeFields): string {
  const watches = Array.isArray(node.watch_targets)
    ? node.watch_targets.join(",")
    : (node.watch_targets ?? "")
  return [
    node.id,
    node.name,
    Number(node.public),
    Number(node.online),
    node.agent_version,
    node.group ?? "",
    node.country,
    node.ip ?? "",
    node.ipv4 ?? "",
    node.ipv6 ?? "",
    node.ipv4_pin ?? "",
    node.ipv6_pin ?? "",
    Number(Boolean(node.notify)),
    node.mute_until ?? 0,
    watches,
    node.probe_extra ?? 0,
  ].join("\u001f")
}

export function normalizePingSeries(
  res: Pick<NodeMetricsResponse, "ping" | "probes" | "pings">,
): PingSeries[] {
  if (Array.isArray(res.ping) && res.ping.length > 0) {
    const byTask = new Map<number, PingSeriesPoint[]>()
    for (const sample of res.ping) {
      let bucket = byTask.get(sample.task_id)
      if (!bucket) {
        bucket = []
        byTask.set(sample.task_id, bucket)
      }
      bucket.push({ ts: sample.ts, latency: sample.latency, loss: sample.loss })
    }
    return [...byTask.entries()].map(([taskId, points]) => {
      points.sort((a, b) => a.ts - b.ts)
      return {
        id: taskId,
        task_id: taskId,
        name: res.probes?.[String(taskId)] ?? `探测 ${taskId}`,
        points,
      }
    })
  }
  return Array.isArray(res.pings) ? res.pings : []
}

const isNonNegNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0

export function computeAdminNodeHealth(
  cells: Record<string, LatencyMatrixCell> | undefined,
  taskIds: readonly number[],
): AdminNodeHealth | null {
  if (!cells || taskIds.length === 0) return null
  let totalCount = 0
  let validCount = 0
  let jitterCount = 0
  let lossSum = 0
  let rttSum = 0
  let jitterSum = 0

  for (const tid of taskIds) {
    const cell = cells[String(tid)]
    if (!cell) continue
    totalCount++
    const loss = Number.isFinite(cell.loss) ? clamp(cell.loss, 0, 100) : 100
    lossSum += loss
    if (isNonNegNum(cell.latest) && loss < 100) {
      rttSum += isNonNegNum(cell.avg) ? cell.avg : cell.latest
      validCount++
      if (isNonNegNum(cell.jitter)) {
        jitterSum += cell.jitter
        jitterCount++
      }
    }
  }

  if (totalCount === 0) return null
  const avgLoss = lossSum / totalCount
  if (validCount === 0) {
    return { score: 0, avgMs: null, avgJitter: 0, avgLoss, validCount: 0, totalCount }
  }

  const avgMs = rttSum / validCount
  const avgJitter = jitterCount > 0 ? jitterSum / jitterCount : 0
  const penalties =
    ((totalCount - validCount) / totalCount) * 55 +
    Math.min(45, avgLoss * 2.2) +
    Math.min(30, Math.max(0, avgMs - 50) * 0.12) +
    Math.min(20, Math.max(0, avgJitter - 8) * 0.45)

  return {
    score: Math.round(clamp(100 - penalties, 0, 100)),
    avgMs,
    avgJitter,
    avgLoss,
    validCount,
    totalCount,
  }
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

  const items: { node: Node; health: AdminNodeHealth }[] = []
  for (const node of nodes) {
    const health = computeAdminNodeHealth(cellsByNode.get(node.id), taskIds)
    if (health) items.push({ node, health })
  }

  const fleetAvgScore = items.length
    ? Math.round(items.reduce((sum, entry) => sum + entry.health.score, 0) / items.length)
    : null

  return {
    fleetAvgScore,
    items,
    lowestScore: items
      .filter((e) => e.health.score < 85)
      .sort((a, b) => a.health.score - b.health.score)
      .slice(0, 3),
    topJitter: items
      .filter((e) => e.health.avgJitter >= 5)
      .sort((a, b) => b.health.avgJitter - a.health.avgJitter)
      .slice(0, 3),
    topLoss: items
      .filter((e) => e.health.avgLoss >= 0.5 || e.health.validCount < e.health.totalCount)
      .sort((a, b) => b.health.avgLoss - a.health.avgLoss || a.health.score - b.health.score)
      .slice(0, 3),
  }
}
