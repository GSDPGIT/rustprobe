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

const measured = {
  uptime: 10, cpu: 5, load: [1, 0, 0], mem_total: 1024, mem_used: 10, swap_total: 0, swap_used: 0,
  disk_total: 4096, disk_used: 100, net_rx: 8, net_tx: 4, total_rx: 500, total_tx: 300,
  month_rx: 50, month_tx: 30, tcp: 1, udp: 0, procs: 3,
}
const snapshot = (online: boolean) => ({ nodes: [{ id: 1, online, metrics: measured }, { id: 2, online: true }] })

it("separates a healthy poll without network data from an idle measurement", () =>
  withPolling(async nodes => {
    nodes[0](snapshot(true))
    await vi.advanceTimersByTimeAsync(1)
    expect(speedHistory.get(null)).toEqual([{ rx: 8, tx: 4 }])
    nodes[1](snapshot(false))
    await vi.advanceTimersByTimeAsync(1)
    expect(view.syncDegraded).toBe(false)
    expect(speedHistory.size).toBe(0)
    await vi.advanceTimersByTimeAsync(5000)
    nodes[2]({ nodes: [{ id: 1, online: true, metrics: { ...measured, net_rx: 0, net_tx: 0 } }] })
    await vi.advanceTimersByTimeAsync(1)
    expect(speedHistory.get(null)).toEqual([{ rx: 0, tx: 0 }])
  }))

it.each([
  "{",
  JSON.stringify({ type: "delta", ts: 20, upserts: {} }),
  JSON.stringify({ type: "delta", ts: 20, removed: ["1"] }),
  JSON.stringify({ type: "delta", ts: 20, incidents: {} }),
  JSON.stringify({ type: "delta", ts: 20, upserts: [{ id: 1, node: { id: 2 } }] }),
  JSON.stringify({ type: "snapshot", nodes: null }),
])("stops applying deltas after a lost live update and restores the baseline: %s", async broken => {
  const sockets: LocalSocket[] = []
  class LocalSocket {
    static OPEN = 1
    readyState = 1
    onmessage!: (event: { data: string }) => void
    constructor() { sockets.push(this) }
    close() { this.readyState = 3 }
  }
  await withPolling(async nodes => {
    const [socket] = sockets
    const received = socket.onmessage
    received({ data: JSON.stringify({ type: "snapshot", ...snapshot(true) }) })
    await vi.advanceTimersByTimeAsync(1)
    const before = view.lastSyncedAt
    received({ data: broken })
    const delta = { data: JSON.stringify({ type: "delta", ts: 21, removed: [1] }) }
    received(delta)
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.map(n => n.id)).toEqual([1, 2])
    expect(view.syncDegraded).toBe(true)
    expect(view.lastSyncedAt).toBe(before)
    expect(socket.readyState).toBe(3)
    expect(nodes).toHaveLength(2)
    nodes[1](snapshot(false))
    await vi.advanceTimersByTimeAsync(1100)
    expect(sockets).toHaveLength(2)
    sockets[1].onmessage(delta)
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.[0].online).toBe(false)
    sockets[1].onmessage({ data: JSON.stringify({ type: "snapshot", ...snapshot(true) }) })
    sockets[1].onmessage(delta)
    await vi.advanceTimersByTimeAsync(1)
    expect(view.nodes?.map(n => n.id)).toEqual([2])
    expect(view.syncDegraded).toBe(false)
  }, () => vi.stubGlobal("WebSocket", LocalSocket))
})

it("keeps 500-node histories bounded over one simulated hour and starts a new trace after a three-minute outage", () =>
  withPolling(async (nodes, incidents) => {
    const fleet = { nodes: Array.from({ length: 500 }, (_, i) => ({
      id: i + 1, online: true, country: i % 2 ? "GB" : "UK", group: String(i % 10), metrics: measured,
    })) }
    // At entry the initial request and first five-second timer have fired.
    nodes[0](fleet)
    incidents[0]({ incidents: [] })
    await vi.advanceTimersByTimeAsync(1)
    for (let tick = 1; tick <= 720; tick++) {
      if (tick > 1) await vi.advanceTimersByTimeAsync(4999)
      const down = tick >= 360 && tick < 396
      nodes[tick](down ? new Error("offline") : fleet)
      incidents[tick](down ? new Error("offline") : { incidents: [] })
      await vi.advanceTimersByTimeAsync(1)
      if (tick === 395) expect(view.syncDegraded).toBe(true)
      if (tick === 396) expect(speedHistory.get(null)).toHaveLength(1)
    }
    expect(nodes).toHaveLength(721)
    expect(incidents).toHaveLength(721)
    expect(view.nodes).toHaveLength(500)
    expect(view.syncDegraded).toBe(false)
    expect(speedHistory.size).toBe(12)
    expect(speedHistory.get(null)?.at(-1)).toEqual({ rx: 4000, tx: 2000 })
    for (const history of speedHistory.values()) expect(history).toHaveLength(60)
  }))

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
