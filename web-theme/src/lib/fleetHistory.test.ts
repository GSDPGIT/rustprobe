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
