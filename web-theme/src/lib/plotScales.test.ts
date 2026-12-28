import { expect, it } from "vitest"
import type { MetricPoint } from "./fleetClient"
import { clipWindow, computeSeriesStats, findNearest, gapThreshold, prepareResources, probeBucketLoss, probeTimeline, RATE_FLOOR, seriesLossLabel, summarizePushSamples, timeSlice, withGaps } from "./plotScales"

function sample(ts: number): MetricPoint {
  return { ts, cpu: 0, mem_used: 0, disk_used: 0, net_rx: 0, net_tx: 8192 }
}

it("keeps original history and window-independent feature flags when zooming", () => {
  const points = [sample(1), sample(2), { ...sample(3), tcp: 0, disk_write: 4096, net_tx_max: 16384 }]
  const { rows, hasDiskIo, hasExtended } = prepareResources(points)
  expect(hasDiskIo).toBe(true)
  expect(hasExtended).toBe(true)
  expect(rows[2]).toMatchObject({
    ts: 3000, rxLift: RATE_FLOOR, txLift: 8192, txMaxLift: 16384, drLift: RATE_FLOOR, dwLift: 4096,
  })
  expect(clipWindow(rows, [1000, 2000])).toEqual(rows.slice(0, 2))
  expect(clipWindow(rows, [2000, 2500])).toBe(rows)
  const repeated = [rows[0], rows[1], rows[1], rows[2]]
  expect(clipWindow(repeated, [2000, 2000])).toEqual([rows[1], rows[1]])
  expect(clipWindow(rows, null)).toBe(rows)
  expect(points[0]).toEqual(sample(1))
})

it("places gaps between visible samples, never adding them to the hover rows", () => {
  const { rows, hasDiskIo, hasExtended } = prepareResources([1, 2, 3, 9, 10].map(sample))
  const visible = clipWindow(rows, [2000, 10000])
  expect(withGaps(visible)).toEqual([rows[1], rows[2], { ts: 6000, gap: true }, rows[3], rows[4]])
  expect(visible).toHaveLength(4)
  expect(hasDiskIo).toBe(false)
  expect(hasExtended).toBe(false)
})

it("keeps an outage visible when zooming to just the samples on either side", () => {
  const { rows, gapLimit } = prepareResources([0, 60, 120, 540, 600].map(sample))
  const visible = clipWindow(rows, [120000, 540000])
  expect(withGaps(visible, gapLimit)).toEqual([rows[2], { ts: 330000, gap: true }, rows[3]])
  expect(visible).toEqual([rows[2], rows[3]])
  expect(withGaps(rows.slice(0, 2), gapLimit)).toEqual(rows.slice(0, 2))
})

it("ignores repeated timestamps when measuring the sampling cadence", () => {
  const rows = [0, 0, 60, 60, 120, 120].map(ts => ({ ts }))
  expect(withGaps(rows)).toEqual(rows)
  expect(withGaps(rows.slice(0, 2))).toEqual(rows.slice(0, 2))
})

it("does not snap a shared cursor to stale samples during or after an outage", () => {
  const minute = 60_000
  const points = Array.from({ length: 1441 }, (_, i) => ({ ts: i * minute }))
    .filter(({ ts }) => ts <= 720 * minute || ts >= 780 * minute)
  const gapLimit = gapThreshold(points)
  expect(findNearest(points, 750 * minute, gapLimit)).toBe(null)
  expect(findNearest(points, 1470 * minute, gapLimit)).toBe(null)
  expect(findNearest(points, 720 * minute, gapLimit)).toBe(points[720])
  expect(findNearest(points, 780 * minute, gapLimit)).toBe(points[721])
})

it("keeps ordinary hover targets on offset probes but excludes their shared outage", () => {
  const a = [0, 60, 120, 540, 600, 660, 3600].map(ts => ({ ts: ts * 1000 }))
  const b = a.map(({ ts }) => ({ ts: ts + 1000 }))
  const timeline = [...a, ...b].sort((p, q) => p.ts - q.ts)
  const gapLimit = Math.max(gapThreshold(a), gapThreshold(b))
  expect(findNearest(timeline, 30500, gapLimit)).toBe(a[1])
  expect(findNearest(timeline, 121000, gapLimit)).toBe(b[2])
  expect(findNearest(timeline, 330000, gapLimit)).toBe(null)
})

it("does not extend a fast probe's last sample into an outage when a slow probe is enabled", () => {
  const probe = (id: number, seconds: number[]) => {
    const visiblePoints = seconds.map(ts => ({
      ts: ts * 1000, raw: 13, smooth: 12, loss: 0, rawBand: null, smoothBand: null,
    }))
    return { id, visiblePoints, gapLimit: gapThreshold(visiblePoints) }
  }
  const fast = probe(1, [0, 10, 20, 30, 40, 900, 910, 920, 3600])
  const slow = probe(2, [0, 300, 600, 900, 1200, 3600])
  for (const visible of [[fast], [fast, slow], [slow, fast]]) {
    const { timeline, gapLimit } = probeTimeline(visible, true)
    expect(findNearest(timeline, 45000, gapLimit)?.ts).toBe(40000)
    expect(findNearest(timeline, 110000, gapLimit)).toBeNull()
    expect(findNearest(timeline, 840000, gapLimit)).toBeNull()
    if (visible.length === 2) {
      expect(findNearest(timeline, 240000, gapLimit)?.values).toEqual({ 2: { ms: 12, loss: 0 } })
      expect(Object.keys(findNearest(timeline, 900000, gapLimit)!.values)).toHaveLength(2)
    }
  }
  // Zoom may leave only the two endpoints of a long interruption plus
  // a single reading from a newly enabled probe with unknown cadence.
  const zoom = (s: typeof fast) => ({ ...s, visiblePoints: timeSlice(s.visiblePoints, [40000, 900000]) })
  const once = probe(3, [180])
  const { timeline, gapLimit } = probeTimeline([zoom(slow), once, zoom(fast)], false)
  expect(findNearest(timeline, 107000, gapLimit)).toBeNull()
  expect(findNearest(timeline, 180000, gapLimit)?.values).toEqual({ 3: { ms: 13, loss: 0 } })
  expect(findNearest(timeline, 200000, gapLimit)).toBeNull()
  expect(findNearest(timeline, 860000, gapLimit)).toBeNull()
  expect(findNearest(timeline, 890000, gapLimit)?.ts).toBe(900000)
})

it("reports the final visible bucket instead of the last success before an outage", () => {
  const rows = [21, 23, null, null, 0].map((raw, i) => ({ ts: i * 60000, raw, loss: raw === null ? 100 : 0 }))
  const within = (from: number, to: number) => computeSeriesStats(timeSlice(rows, [from * 60000, to * 60000]))
  expect(within(0, 1)).toMatchObject({ latest: 23, latestFailed: false, avg: 22 })
  expect(within(0, 2)).toMatchObject({ latest: null, latestFailed: true, avg: 22, p99: 23 })
  expect(within(0, 3)).toMatchObject({ latest: null, latestFailed: true, min: 21, max: 23, jitter: 2, loss: 50 })
  expect(within(2, 3)).toMatchObject({ latest: null, latestFailed: true, avg: null, loss: 100 })
  expect(within(3, 4)).toMatchObject({ latest: 0, latestFailed: false, avg: 0 })
  expect(within(5, 6)).toMatchObject({ latest: null, latestFailed: false, loss: null })
})

it("keeps a real reply when a partial loss bucket was rounded up to 100 percent", () => {
  // 100 failures and one zero-ms reply. The hub rounds bucket loss up.
  const mixed = [{ ts: 1000, raw: 0, loss: 100 }]
  const stats = computeSeriesStats(mixed)
  expect(stats).toMatchObject({ latest: 0, latestFailed: false, min: 0, p99: 0 })
  expect(seriesLossLabel(stats)).toBe(">99%")
  expect(probeBucketLoss(0, 100)).toBe(">99%")
  expect(probeBucketLoss(null, 100)).toBe("100%")
  expect(probeBucketLoss(20, 35)).toBe("35%")
  expect(seriesLossLabel(computeSeriesStats(mixed, 10000 / 101))).toBe("99.0%")
  expect(seriesLossLabel(computeSeriesStats([{ ts: 1000, raw: null, loss: 100 }]))).toBe("≈100.0%")
})

it("uses the server's sample-weighted loss instead of averaging unequal buckets", () => {
  const failed = { ts: 1000, raw: null, loss: 100 }
  const ok = { ts: 2000, raw: 20, loss: 0 }
  // One failure and 24 successes, or 24 failures and one success, in two buckets.
  for (const loss of [4, 96, 50]) {
    expect(computeSeriesStats([failed, ok], loss).loss).toBe(loss)
  }
  expect(computeSeriesStats([{ ...ok, loss: 1 }], 0).loss).toBe(0)
  expect(computeSeriesStats([failed, ok], 0.033).loss).toBe(0.033)
})

it("estimates missing or invalid overall loss from visible buckets only", () => {
  const points = [
    { ts: 1000, raw: null, loss: 100 },
    { ts: 2000, raw: 20 },
    { ts: 3000, raw: 21, loss: 20 },
  ]
  for (const loss of [undefined, -1, 101, NaN, Infinity]) {
    expect(computeSeriesStats(points, loss).loss).toBe(40)
  }
  expect(computeSeriesStats(timeSlice(points, [2000, 3000])).loss).toBe(10)
  expect(computeSeriesStats(timeSlice(points, [2000, 2000])).loss).toBe(0)
  expect(computeSeriesStats(timeSlice(points, [4000, 5000]), 40).loss).toBe(null)
})

it("distinguishes missing, estimated and very small loss percentages", () => {
  const points = [{ ts: 1000, raw: 20, loss: 5 }]
  expect(seriesLossLabel(computeSeriesStats([], 75))).toBe("—")
  expect(seriesLossLabel(computeSeriesStats(points))).toBe("≈5.0%")
  expect(seriesLossLabel(computeSeriesStats(points, 4))).toBe("4.0%")
  expect(seriesLossLabel(computeSeriesStats(points, 0.033))).toBe("<0.1%")
  expect(seriesLossLabel(computeSeriesStats(points, 99.98))).toBe(">99.9%")
  expect(seriesLossLabel(computeSeriesStats(points, 0))).toBe("0.0%")
  expect(seriesLossLabel(computeSeriesStats(points, 100))).toBe("100.0%")
})

const liveCheck = {
  last_ping_ms: 91, fail_rate_1h: 2, avg_ms_1h: 90, p99_ms_1h: 110,
  samples: [{ ts: 60, ok: true, ping_ms: 91, msg: "" }],
}

it("keeps the latest live response separate from pending, failed or empty history", () => {
  for (const rows of [null, []]) {
    expect(summarizePushSamples(rows, liveCheck)).toMatchObject({
      samples: [], count: 0, failRate: null, avg: null, p99: null, latest: 91,
    })
  }
})

it("does not borrow one-hour response times when every selected check failed", () => {
  const failed = { ts: 120, ok: false, ping_ms: null, msg: "timeout" }
  expect(summarizePushSamples([failed], liveCheck)).toMatchObject({
    count: 1, failRate: 100, avg: null, p99: null, min: null, max: null, latest: null,
  })
  const ok = { ts: 180, ok: true, ping_ms: 0, msg: "" }
  expect(summarizePushSamples([failed, ok], liveCheck)).toMatchObject({
    count: 2, failRate: 50, avg: 0, p99: 0, min: 0, max: 0, latest: 0,
  })
})

const compressedStats = {
  count: 60_000, failures: 1, truncated: true, fail_rate: 0,
  min_ms: 0, max_ms: 954, avg_ms: 23.6, p99_ms: 76, latest_ms: 48,
}

it("uses actual observations instead of treating failure-biased chart buckets as raw checks", () => {
  const chart = Array.from({ length: 715 }, (_, i) => ({
    ts: i + 1, ok: i !== 714, ping_ms: i === 714 ? null : 22, msg: "",
  }))
  const result = summarizePushSamples(chart, liveCheck, compressedStats)
  expect(result).toMatchObject({ count: 60_000, avg: 23.6, p99: 76, min: 0, max: 954 })
  expect(result.failRate).toBeCloseTo(100 / 60_000, 7)
  expect(result.samples).toHaveLength(715)
})

it("does not invent loss for an empty window or include negative latency in legacy summaries", () => {
  const rows = [0, 20, -1].map((ping_ms, ts) => ({ ts, ok: true, ping_ms, msg: "" }))
  expect(summarizePushSamples(rows, liveCheck)).toMatchObject({
    min: 0, max: 20, p99: 20, avg: 10, latest: null, count: 3, failRate: 0,
  })
  expect(summarizePushSamples([], liveCheck, {
    count: 0, failures: 0, fail_rate: 0, truncated: false, latest_ms: null, avg_ms: null, p99_ms: null, min_ms: null, max_ms: null,
  })).toMatchObject({ count: 0, avg: null, failRate: null })
})
