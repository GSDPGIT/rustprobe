import type { HistoryResponse, MetricPoint, PingPoint, ProbeMeta } from "./fleetClient"
import { telemetryPercent, validLatency } from "./telemetryBars"

const isSecond = (ts: number) => Number.isSafeInteger(ts) && ts >= 0 && ts < 1e12
const required = ["cpu", "mem_used", "disk_used", "net_rx", "net_tx"] as const
const optional = ["cpu_max", "cpu_steal", "swap_used", "disk_read", "disk_write",
  "net_rx_max", "net_tx_max", "tcp", "udp", "procs", "temp", "minutes"] as const

function metricSeries(input: MetricPoint[] | undefined): MetricPoint[] | null {
  if (!Array.isArray(input)) return null
  let ordered = true, previous = -1
  for (const row of input) {
    if (!isSecond(row?.ts) || required.some(key => !Number.isFinite(row[key])) ||
        optional.some(key => row[key] !== undefined && !Number.isFinite(row[key]))) return null
    if (row.ts <= previous) ordered = false
    previous = row.ts
  }
  if (ordered) return input
  const rows = input.slice().sort((a, b) => a.ts - b.ts)
  return rows.some((row, i) => i > 0 && row.ts === rows[i - 1].ts) ? null : rows
}

function probeSeries(input: PingPoint[] | undefined, damaged: Set<number>): PingPoint[] | null {
  if (!Array.isArray(input)) return null
  let rows = input
  const buckets = new Map<number, Set<number>>()
  for (let i = 0; i < input.length; i++) {
    const row = input[i]
    // Without a reliable owner, no particular probe can be trusted as complete.
    if (!Number.isSafeInteger(row?.task_id) || row.task_id <= 0) return null
    if (damaged.has(row.task_id)) continue
    if (!isSecond(row.ts) ||
        (row.latency === null ? row.loss !== undefined && row.loss !== 100 : !validLatency(row.latency)) ||
        (row.loss !== undefined && telemetryPercent(row.loss) === null)) {
      damaged.add(row.task_id)
      continue
    }
    // History::flush emits one point per probe and bucket. A repeated
    // sample would be counted twice in the card but only once on hover.
    let seen = buckets.get(row.task_id)
    if (!seen) buckets.set(row.task_id, seen = new Set())
    if (seen.has(row.ts)) {
      damaged.add(row.task_id)
      continue
    }
    seen.add(row.ts)
    const band = row.band
    // A bucket without a single reply is a timeout. A missing loss field
    // must not turn it into zero loss in the timeline and the tooltip.
    if (row.latency === null) {
      if (row.loss === undefined || band !== undefined) {
        if (rows === input) rows = input.slice()
        rows[i] = { ...row, loss: 100, band: undefined }
      }
      continue
    }
    if (band !== undefined && (!Array.isArray(band) || band.length !== 2 ||
        !validLatency(band[0]) || !validLatency(band[1]) ||
        band[0] > row.latency || band[1] < row.latency)) {
      if (rows === input) rows = input.slice()
      rows[i] = { ...row, band: undefined }
    }
  }
  if (!damaged.size) return rows
  // Don't let an earlier or later sample survive on its own and suggest
  // that we know the latest latency or the loss rate of an incomplete lane.
  const healthy = rows.filter(row => !damaged.has(row.task_id))
  return healthy.length ? healthy : null
}

function labels<T>(values: Record<string, T> | undefined, valid: (item: T) => boolean) {
  if (!values || typeof values !== "object" || Array.isArray(values)) return {}
  return Object.fromEntries(Object.entries(values).filter(([id, item]) => /^[1-9]\d*$/.test(id) && valid(item)))
}

function isMeta(item: ProbeMeta) {
  return typeof item?.chain === "string" && typeof item.kind === "string" &&
    Number.isSafeInteger(item.interval) && item.interval > 0
}

// An empty series is a valid result. An unreadable one must never become a
// cached empty chart or take a healthy sibling chart down with it.
export function readNodeHistory(raw: unknown, series: "all" | "metrics" | "ping"): HistoryResponse {
  const data = raw as Partial<HistoryResponse> | null
  const metrics = metricSeries(data?.metrics)
  const damaged = new Set<number>()
  const ping = probeSeries(data?.ping, damaged)
  if (!metrics && series === "metrics") throw new Error("系统资源采样无效，请重新读取")
  if (!ping && series === "ping") throw new Error("探测采样无效，请重新读取")
  if (!metrics && !ping) throw new Error("历史监控数据不完整，请重新读取")
  const out: HistoryResponse = {
    metrics: metrics ?? [], ping: ping ?? [],
    probes: labels(data?.probes, name => typeof name === "string"),
  }
  if (series === "all" && (!metrics || !ping)) out.unavailable = !metrics ? "metrics" : "ping"
  if (data?.loss) out.loss = labels(data.loss, value => telemetryPercent(value) !== null)
  if (data?.probe_meta) out.probe_meta = labels(data.probe_meta, isMeta)
  if (ping && damaged.size) {
    out.unavailableProbes = [...damaged]
    for (const id of damaged) delete out.loss?.[id]
  }
  if (data?.step && Number.isSafeInteger(data.step) && data.step > 0) out.step = data.step
  return out
}
