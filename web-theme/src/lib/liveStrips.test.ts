import { afterEach, expect, it, vi } from "vitest"
import { normalizeFocusProbes } from "./fleetClient"
import { formatPushClock } from "../components/LinkHealthStrip"
import { startStripPoll, stripNotice, updateChecks, updateProbes } from "./liveStrips"
import { latestPushReading } from "./pushHistory"
import { focusReading, pushReading } from "./telemetryBars"

const push = {
  id: 7, name: "A", group_name: "", node_id: 1, chain: "", last_push_at: 1770000000,
  last_status: "ok", last_ping_ms: 18, last_msg: "", stale: false, samples: [],
  fail_rate_1h: 0, avg_ms_1h: 18, p99_ms_1h: 18, interval_secs: 30, grace_secs: 30, alert_after: 2,
}
const probe = {
  task_id: 9, name: "B", source: "ping" as const, chain: "", kind: "http", interval: 20,
  latest_ms: 2, fail_rate: 0, bars: [{ ts: 1770000000, ms: 2, ok: true }],
}
const checks = { checks: [push] }
const probes = { probes: { "1": probe } }

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

function monitor(onStart?: (background: boolean) => void) {
  vi.useFakeTimers()
  vi.stubGlobal("window", { setInterval, clearInterval })
  const pending: ((body: unknown) => void)[] = []
  vi.stubGlobal("fetch", vi.fn(() => new Promise((resolve, reject) => {
    pending.push(body => {
      if (body instanceof Error) reject(body)
      else if (typeof body === "number") resolve(new Response("", { status: body }))
      else resolve({ ok: true, json: async () => body })
    })
  })))
  const onProbes = vi.fn(), onChecks = vi.fn()
  const stop = startStripPoll(24, onProbes, onChecks, onStart)
  return { pending, stop, onProbes, onChecks }
}

it("keeps two feeds independent and reports failed updates before accepting an empty recovery", async () => {
  const { pending, stop, onProbes, onChecks } = monitor()
  pending[0](probes)
  pending[1](checks)
  await vi.advanceTimersByTimeAsync(60000)
  expect(onProbes).toHaveBeenCalledWith({ "1": [probe] })
  expect(onChecks).toHaveBeenCalledWith([push])
  pending[2](new Error("offline"))
  pending[3]({ items: [push] })
  await vi.advanceTimersByTimeAsync(60000)
  expect(onProbes).toHaveBeenLastCalledWith(null)
  expect(onChecks).toHaveBeenCalledTimes(2)
  pending[4]({ probes: {} })
  pending[5]([])
  await vi.advanceTimersByTimeAsync(1)
  expect(onProbes).toHaveBeenLastCalledWith({})
  expect(onChecks).toHaveBeenLastCalledWith([])
  stop()
})

it("keeps a recent feed, masks delayed foreground readings and restores only confirmed data", () => {
  const fresh = updateChecks({ rows: [], failed: false }, [push], 1000)
  expect(updateChecks(fresh, "resume", 60999)).toBe(fresh)
  expect(updateChecks(fresh, "tick", 61000)).toBe(fresh)
  for (const waiting of [updateChecks(fresh, "resume", 61000), updateChecks(fresh, "tick", 81000),
    updateChecks(fresh, "tick", 999)]) {
    expect(latestPushReading(waiting.rows[0]).text).toBe("更新中")
    expect(latestPushReading(waiting.rows[0], { ...push, last_push_at: push.last_push_at + 1 }).text).toBe("更新中")
    expect(waiting.rows[0].fail_rate_1h).toBeNull()
    expect(waiting.failed).toBe(false)
    const failed = updateChecks(waiting, null)
    expect(updateChecks(failed, "resume")).toBe(failed)
    expect(pushReading(failed.rows[0], true, false).text).toBe("Update failed")
    expect(pushReading(updateChecks(waiting, [push]).rows[0], true, false).text).toBe("18 ms")
  }
  const loaded = updateProbes({ rows: {}, failed: false }, { "1": [probe] }, 1000)
  const waiting = updateProbes(loaded, "resume", 310000)
  expect(focusReading(waiting.rows["1"][0], true, false)).toEqual({ tone: "warn", text: "Updating", rate: null })
  expect(waiting.rows["1"][0].bars).toBe(probe.bars)
})

it("drops late successes and failures from both a prior poll and a hidden dashboard", async () => {
  const { pending, stop, onProbes, onChecks } = monitor()
  await vi.advanceTimersByTimeAsync(60000)
  pending[2](probes)
  pending[3](checks)
  await vi.advanceTimersByTimeAsync(1)
  pending[0](new Error("late"))
  pending[1]({ checks: [] })
  await vi.advanceTimersByTimeAsync(60000)
  stop()
  pending[4](probes)
  pending[5](checks)
  await vi.advanceTimersByTimeAsync(60000)
  expect(pending).toHaveLength(6)
  expect(onProbes).toHaveBeenCalledExactlyOnceWith({ "1": [probe] })
  expect(onChecks).toHaveBeenCalledExactlyOnceWith([push])
})

it("does not replay requests until the next tick or mistake a broken response for an empty list", async () => {
  const { pending, stop, onProbes, onChecks } = monitor()
  pending[0](Object.assign(new Error("timeout"), { name: "TimeoutError" }))
  pending[1]({ checks: null })
  await vi.advanceTimersByTimeAsync(59999)
  expect(pending).toHaveLength(2)
  expect(onProbes).toHaveBeenLastCalledWith(null)
  expect(onChecks).toHaveBeenLastCalledWith(null)
  await vi.advanceTimersByTimeAsync(1)
  pending[2]({ probes: { "1": { ...probe, bars: [null] } } })
  pending[3]({ checks: [{ ...push, samples: [null] }] })
  await vi.advanceTimersByTimeAsync(1)
  expect(onProbes.mock.calls).toEqual([[null], [null]])
  expect(onChecks.mock.calls).toEqual([[null], [null]])
  stop()
})

it("keeps card samples in the same order as history and refuses conflicts at one instant", async () => {
  const { pending, stop, onChecks } = monitor()
  const first = { ts: 1770000000, ok: false, ping_ms: null, msg: "" }
  const last = { ...first, ts: 1770000000001, ok: true, ping_ms: 3 }
  const raw = [last, first, first]
  pending[0](probes)
  pending[1]({ checks: [{ ...push, samples: raw }] })
  await vi.advanceTimersByTimeAsync(60000)
  expect(onChecks.mock.calls[0][0][0].samples).toEqual([first, last])
  expect(raw).toEqual([last, first, first])
  pending[2](probes)
  pending[3]({ checks: [{ ...push, samples: [first, { ...last, ts: first.ts * 1000 }] }] })
  await vi.advanceTimersByTimeAsync(1)
  expect(onChecks).toHaveBeenLastCalledWith(null)
  stop()
})

it("orders pinned readings without changing the response and counts overlap just once", () => {
  const old = { ts: 1770000000, ok: false, ms: null }
  const current = { ts: 1770000000001, ok: true, ms: 0 }
  const rows = [current, old, { ...old, ts: old.ts * 1000 }]
  const response = { ...probe, bars: rows, latest_ms: null, fail_rate: 66.7 }
  const [card] = normalizeFocusProbes({ nodes: { "1": [response] } })["1"]
  expect(focusReading(card, false, false)).toEqual({ text: "0 ms", tone: "ok", rate: 50 })
  expect(card.bars).toEqual([old, current])
  expect(rows).toHaveLength(3)
  expect(rows[0]).toBe(current)
  expect(response.latest_ms).toBeNull()
  expect(normalizeFocusProbes(probes)["1"][0]).toBe(probe)
})

it("uses the freshest pin and never presents stale summary values on an empty timeline", () => {
  const current = { ts: 1770000010, ok: false, ms: null }
  const [empty, failed] = normalizeFocusProbes({ "1": [
    { ...probe, bars: [] }, { ...probe, bars: [current, ...probe.bars] },
  ] })["1"]
  expect(focusReading(empty, true, false)).toMatchObject({ text: "No data", rate: null })
  expect(focusReading(failed, true, false)).toMatchObject({ text: "Timeout", rate: 50 })
  expect(failed.latest_ms).toBeNull()
})

it("treats conflicting or invalid pin observations as a failed refresh while checks stay live", async () => {
  const { pending, stop, onProbes, onChecks } = monitor()
  const same = { ...probe.bars[0], ts: probe.bars[0].ts * 1000 }
  for (const bad of [{ ...same, ms: 3 }, { ...same, ok: false, ms: null },
    { ...same, ts: 0 }, { ...same, ts: 1.5 }, { ...same, ts: 1770000001, ms: -1 }]) {
    const i = pending.length - 2
    pending[i]({ probes: { "1": { ...probe, bars: [...probe.bars, bad] } } })
    pending[i + 1](checks)
    await vi.advanceTimersByTimeAsync(60000)
    expect(onProbes).toHaveBeenLastCalledWith(null)
    expect(onChecks).toHaveBeenLastCalledWith([push])
  }
  stop()
})

it("isolates broken pins across a fleet and keeps valid slots on the same node", async () => {
  const { pending, stop, onProbes } = monitor()
  const fleet = Object.fromEntries(Array.from({ length: 500 }, (_, i) => [i + 1, probe]))
  const broken = { ...probe, name: "unavailable", bars: [null], latest_ms: 999 }
  pending[0]({ probes: { ...fleet, "211": [broken, probe], "382": null } })
  pending[1](checks)
  await vi.advanceTimersByTimeAsync(60000)
  const before = updateProbes({ rows: {}, failed: false }, { "501": [probe], "211": [probe] })
  const feed = updateProbes(before, onProbes.mock.calls[0][0], 1000)
  expect(Object.keys(feed.rows)).toHaveLength(500)
  expect(feed.rows["501"]).toBeUndefined()
  expect(feed.rows["211"][0]).toMatchObject({ name: "unavailable", bars: [], latest_ms: null })
  expect(feed.rows["211"][1]).toBe(probe)
  expect(focusReading(feed.rows["382"][0], false, false)).toEqual({ text: "更新失败", tone: "warn", rate: null })
  expect(focusReading(feed.rows["500"][0], false, false).text).toBe("2 ms")
  expect(feed).toMatchObject({ failed: false, partial: 2 })
  const waiting = updateProbes(feed, "resume", 90000)
  expect(waiting).toMatchObject({ partial: 2 })
  expect(waiting.rows["211"][0].refreshState).toBe("failed")
  expect(waiting.rows["211"][1].refreshState).toBe("waiting")
  expect(updateProbes(feed, "denied")).toEqual({ rows: {}, failed: true })
  pending[2]({ probes: fleet })
  pending[3](checks)
  await vi.advanceTimersByTimeAsync(1)
  const fresh = updateProbes(waiting, onProbes.mock.calls[1][0])
  expect(fresh.rows["211"]).toEqual([probe])
  expect(fresh.partial).toBeUndefined()
  stop()
})

it("distinguishes partial probe errors from late checks and ignores server UI flags", () => {
  const rows = normalizeFocusProbes({ "1": { ...probe, refreshState: "failed" } })
  expect(focusReading(rows["1"][0], false, false).text).toBe("2 ms")
  expect(stripNotice(false, false, false, false, 3)).toContain("3 个节点")
  expect(stripNotice(true, false, true, false, 3)).toMatch(/Link updates.*3 nodes/)
  expect(stripNotice(false, false, false, true, 1)).toContain("1 台")
  expect(() => normalizeFocusProbes({ "1": probe, "bad id": probe })).toThrow()
})

it("keeps other links live when just one response history is damaged", async () => {
  const { pending, stop, onChecks } = monitor()
  const broken = { ...push, id: 8, samples: [null], last_msg: "old response", last_ping_ms: 15 }
  pending[0](probes)
  pending[1]({ checks: [{ ...push, refreshState: "waiting" }, broken] })
  await vi.advanceTimersByTimeAsync(60000)
  const feed = updateChecks({ rows: [], failed: false }, onChecks.mock.calls[0][0], 1000)
  expect(feed).toMatchObject({ failed: false, partial: 1 })
  expect(latestPushReading(feed.rows[0]).text).toBe("18 ms")
  expect(feed.rows[1]).toMatchObject({ id: 8, node_id: 1, last_msg: "", last_ping_ms: null, samples: [], fail_rate_1h: null })
  expect(latestPushReading(feed.rows[1], { ...push, id: 8 }).text).toBe("更新失败")
  const waiting = updateChecks(feed, "resume", 65000)
  expect(waiting.rows.map(row => row.refreshState)).toEqual(["waiting", "failed"])
  expect(stripNotice(false, false, false, false, 2, 1)).toMatch(/1 条链路.*2 个节点/)
  expect(updateChecks(feed, "denied")).toEqual({ rows: [], failed: true })
  pending[2](probes)
  pending[3]({ checks: [push, { ...push, id: 8 }] })
  await vi.advanceTimersByTimeAsync(1)
  const fresh = updateChecks(waiting, onChecks.mock.calls[1][0])
  expect(fresh.partial).toBeUndefined()
  expect(fresh.rows[1].refreshState).toBeUndefined()
  stop()
})

it("keeps broken optional text and settings out of link tooltips, including failed slots", async () => {
  const { pending, stop, onChecks } = monitor()
  const badText = { toString: null }
  const bad = { ...push, chain: ["wrong"], last_msg: badText, interval_secs: badText, grace_secs: -1, alert_after: 1.5 }
  const sample = { ts: push.last_push_at, ok: true, ping_ms: 18, msg: ["wrong"] }
  const good = { ...push, id: 9, grace_secs: 0, last_msg: "fine", chain: "A → B" }
  pending[0](probes)
  pending[1]({ checks: [{ ...bad, samples: [sample] }, { ...bad, id: 8, samples: [null] }, good] })
  await vi.advanceTimersByTimeAsync(1)
  const feed = updateChecks({ rows: [], failed: false }, onChecks.mock.calls[0][0])
  stop()
  expect(feed.partial).toBe(1)
  for (const row of feed.rows.slice(0, 2)) {
    expect(() => String(row.last_msg)).not.toThrow()
    expect(row).toMatchObject({ chain: "", last_msg: "", interval_secs: null, grace_secs: null, alert_after: null })
  }
  expect(pushReading(feed.rows[0], false, false).text).toBe("18 ms")
  expect(feed.rows[0].samples).toEqual([{ ...sample, msg: "" }])
  expect(feed.rows[2]).toEqual(good)
})

it("rejects ambiguous routing even when other links have valid samples", async () => {
  const { pending, stop, onChecks } = monitor()
  for (const patch of [{ id: 7 }, { node_id: "2" }, { node_id: 2.5 }, { node_id: 2 ** 54 }]) {
    const i = pending.length - 2
    pending[i](probes)
    pending[i + 1]({ checks: [push, { ...push, id: 8, ...patch }] })
    await vi.advanceTimersByTimeAsync(60000)
    expect(onChecks).toHaveBeenLastCalledWith(null)
  }
  stop()
})

it("does not let invalid clock or expiry data change the status of other links", async () => {
  const { pending, stop, onChecks } = monitor()
  const bad = [{ stale: "false" }, { last_push_at: 1e24 }, { last_push_at: "invalid" }, { last_status: null }]
  pending[0](probes)
  pending[1]({ checks: [push, ...bad.map((patch, i) => ({ ...push, id: i + 8, ...patch }))] })
  await vi.advanceTimersByTimeAsync(1)
  const feed = updateChecks({ rows: [], failed: false }, onChecks.mock.calls[0][0])
  expect(feed.partial).toBe(4)
  expect(latestPushReading(feed.rows[0]).text).toBe("18 ms")
  for (const row of feed.rows.slice(1)) {
    expect(pushReading(row, true, false).text).toBe("Update failed")
    expect(formatPushClock(row.last_push_at)).toBe("")
  }
  stop()
})

it("does not advertise cached latency or failure rates as current after a failed refresh", () => {
  const missed = { ...push, refreshState: "failed" as const }
  expect(pushReading(missed, false, false)).toEqual({ tone: "warn", text: "更新失败" })
  expect(focusReading({ ...probe, refreshState: "failed" }, true, false))
    .toEqual({ tone: "warn", text: "Update failed", rate: null })
  expect(pushReading(push, true, false).text).toBe("18 ms")
})

it("does not throw or turn invalid link timestamps into a green reading", () => {
  expect(formatPushClock(push.last_push_at)).toEqual(formatPushClock(push.last_push_at * 1000))
  for (const ts of [NaN, Infinity, 1e24, -1, 0]) {
    expect(formatPushClock(ts)).toBe("")
    expect(pushReading({ ...push, last_push_at: ts }, true, false).tone).toBe("warn")
  }
})

it("retains the selected history while masking current rates and accepts a new success", () => {
  const stale = updateChecks({ rows: [push], failed: false }, null)
  expect(stale.rows[0].samples).toBe(push.samples)
  expect(stale.rows[0].fail_rate_1h).toBeNull()
  expect(push.fail_rate_1h).toBe(0)
  expect(latestPushReading(stale.rows[0], push).text).toBe("更新失败")
  expect(latestPushReading(stale.rows[0], { ...push, last_push_at: push.last_push_at + 1 }).text).toBe("更新失败")
  expect(updateChecks(stale, null)).toBe(stale)
  expect(updateChecks(stale, []).rows).toEqual([])
  expect(updateChecks(stale, [push])).toMatchObject({ rows: [push], failed: false })
  const cached = updateProbes({ rows: { "1": [probe] }, failed: false }, null)
  expect(cached.rows["1"][0].bars).toBe(probe.bars)
  expect(focusReading(cached.rows["1"][0], false, true)).toEqual({ tone: "warn", text: "更新失敗", rate: null })
  expect(updateProbes(cached, null)).toBe(cached)
  expect(updateProbes(cached, {})).toMatchObject({ rows: {}, failed: false })
})

it("distinguishes individual feed outages, including the first read with no previous rows", () => {
  expect(stripNotice(false, false, false, false)).toBe("")
  expect(stripNotice(true, true, false, false)).toContain("链路与探测")
  expect(stripNotice(false, true, true, false)).toContain("Probe")
  expect(stripNotice(true, false, false, true)).toContain("リンク")
  expect(updateChecks({ rows: [], failed: false }, null).failed).toBe(true)
})

it("clears the last timeline if access is denied, even when a prior network failure was already visible", async () => {
  const { pending, stop, onProbes, onChecks } = monitor()
  pending[0](401)
  pending[1](403)
  await vi.advanceTimersByTimeAsync(1)
  stop()
  const oldPush = updateChecks({ rows: [push], failed: false }, null)
  const oldProbe = updateProbes({ rows: { "1": [probe] }, failed: false }, null)
  expect(updateChecks(oldPush, onChecks.mock.calls[0][0])).toEqual({ rows: [], failed: true })
  expect(updateProbes(oldProbe, onProbes.mock.calls[0][0])).toEqual({ rows: {}, failed: true })
})

it("marks long-hidden and suspended readings as pending before accepting a new response", async () => {
  const onStart = vi.fn()
  const { pending, stop, onProbes, onChecks } = monitor(onStart)
  expect(onStart).toHaveBeenCalledExactlyOnceWith(false)
  // A sleeping computer may resume the response callback before its interval.
  vi.setSystemTime(Date.now() + 600_000)
  pending[0](probes)
  pending[1](checks)
  await vi.advanceTimersByTimeAsync(1)
  expect(onChecks).toHaveBeenCalledExactlyOnceWith(null)
  expect(onProbes).toHaveBeenCalledExactlyOnceWith(null)
  await vi.advanceTimersByTimeAsync(60000)
  expect(onStart).toHaveBeenLastCalledWith(true)
  stop()
})
