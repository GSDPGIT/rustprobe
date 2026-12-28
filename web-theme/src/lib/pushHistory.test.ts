import { expect, it } from "vitest"
import { parsePushHistory, latestPushReading, pushFailureLabel } from "./pushHistory"
import { summarizePushSamples } from "./plotScales"

const live = { id: 3, last_push_at: 5000, last_status: "ok", last_ping_ms: 0, stale: false }
const point = { ts: 4999, ok: false, ping_ms: null, msg: "" }
const stats = {
  count: 60000, failures: 1, fail_rate: 0, truncated: true,
  avg_ms: 12, min_ms: 0, max_ms: 270, p99_ms: 35, latest_ms: 0,
}
const data = { check: live, samples: [point], hours: 168, stats }

it("preserves the returned window and keeps the last failed bucket out of the latest response", () => {
  const parsed = parsePushHistory(data, 3, 720)
  expect(parsed.hours).toBe(168)
  expect(parsed.stats?.truncated).toBe(true)
  const summary = summarizePushSamples(parsed.samples, live, parsed.stats)
  expect(summary).toMatchObject({ count: 60000, latest: 0, avg: 12, min: 0, max: 270, p99: 35 })
  expect(pushFailureLabel(summary.failRate)).toBe("<0.01%")
  expect(pushFailureLabel(100 - summary.failRate!)).toBe(">99.99%")
  expect(pushFailureLabel(0)).toBe("0.00%")
  expect(pushFailureLabel(100)).toBe("100.00%")
  expect(pushFailureLabel(null)).toBe("—")
})

it("prefers newer checks and expiry over stale chart responses", () => {
  const failed = { ...live, last_status: "fail", last_push_at: 5010, last_ping_ms: 11 }
  expect(latestPushReading(live, failed).tone).toBe("fail")
  expect(latestPushReading(failed, live).tone).toBe("fail")
  expect(latestPushReading(live, { ...live, stale: true }).text).toBe("已过期")
  expect(latestPushReading({ ...live, stale: true }, live).text).toBe("已过期")
  expect(latestPushReading(live, { ...failed, id: 4 }).text).toBe("0 ms")
})

it("orders fresh, stale and failed responses by time even across second and millisecond feeds", () => {
  const sec = 1770000000
  const healthy = { ...live, last_push_at: sec }
  const oldFailure = { ...live, last_push_at: sec * 1000 - 1, last_status: "fail" }
  expect(latestPushReading(healthy, oldFailure).text).toBe("0 ms")
  expect(latestPushReading(oldFailure, healthy).text).toBe("0 ms")
  expect(latestPushReading({ ...healthy, last_push_at: sec * 1000 }, { ...healthy, stale: true }).text).toBe("已过期")
  expect(latestPushReading(healthy, { ...oldFailure, last_push_at: sec * 1000 + 1 }).tone).toBe("fail")
})

it("keeps a never-reported check but refuses out-of-range chart timestamps", () => {
  expect(parsePushHistory({ samples: [], check: { ...live, last_push_at: 0 } }, 3, 1).check?.last_push_at).toBe(0)
  for (const ts of [-1, 1e24, Infinity]) {
    expect(() => parsePushHistory([{ ...point, ts }], 3, 1)).toThrow()
    expect(() => parsePushHistory({ samples: [], check: { ...live, last_push_at: ts } }, 3, 1)).toThrow()
  }
})

it("does not treat string flags as expiry or client refresh flags as history", () => {
  for (const stale of ["false", 1, {}, []]) {
    expect(() => parsePushHistory({ ...data, check: { ...live, stale } }, 3, 168)).toThrow()
  }
  const check = { ...live, last_push_at: 5010, last_ping_ms: 3, refreshState: "failed" }
  const parsed = parsePushHistory({ ...data, check }, 3, 168)
  expect(latestPushReading(live, parsed.check).text).toBe("3 ms")
  expect(check.refreshState).toBe("failed")
  const legacy = { id: 3, last_push_at: 5011, last_status: "ok", last_ping_ms: 0 }
  expect(parsePushHistory({ ...data, check: legacy }, 3, 168).check).toBe(legacy)
  expect(() => parsePushHistory({ ...data, check: false }, 3, 168)).toThrow()
})

it("rejects mismatched links and invalid window statistics", () => {
  for (const change of [{ check: { ...live, id: 9 } }, { hours: 999 }, { samples: [null] },
    { stats: { ...stats, count: 0 } }, { stats: { ...stats, min_ms: -2 } },
    { stats: { ...stats, failures: stats.count + 1 } }]) {
    expect(() => parsePushHistory({ ...data, ...change }, 3, 168)).toThrow()
  }
  expect(() => parsePushHistory({}, 3, 1)).toThrow()
})

it("orders and deduplicates repeated legacy rows in either epoch unit before summarizing", () => {
  const first = { ...point, ts: 1770000000 }
  const last = { ...first, ts: 1770000000001, ok: true, ping_ms: 0 }
  const raw = [last, { ...first, ts: first.ts * 1000 }, first]
  const { samples } = parsePushHistory(raw, 3, 1)
  expect(samples).toHaveLength(2)
  expect(summarizePushSamples(samples, null)).toMatchObject({ latest: 0, count: 2, failRate: 50 })
  expect(raw).toHaveLength(3)
  expect(raw[0]).toBe(last)
})

it("does not silently choose between contradictory samples or reinterpret server counts", () => {
  const first = { ...point, ts: 1770000000, ok: true, ping_ms: 4 }
  for (const change of [{ ok: false }, { ping_ms: 5 }, { msg: "different" }]) {
    expect(() => parsePushHistory([first, { ...first, ts: first.ts * 1000, ...change }], 3, 1)).toThrow()
  }
  expect(() => parsePushHistory({ ...data, samples: [first, first] }, 3, 168)).toThrow()
})

it("keeps original readings and removes non-text hover messages without mutating the input", () => {
  const good = { ...point, ts: 5000, msg: "timeout" }
  const clean = [good]
  expect(parsePushHistory(clean, 3, 1).samples).toBe(clean)
  for (const msg of [null, 0, ["other"], { toString: null }]) {
    const old = { ...point, msg }
    const parsed = parsePushHistory({ ...data, samples: [old] }, 3, 168)
    expect(parsed.samples).toEqual([point])
    expect(parsed.stats).toBe(stats)
    expect(old.msg).toBe(msg)
    expect(parsePushHistory([good, old], 3, 1).samples).toEqual([point, good])
    expect(() => parsePushHistory([old, point], 3, 1)).toThrow()
  }
})

it("summarizes a long bare series without passing one argument per sample", () => {
  const raw = Array.from({ length: 180000 }, (_, i) =>
    ({ ...point, ts: 1770000000 + i, ok: true, ping_ms: i % 100 }))
  const { samples } = parsePushHistory(raw, 3, 168)
  expect(summarizePushSamples(samples, null)).toMatchObject({
    count: 180000, avg: 49.5, min: 0, max: 99, p99: 98, latest: 99, failRate: 0,
  })
})

it("keeps legacy arrays, nested history and old rounded stats readable", () => {
  for (const value of [[point], { history: [point] }]) {
    const response = parsePushHistory(value, 3, 24)
    expect(summarizePushSamples(response.samples, live).failRate).toBe(100)
  }
  const old = parsePushHistory({ ...data, stats: { ...stats, failures: undefined, fail_rate: 12.5 } }, 3, 168)
  expect(summarizePushSamples(old.samples, live, old.stats).failRate).toBe(12.5)
})

it("identifies the smaller chart source window and rejects conflicting coverage", () => {
  const history = parsePushHistory({ ...data, chart_count: 15000 }, 3, 168)
  expect(history.chartCount).toBe(15000)
  for (const chart_count of [-1, 0, 60_001, 4.2]) {
    expect(() => parsePushHistory({ ...data, chart_count }, 3, 168)).toThrow()
  }
  const contradictory = [
    { count: 0, failures: 0 },
    { count: 1, failures: 0 },
    { count: 1, failures: 1 },
    { count: 60_000, failures: 1, avg_ms: 9000 },
  ]
  for (const change of contradictory) {
    expect(() => parsePushHistory({ ...data, stats: { ...stats, ...change } }, 3, 168)).toThrow()
  }
})
