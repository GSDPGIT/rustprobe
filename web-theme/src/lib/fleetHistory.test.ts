import { expect, it, vi } from "vitest"
import { fetchNodeHistory, peekNodeHistory, type HistoryResponse } from "./fleetClient"

vi.mock("./demoPreviewNodes", () => ({ isDemoShowcaseHost: () => false }))

const history = (latency: number): HistoryResponse => ({
  metrics: [], ping: [{ ts: 60, task_id: 1, latency }], probes: {},
})
type Reply = (value: HistoryResponse | Error) => void

async function withHistory(check: (replies: Reply[]) => Promise<void>) {
  const replies: Reply[] = []
  vi.stubGlobal("fetch", () => new Promise<Response>((resolve, reject) => {
    replies.push(value => value instanceof Error ? reject(value) : resolve({ ok: true, json: async () => value } as Response))
  }))
  try {
    await check(replies)
  } finally {
    vi.unstubAllGlobals()
  }
}

it("keeps the refreshed history when the original request returns last", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(101, 24)
    const refresh = fetchNodeHistory(101, 24, "all", 480, true)
    replies[1](history(20))
    expect(await refresh).toEqual(history(20))
    replies[0](history(90))
    expect(await initial).toEqual(history(90))
    expect(peekNodeHistory(101, 24)).toEqual(history(20))
    expect(await fetchNodeHistory(101, 24)).toEqual(history(20))
    expect(replies).toHaveLength(2)
  }))

it("does not expose a superseded result while a forced refresh is pending", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(102, 24)
    const refresh = fetchNodeHistory(102, 24, "all", 480, true)
    replies[0](history(90))
    await initial
    expect(peekNodeHistory(102, 24)).toBe(null)
    const follower = fetchNodeHistory(102, 24)
    expect(replies).toHaveLength(2)
    replies[1](history(20))
    expect(await follower).toEqual(await refresh)
  }))

it("keeps a pending refresh shared after the older request fails", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(103, 24)
    const refresh = fetchNodeHistory(103, 24, "all", 480, true)
    replies[0](new Error("offline"))
    expect(await initial.catch(error => error.status)).toBe(0)
    const follower = fetchNodeHistory(103, 24)
    expect(replies).toHaveLength(2)
    replies[1](history(20))
    expect(await follower).toEqual(await refresh)
  }))

it("shares an in-flight refresh even if the hover had a usable cached history", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(105, 24, "ping")
    replies[0](history(80))
    await initial
    expect(peekNodeHistory(105, 24, "ping")).toEqual(history(80))
    const refresh = fetchNodeHistory(105, 24, "ping", 480, true)
    const peek = peekNodeHistory(105, 24, "ping")
    const follower = fetchNodeHistory(105, 24, "ping")
    replies[1](history(10))
    await refresh
    expect(await follower).toEqual(history(10))
    expect(peek).toBeNull()
    expect(replies).toHaveLength(2)
  }))

it("does not revive expired histories when the wall clock goes backwards", () =>
  withHistory(async replies => {
    const clock = vi.spyOn(Date, "now").mockReturnValue(100_000)
    try {
      const a = fetchNodeHistory(106, 1)
      const b = fetchNodeHistory(106, 6)
      replies[0](history(8))
      replies[1](history(9))
      await Promise.all([a, b])
      clock.mockReturnValue(189_999)
      expect(peekNodeHistory(106, 1)).toEqual(history(8))
      clock.mockReturnValue(190_000)
      expect(peekNodeHistory(106, 1)).toBeNull()
      clock.mockReturnValue(90_000)
      expect(peekNodeHistory(106, 6)).toBeNull()
      clock.mockReturnValue(110_000)
      expect(peekNodeHistory(106, 1)).toBeNull()
      expect(peekNodeHistory(106, 6)).toBeNull()
    } finally {
      clock.mockRestore()
    }
  }))

it("retains the last good cache if the latest refresh fails and an older refresh succeeds late", () =>
  withHistory(async replies => {
    const cached = fetchNodeHistory(104, 24)
    replies[0](history(10))
    await cached
    const older = fetchNodeHistory(104, 24, "all", 480, true)
    const newer = fetchNodeHistory(104, 24, "all", 480, true)
    replies[2](new Error("offline"))
    expect(await newer.catch(error => error.status)).toBe(0)
    replies[1](history(90))
    await older
    expect(peekNodeHistory(104, 24)).toEqual(history(10))
  }))
