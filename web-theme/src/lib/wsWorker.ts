import { applyWsFrame, frameReader, watchStream, isStreamFrame, type Incident, type Node } from "./wsMerge"

export type WorkerCmd =
  | { cmd: "connect"; url: string }
  | { cmd: "disconnect" }
  | { cmd: "seed"; frame: unknown }
  | { cmd: "ingest"; data: string | Blob | ArrayBuffer }

type WorkerEvent =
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
  const merged = applyWsFrame(currentNodes, rawFrame)
  currentNodes = merged.nodes
  if (source === "stream") streamCurrent = true
  post({ type: "frame", source, nodes: merged.nodes, incidents: merged.incidents })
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
