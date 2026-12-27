import { expect, it, vi } from "vitest"
import { speedHistory, useNodes } from "./fleetClient"

type View = Omit<ReturnType<typeof useNodes>, "retryNow">
type Reply = (body: unknown) => void
let view: View
vi.mock("./demoPreviewNodes", () => ({ isDemoShowcaseHost: () => false }))
vi.mock("preact/hooks", () => ({
  useState(initial: View) {
    view = initial
    return [initial, (update: (previous: View) => View) => { view = update(view) }]
  },
  useRef: (current: unknown) => ({ current }),
  useCallback: (callback: unknown) => callback,
  useEffect: (mount: () => void) => mount(),
}))
vi.mock("../../../web-shared/viewport.ts", () => ({
  whileVisible: (begin: () => void) => ({ dispose: begin() }),
  disposeTogether: () => () => {},
}))

function PollingHarness() {
  return useNodes()
}

async function withPolling(check: (nodes: Reply[], incidents: Reply[]) => Promise<void>) {
  const nodes: Reply[] = [], incidents: Reply[] = []
  vi.useFakeTimers()
  vi.stubGlobal("location", { protocol: "https:", host: "example.invalid" })
  vi.stubGlobal("Worker", undefined)
  vi.stubGlobal("WebSocket", undefined)
  vi.stubGlobal("fetch", (url: string) => new Promise<Response>((resolve, reject) => {
    const replies = url === "/api/nodes" ? nodes : incidents
    replies.push(body => body instanceof Error ? reject(body) : resolve({ ok: true, json: async () => body } as Response))
  }))
  try {
    PollingHarness()
    await vi.advanceTimersByTimeAsync(5000)
    await check(nodes, incidents)
  } finally {
    speedHistory.clear()
    vi.useRealTimers()
    vi.unstubAllGlobals()
  }
}

const snapshot = (online: boolean) => ({ nodes: [{ id: 1, online }, { id: 2, online: true }] })

it("keeps the recovered fleet and resolved incidents when an older poll arrives late", () =>
  withPolling(async (nodes, incidents) => {
    nodes[1](snapshot(true))
    incidents[1]({ incidents: [] })
    await vi.advanceTimersByTimeAsync(1)
    const synced = view.lastSyncedAt
    nodes[0](snapshot(false))
    incidents[0]({ incidents: [{ id: 7, status: "investigating" }] })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(true)
    expect(view.incidents).toEqual([])
    expect(view.lastSyncedAt).toBe(synced)
    expect(speedHistory.get(null)).toHaveLength(1)
  }))

it("ignores a late failure without starving the independently delayed incident poll", () =>
  withPolling(async (nodes, incidents) => {
    nodes[1](snapshot(true))
    await vi.advanceTimersByTimeAsync(1)
    nodes[0](new Error("offline"))
    incidents[0]({ incidents: [{ id: 7 }] })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.syncDegraded).toBe(false)
    expect(view.error).toBe(null)
    expect(view.incidents).toEqual([{ id: 7 }])
  }))

it("accepts slow node data while a newer poll is pending, without rolling back incidents", () =>
  withPolling(async (nodes, incidents) => {
    incidents[1]({ incidents: [] })
    await vi.advanceTimersByTimeAsync(1)
    nodes[0]({ ...snapshot(false), incidents: [{ id: 7 }] })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(false)
    expect(view.incidents).toEqual([])
    nodes[1](snapshot(true))
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(true)
  }))
