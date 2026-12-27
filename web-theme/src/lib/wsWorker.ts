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
  | { type: "gap" }
  | { type: "close"; everOpened: boolean }
export type WorkerMsg = WorkerEvent & { epoch: number }

let socket: ReturnType<typeof watchStream> | undefined
let currentNodes: Node[] | null = null
let read = frameReader()
let streamCurrent = false
const session = { generation: 0, epoch: 0 }

function post(msg: WorkerEvent) {
  self.postMessage({ ...msg, epoch: session.epoch } satisfies WorkerMsg)
}

function closeSocket() {
  session.generation++
  read = frameReader()
  streamCurrent = false
  socket?.dispose()
  socket = undefined
}

function emitMerged(rawFrame: unknown, source: "stream" | "seed") {
  if (source === "seed" && streamCurrent) return false
  if (!isStreamFrame(rawFrame, streamCurrent)) return false
  const previous = currentNodes
  const merged = applyWsFrame(previous, rawFrame)
  currentNodes = merged.nodes
  if (source === "stream") streamCurrent = true
  const delta = rawFrame.type === "delta" && previous?.length === currentNodes.length
  const updates = delta && previous ? sparse(previous, currentNodes) : null
  post(updates
    ? { type: "changes", size: currentNodes.length, updates, incidents: merged.incidents }
    : { type: "frame", source, ...merged })
  return true
}

// Both ends share an ordered baseline. Stop allocating at the crossover.
function sparse(before: Node[], after: Node[]) {
  const updates: [number, Node][] = []
  for (let i = 0; i < before.length; i++) {
    if (before[i] !== after[i]) updates.push([i, after[i]])
    if (updates.length * 2 >= before.length) return null
  }
  return before.length ? updates : null
}

// A decode may finish after the page changed transport or reconnected.
function ingest(chunk: Parameters<typeof read>[0], fromSocket = false) {
  const { generation } = session
  const current = () => session.generation === generation && (!fromSocket || socket?.online())
  const lost = () => {
    if (!current() || !streamCurrent) return
    closeSocket()
    post({ type: "gap" })
  }
  return read(chunk, frame => {
    if (!current()) return
    if (!emitMerged(frame, "stream")) return lost()
    if (fromSocket) socket?.arm()
  }, lost)
}

self.onmessage = (e: MessageEvent<WorkerCmd & { epoch: number }>) => {
  const msg = e.data
  if (!msg || typeof msg !== "object") return

  if (msg.cmd === "disconnect") {
    session.epoch = msg.epoch
    return closeSocket()
  }
  if (msg.epoch !== session.epoch) return
  if (msg.cmd === "seed") return void emitMerged(msg.frame, "seed")
  if (msg.cmd === "ingest") return void ingest(msg.data)
  if (msg.cmd !== "connect") return

  closeSocket()
  const closed = (everOpened: boolean) => {
    streamCurrent = false
    socket = undefined
    post({ type: "close", everOpened })
  }
  try {
    socket = watchStream(msg.url, {
      resetOnOpen: true,
      data: chunk => ingest(chunk, true),
      silent: () => post({ type: "silent" }),
      closed,
    })
  } catch {
    closed(false)
  }
}
