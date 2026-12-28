import type { PublicPushCheck, PushCheckSample } from "./fleetClient"
import { pushReading, pushTimeMs, telemetryPercent, validLatency } from "./telemetryBars"

export interface PushWindowStats {
  count: number
  failures?: number
  truncated?: boolean
  fail_rate: number
  avg_ms: number | null
  p99_ms: number | null
  min_ms: number | null
  max_ms: number | null
  latest_ms: number | null
}

type Check = Pick<PublicPushCheck, "id" | "last_push_at" | "last_status" | "stale" | "last_ping_ms" | "refreshState">
export interface PushHistory {
  samples: PushCheckSample[]
  hours: number
  chartCount?: number
  stats?: PushWindowStats
  check?: Check
}

// The hub keys samples by (check_id, ts). Older clients may supply
// milliseconds or concatenate overlapping pages. Keep the normal hot path
// allocation-free, and never adjust the size of a server-counted series.
export function orderedPushSamples(input: PushCheckSample[], counted = false) {
  if (!Array.isArray(input)) throw new Error("缺少有效的端到端采样列表")
  let previous = 0, ordered = true
  for (const row of input) {
    const at = pushTimeMs(row?.ts)
    if (at === null || typeof row.ok !== "boolean") throw new Error("端到端采样时间或状态无效")
    if (at <= previous) ordered = false
    previous = at
  }
  if (ordered) return input
  const time = (row: PushCheckSample) => pushTimeMs(row.ts)!
  const sorted = input.slice().sort((a, b) => time(a) - time(b))
  let n = 0
  for (const row of sorted) {
    const last = sorted[n - 1]
    if (!last || time(last) !== time(row)) {
      sorted[n++] = row
      continue
    }
    if (counted || last.ok !== row.ok || last.ping_ms !== row.ping_ms || last.msg !== row.msg) {
      throw new Error("端到端采样时间重复或结果冲突，请重新读取")
    }
  }
  sorted.length = n
  return sorted
}

// Older hubs can return a bare series. Never substitute the one-hour card
// statistics for a different window or count failure-biased plot buckets.
export function parsePushHistory(raw: unknown, id: number, requested: number): PushHistory {
  const payload = raw as Partial<PushHistory> & { history?: PushCheckSample[]; chart_count?: number }
  const input = Array.isArray(raw) ? raw : payload?.samples ?? payload?.history
  if (!input) throw new Error("缺少有效的端到端采样列表")
  const samples = orderedPushSamples(input, payload.stats != null || payload.chart_count != null)
  const hours = payload.hours ?? requested
  if (!Number.isInteger(hours) || hours <= 0 || hours > requested) throw new Error("端到端采样时间范围不符")
  const { check, stats, chart_count: chartCount } = payload
  if (chartCount !== undefined && (!Number.isSafeInteger(chartCount) || chartCount < samples.length ||
      !stats || chartCount > stats.count)) throw new Error("端到端图表覆盖数量不符")
  if (check && (check.id !== id || (check.last_push_at !== 0 && pushTimeMs(check.last_push_at) === null) ||
      typeof check.last_status !== "string")) {
    throw new Error("端到端监控对象与所选链路不符")
  }
  if (stats) {
    const { count, failures, fail_rate, min_ms, max_ms, avg_ms, p99_ms } = stats
    const failedPoints = samples.filter(row => !row.ok).length
    const timings = [min_ms, max_ms, avg_ms, p99_ms]
    const timed = timings.some(v => v !== null)
    if (!Number.isSafeInteger(count) || count < samples.length || (count > 0) !== (samples.length > 0) ||
        (failures !== undefined && (!Number.isSafeInteger(failures) || failures < failedPoints ||
          failures > count - (samples.length - failedPoints))) ||
        (stats.truncated !== undefined && typeof stats.truncated !== "boolean") || telemetryPercent(fail_rate) === null ||
        (timed && (!count || count === failures || min_ms === null || max_ms === null ||
          timings.some(v => !validLatency(v) || v < min_ms || v > max_ms)))) {
      throw new Error("端到端统计不完整，请重新读取")
    }
  }
  return { samples, hours, check, stats, chartCount }
}

// The plot's final bucket may be a failure that precedes the latest success.
// Prefer the newest original heartbeat, including expiry without a new ping.
export function latestPushReading(live: Check, history?: Check) {
  // A cached detail may have a later sample than the last dashboard poll,
  // yet both can predate a failed refresh or a suspended tab.
  if (live.refreshState) return pushReading(live, false, false)
  const currentAt = pushTimeMs(live.last_push_at) ?? 0
  const historyAt = history && history.last_push_at !== 0 ? pushTimeMs(history.last_push_at) : 0
  const newer = history && history.id === live.id && historyAt !== null && (
    historyAt > currentAt ||
    (historyAt === currentAt && (history.stale || history.last_status === "down"))
  )
  const source = newer ? history : live
  const result = pushReading(source, false, false)
  if (result.tone === "ok" && validLatency(source.last_ping_ms) && source.last_ping_ms >= 200) {
    return { ...result, tone: "warn" as const }
  }
  return result
}

export function pushFailureLabel(rate: number | null) {
  if (rate === null) return "—"
  if (rate > 0 && rate < 0.01) return "<0.01%"
  if (rate < 100 && rate > 99.99) return ">99.99%"
  return rate.toFixed(2) + "%"
}
