import { expect, it, vi } from "vitest"
import type { WorkerCmd, WorkerMsg } from "./wsWorker"

it("keeps the REST seed until a live baseline and discards later seeds", async () => {
  type Command = WorkerCmd & { epoch: number }
  const worker = {
    onmessage: null as ((event: { data: Command }) => void) | null,
    postMessage: vi.fn<(message: WorkerMsg) => void>(),
  }
  vi.stubGlobal("self", worker)
  try {
    await import("./wsWorker")
    const send = (data: Command) => worker.onmessage?.({ data })
    const seeded = { nodes: [{ id: 7, metrics: null }], incidents: [] }
    const seed: Command = { cmd: "seed", epoch: 1, frame: seeded }

    send({ cmd: "disconnect", epoch: 1 })
    send({ cmd: "ingest", epoch: 1, data: '{"type":"delta","ts":1,"removed":[7]}' })
    send(seed)
    send({ cmd: "ingest", epoch: 1, data: '{"type":"snapshot","nodes":[],"incidents":[]}' })

    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenCalledTimes(2))
    expect(worker.postMessage.mock.calls.map(([message]) => message)).toEqual([
      { type: "frame", source: "seed", epoch: 1, ...seeded },
      { type: "frame", source: "stream", epoch: 1, nodes: [], incidents: [] },
    ])

    send(seed)
    expect(worker.postMessage).toHaveBeenCalledTimes(2)
    send({ cmd: "disconnect", epoch: 2 })
    send(seed)
    expect(worker.postMessage).toHaveBeenCalledTimes(2)
    send({ ...seed, epoch: 2 })
    expect(worker.postMessage).toHaveBeenLastCalledWith({ type: "frame", source: "seed", epoch: 2, ...seeded })

    const live = Array.from({ length: 4 }, (_, id) => ({ id, online: true, metrics: null }))
    const ingest = (data: object) => send({ cmd: "ingest", epoch: 2, data: JSON.stringify(data) })
    ingest({ type: "snapshot", nodes: live })
    ingest({ type: "delta", ts: 50, upserts: [{ id: 2, node: { ...live[2], online: false } }] })
    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenLastCalledWith({
      type: "changes", epoch: 2, size: 4, updates: [[2, { ...live[2], online: false }]],
    }))
    ingest({ type: "delta", ts: 51, removed: [2] })
    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenLastCalledWith({
      type: "frame", source: "stream", epoch: 2, nodes: [live[0], live[1], live[3]],
    }))

    for (const [i, broken] of ["{", '{"type":"delta","ts":55,"upserts":[null]}'].entries()) {
      const epoch = i + 3
      send({ cmd: "disconnect", epoch })
      const data = (data: string) => send({ cmd: "ingest", epoch, data })
      worker.postMessage.mockClear()
      data(JSON.stringify({ type: "snapshot", nodes: live }))
      data(broken)
      data('{"type":"delta","ts":56,"removed":[1]}')
      await vi.waitFor(() => expect(worker.postMessage).toHaveBeenCalledTimes(2))
      expect(worker.postMessage).toHaveBeenLastCalledWith({ type: "gap", epoch })
    }

    // Worker-owned sockets use the same recovery path. A decode already
    // queued for a closed socket cannot invalidate its replacement.
    const sockets: LocalSocket[] = []
    class LocalSocket {
      static OPEN = 1
      readyState = 1
      onmessage!: (event: { data: string }) => void
      constructor() { sockets.push(this) }
      close() { this.readyState = 3 }
    }
    vi.stubGlobal("WebSocket", LocalSocket)
    const connect = (epoch: number) => {
      send({ cmd: "disconnect", epoch })
      send({ cmd: "connect", epoch, url: "wss://example.invalid" })
      const socket = sockets.at(-1)!
      socket.onmessage({ data: JSON.stringify({ type: "snapshot", nodes: live }) })
      return socket
    }
    const first = connect(5)
    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenLastCalledWith(expect.objectContaining({ epoch: 5 })))
    first.onmessage({ data: "{" })
    worker.postMessage.mockClear()
    const second = connect(6)
    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenCalledTimes(1))
    expect(worker.postMessage).toHaveBeenLastCalledWith(expect.objectContaining({ type: "frame", epoch: 6 }))
    second.onmessage({ data: "{" })
    second.onmessage({ data: '{"type":"delta","ts":60,"removed":[2]}' })
    await vi.waitFor(() => expect(worker.postMessage).toHaveBeenCalledTimes(2))
    expect(worker.postMessage).toHaveBeenLastCalledWith({ type: "gap", epoch: 6 })
    expect(sockets.map(socket => socket.readyState)).toEqual([3, 3])
  } finally {
    worker.onmessage?.({ data: { cmd: "disconnect", epoch: 7 } })
    vi.unstubAllGlobals()
  }
})
