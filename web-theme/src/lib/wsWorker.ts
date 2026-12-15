import { applyWsFrame, frameReader, watchStream, isStreamFrame, type Incident, type Node } from "./wsMerge"

export type WorkerCmd =
  | { cmd: "connect"; url: string }
  | { cmd: "disconnect" }
  | { cmd: "seed"; frame: unknown }
  | { cmd: "ingest"; data: string | Blob | ArrayBuffer }

type WorkerEvent =
  | { type: "changes"; size: number; updates: [number, Node][]; incidents?: Incident[] }
  | { type: "frame"; source: "stream" | "seed"; nodes: Node[]; incidents?: Incident[] }
  | { type: "silent" }
  | { type: "close"; everOpened: boolean }
export type WorkerMsg = WorkerEvent & { epoch: number }

let socket: ReturnType<typeof watchStream> | undefined
let currentNodes: Node[] | null = null
const read = frameReader()
let streamCurrent = false
let generation = 0
let epoch = 0

function post(msg: WorkerEvent) {
  self.postMessage({ ...msg, epoch } satisfies WorkerMsg)
}

function closeSocket() {
  generation++
  streamCurrent = false
  socket?.dispose()
  socket = undefined
}

function emitMerged(rawFrame: unknown, source: "stream" | "seed") {
  if (source === "seed" ? streamCurrent : !isStreamFrame(rawFrame, streamCurrent)) return false
  const previous = currentNodes
  const merged = applyWsFrame(previous, rawFrame)
  currentNodes = merged.nodes
  if (source === "stream") streamCurrent = true
  // Do not structured-clone every host for a sparse update. The main
  // thread has the same ordered baseline for this stream epoch.
  if (source === "stream" && previous?.length && previous.length === currentNodes.length
      && isStreamFrame(rawFrame, true) && rawFrame.type === "delta") {
    const updates: [number, Node][] = []
    const size = previous.length
    for (let i = 0; i < size && updates.length * 2 < size; i++) {
      if (previous[i] !== currentNodes[i]) updates.push([i, currentNodes[i]])
    }
    if (updates.length * 2 < size) {
      post({ type: "changes", updates, size, incidents: merged.incidents })
      return true
    }
  }
  post({ type: "frame", source, ...merged })
  return true
}

self.onmessage = (e: MessageEvent<WorkerCmd & { epoch: number }>) => {
  const msg = e.data
  if (!msg || typeof msg !== "object") return

  if (msg.cmd === "disconnect") {
    closeSocket()
    epoch = msg.epoch
    return
  }
  if (msg.epoch !== epoch) return

  if (msg.cmd === "seed") emitMerged(msg.frame, "seed")
  if (msg.cmd === "ingest") {
    const session = generation
    read(msg.data, frame => {
      if (session === generation) emitMerged(frame, "stream")
    })
  }
  if (msg.cmd !== "connect") return

  closeSocket()
  const closed = (everOpened: boolean) => {
    streamCurrent = false
    socket = undefined
    post({ type: "close", everOpened })
  }
  const session = generation
  try {
    socket = watchStream(msg.url, {
      resetOnOpen: true,
      data: chunk => read(chunk, frame => {
        if (session === generation && socket?.online() && emitMerged(frame, "stream")) socket.arm()
      }),
      silent: () => post({ type: "silent" }),
      closed,
    })
  } catch {
    closed(false)
  }
}
