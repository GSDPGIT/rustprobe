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
  } finally {
    vi.unstubAllGlobals()
  }
})
