import type { PushWindowStats } from "./pushHistory"
import { validLatency } from "./telemetryBars"
import type { MetricPoint, PublicPushCheck, PushCheckSample } from "@/lib/fleetClient"
import { bytes } from "@/lib/readings"

const MAX_UNIT_INDEX = 5
const fmtHm = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false })
const fmtMdHm = new Intl.DateTimeFormat("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false })
const fmtMd = new Intl.DateTimeFormat("zh-CN", { month: "2-digit", day: "2-digit" })

const MINUTE_MS = 60_000
const DAY_MS = 86_400_000
const STEP_MINUTES = [1, 2, 5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880, 10080, 20160]
const MONTH_STRIDES = [1, 2, 3, 6, 12]
const AXIS_STEPS = [1, 1.5, 2, 2.5, 3, 4, 5, 7.5, 10]
const PRESET_HOURS = [1, 6, 24, 168, 720, 2160]

const rateRung = (idx: number) => 1024 ** Math.floor(idx / 3) * 10 ** (idx % 3)
export const RATE_FLOOR = rateRung(3)

function sortedMedian(nums: number[]): number {
  const asc = nums.slice().sort((x, y) => x - y)
  const mid = asc.length >> 1
  return asc.length % 2 === 1 ? asc[mid] : (asc[mid - 1] + asc[mid]) / 2
}

export function axisBytes(value: number): string {
  if (!value || value < 0) return "0 B"
  const mag = Math.min(Math.floor(Math.log(value) / Math.log(1024)), MAX_UNIT_INDEX)
  const digits = value / 1024 ** mag >= 100 ? 0 : 1
  return bytes(value, digits).replace(".0 ", " ")
}

export const clockFor = (hours: number): ((ms: number) => string) => (hours <= 24 ? fmtHm.format : fmtMdHm.format)

export function tickClock(ticks: readonly number[], hours: number): (ms: number) => string {
  const allMidnight = ticks.length > 0 && ticks.every((ms) => {
    const dt = new Date(ms)
    return dt.getHours() === 0 && dt.getMinutes() === 0
  })
  return allMidnight ? fmtMd.format : clockFor(hours)
}

export function windows(days: number): Array<{ hours: number; label: string }> {
  const totalHours = Math.max(1, Math.floor(days)) * 24
  const candidates = [...PRESET_HOURS.filter((h) => h * 1.25 <= totalHours), totalHours]
  return candidates.map((h) => ({
    hours: h,
    label: h < 24 ? `${h} 小时` : h === 8760 ? "1 年" : `${h / 24} 天`,
  }))
}

export function timeTicks(startMs: number, endMs: number, maxCount = 7): number[] {
  if (endMs <= startMs) return []
  const span = endMs - startMs
  const stepMin = STEP_MINUTES.find((m) => span / (m * MINUTE_MS) <= maxCount)
  if (stepMin === undefined) {
    const first = new Date(startMs)
    const stride = MONTH_STRIDES.find((k) => span / (k * 30 * DAY_MS) <= maxCount) ?? 12
    let cursor = first.getFullYear() * 12 + first.getMonth()
    if (new Date(first.getFullYear(), first.getMonth(), 1).getTime() < startMs) cursor++
    const marks: number[] = []
    for (let m = Math.ceil(cursor / stride) * stride; ; m += stride) {
      const ts = new Date(Math.floor(m / 12), m % 12, 1).getTime()
      if (ts > endMs) return marks
      marks.push(ts)
    }
  }
  const stepMs = stepMin * MINUTE_MS
  const tzOffset = new Date(startMs).getTimezoneOffset() * MINUTE_MS
  const marks: number[] = []
  for (let ts = Math.ceil((startMs - tzOffset) / stepMs) * stepMs + tzOffset; ts <= endMs; ts += stepMs) {
    const aligned = stepMs < DAY_MS ? ts : new Date(ts + DAY_MS / 2).setHours(0, 0, 0, 0)
    if (aligned >= startMs && aligned <= endMs) marks.push(aligned)
  }
  return marks
}

export function axisTop(peak: number, minFloor: number, ceiling: number): number {
  const quarter = Math.min(ceiling, Math.max(peak, minFloor)) / 4
  const decade = 10 ** Math.floor(Math.log10(quarter))
  const chosen = AXIS_STEPS.find((s) => s * decade >= quarter) ?? 10
  return Math.min(ceiling, chosen * decade * 4)
}

export const quarters = (upper: number): number[] => [0, 0.25, 0.5, 0.75, 1].map((ratio) => upper * ratio)

export type ResourceRow = MetricPoint & {
  rxLift: number; txLift: number; rxMaxLift: number; txMaxLift: number; drLift: number; dwLift: number
}

const liftRate = (value: number) => Math.max(value || 0, RATE_FLOOR)

// Availability follows the full history, even while zoomed into an idle interval.
export function prepareResources(points: MetricPoint[]) {
  let hasDiskIo = false, hasExtended = false
  const rows = points.map((p): ResourceRow => {
    hasDiskIo ||= (p.disk_read ?? 0) > 0 || (p.disk_write ?? 0) > 0
    hasExtended ||= p.tcp !== undefined || p.udp !== undefined || p.procs !== undefined ||
      (p.swap_used ?? 0) > 0 || (p.temp ?? 0) > 0
    const row: ResourceRow = {
      ...p, ts: p.ts * 1000, rxLift: liftRate(p.net_rx), txLift: liftRate(p.net_tx),
      rxMaxLift: liftRate(p.net_rx_max ?? p.net_rx), txMaxLift: liftRate(p.net_tx_max ?? p.net_tx),
      drLift: liftRate(p.disk_read ?? 0), dwLift: liftRate(p.disk_write ?? 0),
    }
    return row
  })
  return { rows, hasDiskIo, hasExtended, gapLimit: gapThreshold(rows) }
}

type Timed = { ts: number }

// Series are chronological. Include all duplicates on both zoom boundaries.
export function timeIndex(rows: Timed[], ts: number, after = false) {
  let left = 0, right = rows.length
  while (left < right) {
    const mid = (left + right) >>> 1
    const at = rows[mid].ts
    if (at < ts || (after && at === ts)) left = mid + 1
    else right = mid
  }
  return left
}

export type HoverLimit<T> = number | ((row: T) => number)

export function findNearest<T extends Timed>(rows: T[], target: number, gapLimit: HoverLimit<T>): T | null {
  if (!rows.length) return null
  // Lower bound, preferring the newer point for exact midpoint ties.
  const start = timeIndex(rows, target)
  const before = rows[start - 1]
  const after = rows[start]
  const nearest = !after || (before && target - before.ts < after.ts - target) ? before : after
  const range = rows[rows.length - 1].ts - rows[0].ts
  // Adjacent samples cover an unbroken interval up to gapLimit. Beyond
  // half that distance on either side, leave the cursor in the outage.
  const limit = typeof gapLimit === "number" ? gapLimit : gapLimit(nearest)
  const radius = Math.min(Math.max(range, 60_000) * 0.08, limit / 2)
  return Math.abs(nearest.ts - target) <= radius ? nearest : null
}

export const timeSlice = <T extends Timed>(rows: T[], [from, to]: [number, number]) =>
  rows.slice(timeIndex(rows, from), timeIndex(rows, to, true))

export function clipWindow<T extends { ts: number }>(rows: T[], zoom: [number, number] | null): T[] {
  if (!zoom) return rows
  const inside = timeSlice(rows, zoom)
  return inside.length >= 2 ? inside : rows
}

// Derive cadence before zooming. The visible slice may contain only the
// two endpoints of an outage, with no normal intervals to compare against.
export function gapThreshold(series: readonly Timed[]): number {
  const deltas: number[] = []
  for (let i = 1; i < series.length; i++) {
    const delta = series[i].ts - series[i - 1].ts
    if (delta > 0) deltas.push(delta)
  }
  if (!deltas.length) return Infinity
  deltas.sort((a, b) => a - b)
  return deltas[(deltas.length - 1) >> 1] * 2
}

export function withGaps<T extends Timed>(series: T[], threshold = gapThreshold(series)): (T | { ts: number; gap: true })[] {
  if (series.length < 2) return series
  const result: (T | { ts: number; gap: true })[] = [series[0]]
  for (let i = 1; i < series.length; i++) {
    const prev = series[i - 1]
    const curr = series[i]
    if (curr.ts - prev.ts > threshold) result.push({ ts: (curr.ts + prev.ts) / 2, gap: true })
    result.push(curr)
  }
  return result
}

type ProbeSlice = { ts: number; gapLimit: number; maxLoss: number; values: Record<number, { ms: number | null; loss: number }> }
type PlotProbe = {
  id: number; gapLimit: number
  visiblePoints: (Timed & {
    raw: number | null; smooth: number | null; loss: number
    rawBand: [number, number] | null; smoothBand: [number, number] | null
  })[]
}

export function probeTimeline(visible: PlotProbe[], smooth: boolean) {
  const byTime = new Map<number, ProbeSlice>()
  const bands = new Map<number, [number, number]>()
  let min = Infinity, max = -Infinity
  let fallback = Infinity
  for (const series of visible) {
    if (series.visiblePoints.length) fallback = Math.min(fallback, series.gapLimit)
    let low = Infinity, high = -Infinity
    for (const point of series.visiblePoints) {
      const { ts, loss } = point
      const ms = smooth ? point.smooth : point.raw
      let row = byTime.get(ts)
      if (!row) {
        row = { ts, gapLimit: Infinity, maxLoss: 0, values: {} }
        byTime.set(ts, row)
      }
      // This tooltip shows every reading at the selected time. Limit the
      // snap distance to the fastest probe actually present at that time.
      row.gapLimit = Math.min(row.gapLimit, series.gapLimit)
      row.values[series.id] = { ms, loss }
      if (loss > row.maxLoss) row.maxLoss = loss
      if (ms !== null) {
        min = Math.min(min, ms)
        max = Math.max(max, ms)
      }
      const band = smooth ? point.smoothBand : point.rawBand
      if (band) {
        low = Math.min(low, band[0])
        high = Math.max(high, band[1])
      }
    }
    bands.set(series.id, [low, high])
  }
  const timeline = Array.from(byTime.values()).sort((a, b) => a.ts - b.ts)
  const gapLimit = (row: ProbeSlice) => Number.isFinite(row.gapLimit) ? row.gapLimit : fallback
  return { timeline, losses: timeline.filter(row => row.maxLoss > 0), min, max, bands, gapLimit }
}

type CheckRow = Timed & { ok: boolean; val: number | null }

// Draw only the first, lowest, highest and last valid reading in each
// pixel of a dense, chronological window. Hover and zoom use all rows.
export function checkDrawing(rows: CheckRow[], gapLimit: number, xOf: (ts: number) => number, width: number, bridge: boolean) {
  if (rows.length <= Math.max(720, width * 4)) {
    const failedXs = rows.filter(row => !row.ok).map(row => xOf(row.ts))
    return { points: bridge ? rows : withGaps(rows, gapLimit), failedXs, failureCount: failedXs.length }
  }

  const points: (CheckRow | { ts: number; gap: true })[] = []
  const failedXs: number[] = []
  let failureCount = 0, previous = -1
  function keep(index: number) {
    if (index === previous) return
    // Inspect original neighbours, never the distance between thinned
    // points. Each source interval is checked at most once.
    if (!bridge && previous >= 0) {
      for (let i = previous + 1; i <= index; i++) {
        if (rows[i].val === null || rows[i].ts - rows[i - 1].ts > gapLimit) {
          points.push({ ts: (rows[i - 1].ts + rows[i].ts) / 2, gap: true })
          break
        }
      }
    }
    points.push(rows[index])
    previous = index
  }

  let i = 0
  while (i < rows.length) {
    const pixel = Math.floor(xOf(rows[i].ts))
    let first = -1, low = -1, high = -1, last = -1
    let min = Infinity, max = -Infinity, marked = false
    do {
      const { ts, ok, val } = rows[i]
      if (!ok) {
        failureCount++
        if (!marked) failedXs.push(xOf(ts))
        marked = true
      }
      if (val !== null) {
        if (first < 0) first = i
        if (val < min) { min = val; low = i }
        if (val > max) { max = val; high = i }
        last = i
      }
      i++
    } while (i < rows.length && Math.floor(xOf(rows[i].ts)) === pixel)
    if (first < 0) continue
    keep(first)
    keep(Math.min(low, high))
    keep(Math.max(low, high))
    keep(last)
  }
  return { points, failedXs, failureCount }
}

export function rateAxis(minVal: number, maxVal: number): { domain: [number, number]; ticks: number[] } {
  const floorVal = Math.min(minVal, maxVal)
  let lo = 3
  while (rateRung(lo + 1) <= floorVal) lo++
  let hi = lo + 1
  while (rateRung(hi) < maxVal) hi++
  const stride = Math.ceil((hi - lo) / 5)
  const count = Math.floor((hi - lo) / stride) + 1
  const ticks = Array.from({ length: count }, (_, index) => rateRung(hi - (count - 1 - index) * stride))
  return { domain: [rateRung(lo), rateRung(hi)], ticks }
}

export function despike(series: (number | null)[], windowSize = 7, sigmaLimit = 3): (number | null)[] {
  const radius = windowSize >> 1
  const sample: number[] = []
  const deviations: number[] = []
  return series.map((val, idx) => {
    if (val === null) return null
    sample.length = 0
    const lo = Math.max(0, idx - radius)
    const hi = Math.min(series.length - 1, idx + radius)
    for (let j = lo; j <= hi; j++) {
      const cur = series[j]
      if (cur !== null) sample.push(cur)
    }
    if (!sample.length) return val
    const center = sortedMedian(sample)
    deviations.length = sample.length
    for (let i = 0; i < sample.length; i++) deviations[i] = Math.abs(sample[i] - center)
    const mad = Math.max(1, sortedMedian(deviations))
    return Math.abs(val - center) > sigmaLimit * 1.4826 * mad ? center : val
  })
}

export function despikeWindow(points: readonly { ts: number }[]): number {
  let minStep = Infinity
  for (let i = 1; i < points.length; i++) {
    const gap = points[i].ts - points[i - 1].ts
    if (gap < minStep) minStep = gap
  }
  if (!Number.isFinite(minStep) || minStep <= 0) return 7
  return Math.min(15, Math.max(3, Math.round(420 / minStep) | 1))
}

function ranked(values: number[], quantile: number): number | null {
  if (!values.length) return null
  values.sort((a, b) => a - b)
  const fraction = Math.min(1, Math.max(0, quantile))
  return values[Math.max(0, Math.ceil(fraction * values.length) - 1)]
}

export const percentile = (nums: number[], quantile: number) => ranked(nums.slice(), quantile)

// The live strip and its one-hour aggregates do not describe the selected
// history window. Only the latest response can fall back to the live check.
export function summarizePushSamples(rows: PushCheckSample[] | null, target: Pick<PublicPushCheck, "last_ping_ms"> | null, stats?: PushWindowStats) {
  const samples = rows ?? []
  const last = samples.at(-1)
  const lastValue = last && !stats ? (last.ok ? last.ping_ms : null) : target?.last_ping_ms
  const latest = validLatency(lastValue) ? lastValue : null
  if (stats) {
    const { count, failures } = stats
    const failedCount = failures ?? (count === samples.length ? samples.filter(s => !s.ok).length : null)
    const rate = !count ? null : failedCount === null ? stats.fail_rate : failedCount / count * 100
    return {
      samples, count, latest, failRate: rate,
      avg: stats.avg_ms, p99: stats.p99_ms, min: stats.min_ms, max: stats.max_ms,
    }
  }
  const okMs: number[] = []
  let fails = 0
  for (const s of samples) {
    if (!s.ok) fails++
    else if (validLatency(s.ping_ms)) okMs.push(s.ping_ms)
  }
  // ranked sorts this private buffer. Read its endpoints instead of
  // spreading an entire legacy history onto the JavaScript call stack.
  const p99 = ranked(okMs, 0.99)
  return {
    samples, count: samples.length,
    failRate: samples.length ? (fails / samples.length) * 100 : null,
    avg: okMs.length ? okMs.reduce((a, b) => a + b, 0) / okMs.length : null,
    p99, min: okMs[0] ?? null, max: okMs.at(-1) ?? null,
    latest,
  }
}

export function inferIntervalSec(points: { ts: number }[]): number | null {
  if (points.length < 2) return null
  const scale = points[0].ts > 1e11 ? 1000 : 1
  const steps: number[] = []
  for (let i = 1; i < points.length; i++) {
    const diff = points[i].ts - points[i - 1].ts
    if (diff > 0) steps.push(diff / scale)
  }
  return steps.length ? Math.max(1, Math.round(sortedMedian(steps))) : null
}

export function computeSeriesStats(
  points: { ts: number; raw: number | null; loss?: number }[],
  windowLoss?: number,
  metaInterval?: number,
) {
  const valid: number[] = []
  let sum = 0
  let variation = 0
  let lossSum = 0
  for (const { raw, loss } of points) {
    if (raw !== null && Number.isFinite(raw) && raw >= 0) {
      if (valid.length) variation += Math.abs(raw - valid[valid.length - 1])
      sum += raw
      valid.push(raw)
      // The hub omits the loss field for buckets without failures.
      if (typeof loss === "number" && loss >= 0 && loss <= 100) lossSum += loss
    } else {
      lossSum += 100
    }
  }

  const count = points.length
  const n = valid.length
  // The final visible bucket may have no answer. Earlier successes are
  // still useful for the averages, but cannot stand in for this bucket.
  const last = points.at(-1)
  const latest = validLatency(last?.raw) ? last.raw : null
  // This buffer is private. One sort supplies p99 and both extrema.
  const p99 = ranked(valid, 0.99)
  // Only the hub knows the sample counts behind each rounded bucket.
  const weighted = typeof windowLoss === "number" && windowLoss >= 0 && windowLoss <= 100
  const loss = !count ? null : weighted ? windowLoss : lossSum / count
  const summary = {
    latest,
    latestFailed: last?.raw === null,
    avg: n ? sum / n : null,
    p99,
    min: n ? valid[0] : null,
    // When all readings are zero, retain the first zero’s sign as before.
    max: n ? valid[n - 1] || valid[0] : null,
    jitter: n > 1 ? variation / (n - 1) : null,
    loss,
    estimatedLoss: !weighted && loss !== null && loss > 0,
    count,
    interval: metaInterval && metaInterval > 0 ? metaInterval : inferIntervalSec(points),
  }
  return summary
}

export function seriesLossLabel({ loss, estimatedLoss, min }: ReturnType<typeof computeSeriesStats>) {
  if (loss === null) return "—"
  // The hub rounds each nonzero bucket up. At least one reply precludes
  // complete loss even when every visible bucket rounded to 100.
  if (estimatedLoss && loss === 100 && min !== null) return ">99%"
  if (loss > 0 && loss < 0.1) return "<0.1%"
  if (loss > 99.9 && loss < 100) return ">99.9%"
  return `${estimatedLoss ? "≈" : ""}${loss.toFixed(1)}%`
}

export function probeBucketLoss(ms: number | null, loss: number) {
  return loss === 100 && ms !== null ? ">99%" : Math.round(loss) + "%"
}

export function clampZoomRange(a: number, b: number, minTs: number, maxTs: number): [number, number] | null {
  if (!Number.isFinite(a) || !Number.isFinite(b) || maxTs <= minTs) return null
  const start = Math.max(minTs, Math.min(a, b))
  const end = Math.min(maxTs, Math.max(a, b))
  return end > start ? [start, end] : null
}
