import { applyWsFrame, frameText, isStreamFrame, type Incident, type Node } from "./wsMerge"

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

let socket: WebSocket | null = null
let silentTimer: ReturnType<typeof setTimeout> | null = null
let currentNodes: Node[] | null = null
let queue = Promise.resolve()
let streamCurrent = false
let generation = 0
let epoch = 0

function post(msg: WorkerEvent) {
  self.postMessage({ ...msg, epoch } satisfies WorkerMsg)
}

function closeSocket() {
  generation++
  streamCurrent = false
  if (silentTimer) {
    clearTimeout(silentTimer)
    silentTimer = null
  }
  if (socket) {
    socket.onopen = null
    socket.onmessage = null
    socket.onerror = null
    socket.onclose = null
    socket.close()
    socket = null
  }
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

  if (msg.cmd === "seed") {
    emitMerged(msg.frame, "seed")
    return
  }

  if (msg.cmd === "ingest") {
    const staged = generation
    queue = queue
      .then(async () => {
        const parsed = JSON.parse(await frameText(msg.data))
        if (staged === generation) emitMerged(parsed, "stream")
      })
      .catch(() => {})
    return
  }

  if (msg.cmd === "connect") {
    closeSocket()
    let everOpened = false
    let opened: WebSocket
    try {
      opened = new WebSocket(msg.url)
    } catch {
      post({ type: "close", everOpened: false })
      return
    }
    socket = opened

    const watch = () => {
      if (silentTimer) clearTimeout(silentTimer)
      silentTimer = setTimeout(() => {
        post({ type: "silent" })
      }, 10_000)
    }
    watch()

    opened.onopen = () => {
      everOpened = true
      watch()
    }
    opened.onmessage = (ev) => {
      queue = queue
        .then(async () => {
          const parsed = JSON.parse(await frameText(ev.data))
          if (socket === opened && opened.readyState === WebSocket.OPEN && emitMerged(parsed, "stream")) watch()
        })
        .catch(() => {})
    }
    opened.onerror = () => opened.close()
    opened.onclose = () => {
      streamCurrent = false
      if (silentTimer) {
        clearTimeout(silentTimer)
        silentTimer = null
      }
      if (socket === opened) socket = null
      post({ type: "close", everOpened })
    }
  }
}
