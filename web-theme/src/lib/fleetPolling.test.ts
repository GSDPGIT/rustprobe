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

function PollingHarness() {
  return useNodes()
}

async function withPolling(check: (nodes: Reply[], incidents: Reply[]) => Promise<void>, setup?: () => void) {
  const nodes: Reply[] = [], incidents: Reply[] = []
  vi.useFakeTimers()
  vi.stubGlobal("location", { protocol: "https:", host: "example.invalid" })
  vi.stubGlobal("Worker", undefined)
  vi.stubGlobal("WebSocket", undefined)
  vi.stubGlobal("document", { visibilityState: "visible", hidden: false, addEventListener() {}, removeEventListener() {} })
  vi.stubGlobal("fetch", (url: string) => new Promise<Response>((resolve, reject) => {
    const replies = url === "/api/nodes" ? nodes : incidents
    replies.push(body => body instanceof Error ? reject(body) : resolve({ ok: true, json: async () => body } as Response))
  }))
  try {
    setup?.()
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

it("requires a fresh baseline after the stream worker fails and ignores its queued messages", async () => {
  const workers: FakeWorker[] = [], sockets: FakeSocket[] = []
  class FakeWorker {
    onmessage!: (event: { data: unknown }) => void
    onerror!: () => void
    constructor() { workers.push(this) }
    postMessage() {}
    terminate() {}
  }
  class FakeSocket {
    static OPEN = 1
    readyState = 1
    onmessage!: (event: { data: string }) => void
    constructor() { sockets.push(this) }
    close() {}
  }
  await withPolling(async nodes => {
    const [worker] = workers
    const message = worker.onmessage
    message({ data: { type: "frame", source: "stream", epoch: 0, ...snapshot(true) } })
    expect(view.nodes?.[0].online).toBe(true)
    worker.onerror()
    const [socket] = sockets
    socket.onmessage({ data: JSON.stringify({ type: "delta", ts: 33, removed: [1] }) })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.map(n => n.id)).toEqual([1, 2])
    expect(view.syncDegraded).toBe(true)
    expect(nodes).toHaveLength(2)
    nodes[1](snapshot(false))
    await vi.advanceTimersByTimeAsync(1)
    message({ data: { type: "frame", source: "stream", epoch: 0, ...snapshot(true) } })
    expect(view.nodes?.[0].online).toBe(false)
    socket.onmessage({ data: JSON.stringify({ type: "snapshot", ...snapshot(true) }) })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(true)
    expect(view.syncDegraded).toBe(false)
  }, () => {
    vi.stubGlobal("Worker", FakeWorker)
    vi.stubGlobal("WebSocket", FakeSocket)
  })
})

it("lets the next tick retry both timed-out polls without starting extra request chains", () =>
  withPolling(async (nodes, incidents) => {
    nodes[0](snapshot(true))
    await vi.advanceTimersByTimeAsync(1)
    const timeout = Object.assign(new Error("timed out"), { name: "TimeoutError" })
    nodes[1](timeout)
    incidents[1](timeout)
    await vi.advanceTimersByTimeAsync(1)
    expect([nodes.length, incidents.length]).toEqual([2, 2])
    expect(view.syncDegraded).toBe(true)
    await vi.advanceTimersByTimeAsync(5000)
    expect([nodes.length, incidents.length]).toEqual([3, 3])
    nodes[2](snapshot(false))
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(false)
    expect(view.syncDegraded).toBe(false)
  }))

it("does not advance the sync clock or reuse stale samples on an incomplete node response", () =>
  withPolling(async (nodes, incidents) => {
    nodes[0](snapshot(true))
    incidents[0]({ incidents: [{ id: 7 }] })
    await vi.advanceTimersByTimeAsync(1)
    const synced = view.lastSyncedAt
    nodes[1]({ incidents: [] })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.lastSyncedAt).toBe(synced)
    expect(view.nodes?.[0].online).toBe(true)
    expect(view.incidents).toEqual([{ id: 7 }])
    expect(view.syncDegraded).toBe(true)
    expect(speedHistory.get(null)).toHaveLength(1)
    await vi.advanceTimersByTimeAsync(5000)
    nodes[2]({ nodes: [] })
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes).toEqual([])
    expect(view.syncDegraded).toBe(false)
  }))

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
