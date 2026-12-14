import type { MetricPoint } from "@/lib/fleetClient"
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

export function tickClock(ticks: number[], hours: number): (ms: number) => string {
  const allMidnight = ticks.length > 0 && ticks.every((ms) => {
    const dt = new Date(ms)
    return dt.getHours() === 0 && dt.getMinutes() === 0
  })
  return allMidnight ? fmtMd.format : clockFor(hours)
}

export function windows(days: number): { hours: number; label: string }[] {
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
  const out: number[] = []
  for (let ts = Math.ceil((startMs - tzOffset) / stepMs) * stepMs + tzOffset; ts <= endMs; ts += stepMs) {
    const aligned = stepMs < DAY_MS ? ts : new Date(ts + DAY_MS / 2).setHours(0, 0, 0, 0)
    if (aligned >= startMs && aligned <= endMs) out.push(aligned)
  }
  return out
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
    return {
      ...p, ts: p.ts * 1000, rxLift: liftRate(p.net_rx), txLift: liftRate(p.net_tx),
      rxMaxLift: liftRate(p.net_rx_max ?? p.net_rx), txMaxLift: liftRate(p.net_tx_max ?? p.net_tx),
      drLift: liftRate(p.disk_read ?? 0), dwLift: liftRate(p.disk_write ?? 0),
    }
  })
  return { rows, hasDiskIo, hasExtended }
}

export function clipWindow<T extends { ts: number }>(rows: T[], zoom: [number, number] | null): T[] {
  if (!zoom) return rows
  const inside = rows.filter((r) => r.ts >= zoom[0] && r.ts <= zoom[1])
  return inside.length >= 2 ? inside : rows
}

export function withGaps<T extends { ts: number }>(series: T[]): (T | { ts: number; gap: true })[] {
  if (series.length < 2) return series
  const deltas: number[] = []
  for (let i = 1; i < series.length; i++) deltas.push(series[i].ts - series[i - 1].ts)
  deltas.sort((a, b) => a - b)
  const threshold = deltas[(deltas.length - 1) >> 1] * 2
  const result: (T | { ts: number; gap: true })[] = [series[0]]
  for (let i = 1; i < series.length; i++) {
    const prev = series[i - 1]
    const curr = series[i]
    if (curr.ts - prev.ts > threshold) result.push({ ts: (curr.ts + prev.ts) / 2, gap: true })
    result.push(curr)
  }
  return result
}

export function rateAxis(minVal: number, maxVal: number): { domain: [number, number]; ticks: number[] } {
  const floorVal = Math.min(minVal, maxVal)
  let lo = 3
  while (rateRung(lo + 1) <= floorVal) lo++
  let hi = lo + 1
  while (rateRung(hi) < maxVal) hi++
  const stride = Math.ceil((hi - lo) / 5)
  const ticks: number[] = []
  for (let idx = hi; idx >= lo; idx -= stride) ticks.unshift(rateRung(idx))
  return { domain: [rateRung(lo), rateRung(hi)], ticks }
}

export function despike(series: (number | null)[], windowSize = 7, sigmaLimit = 3): (number | null)[] {
  const radius = windowSize >> 1
  return series.map((val, idx) => {
    if (val === null) return null
    const sample: number[] = []
    const lo = Math.max(0, idx - radius)
    const hi = Math.min(series.length - 1, idx + radius)
    for (let j = lo; j <= hi; j++) {
      const cur = series[j]
      if (cur !== null) sample.push(cur)
    }
    if (!sample.length) return val
    const center = sortedMedian(sample)
    const mad = Math.max(1, sortedMedian(sample.map((x) => Math.abs(x - center))))
    return Math.abs(val - center) > sigmaLimit * 1.4826 * mad ? center : val
  })
}

export function despikeWindow(points: { ts: number }[]): number {
  let minStep = Infinity
  for (let i = 1; i < points.length; i++) {
    const gap = points[i].ts - points[i - 1].ts
    if (gap < minStep) minStep = gap
  }
  if (!Number.isFinite(minStep) || minStep <= 0) return 7
  return Math.min(15, Math.max(3, Math.round(420 / minStep) | 1))
}

export function percentile(nums: number[], quantile: number): number | null {
  if (!nums.length) return null
  const asc = nums.slice().sort((a, b) => a - b)
  const q = Math.min(1, Math.max(0, quantile))
  const rank = Math.min(asc.length - 1, Math.max(0, Math.ceil(q * asc.length) - 1))
  return asc[rank]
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

export type SeriesStats = {
  latest: number | null
  avg: number | null
  p99: number | null
  min: number | null
  max: number | null
  jitter: number | null
  loss: number
  count: number
  interval: number | null
}

export function computeSeriesStats(
  points: { ts: number; raw: number | null; loss?: number }[],
  fallbackLoss?: number,
  metaInterval?: number,
): SeriesStats {
  const samples: number[] = []
  let latest: number | null = null
  let low = Infinity
  let high = -Infinity
  let total = 0
  let deltaSum = 0
  let deltaCount = 0
  let lastValid: number | null = null
  let drops = 0
  let bucketLossSum = 0
  let bucketLossCount = 0

  for (const pt of points) {
    if (pt.raw !== null && Number.isFinite(pt.raw) && pt.raw >= 0) {
      samples.push(pt.raw)
      latest = pt.raw
      total += pt.raw
      if (pt.raw < low) low = pt.raw
      if (pt.raw > high) high = pt.raw
      if (lastValid !== null) {
        deltaSum += Math.abs(pt.raw - lastValid)
        deltaCount++
      }
      lastValid = pt.raw
    } else {
      drops++
    }
    if (typeof pt.loss === "number" && Number.isFinite(pt.loss)) {
      bucketLossSum += pt.loss
      bucketLossCount++
    }
  }

  const loss =
    points.length > 0
      ? Math.max((drops / points.length) * 100, bucketLossCount > 0 ? bucketLossSum / bucketLossCount : 0)
      : (fallbackLoss ?? 0)

  return {
    latest,
    avg: samples.length ? total / samples.length : null,
    p99: percentile(samples, 0.99),
    min: samples.length ? low : null,
    max: samples.length ? high : null,
    jitter: deltaCount ? deltaSum / deltaCount : null,
    loss,
    count: points.length,
    interval: metaInterval && metaInterval > 0 ? metaInterval : inferIntervalSec(points),
  }
}

export function clampZoomRange(a: number, b: number, minTs: number, maxTs: number): [number, number] | null {
  if (!Number.isFinite(a) || !Number.isFinite(b) || maxTs <= minTs) return null
  const start = Math.max(minTs, Math.min(a, b))
  const end = Math.min(maxTs, Math.max(a, b))
  return end > start ? [start, end] : null
}
