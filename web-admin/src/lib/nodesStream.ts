import { whileVisible } from "../../../web-shared/viewport.ts"
import { useRef, useSyncExternalStore } from "react"
import { api, ApiError } from "./http.ts"
import { staticNodeKey } from "./fleetHelpers.ts"
import type { Node } from "./types.ts"

interface StreamState {
  nodes: Node[] | null
  admin: boolean | null
  error: string | null
}

let snapshot: StreamState = { nodes: null, admin: null, error: null }
let status = { ready: false, admin: snapshot.admin, error: snapshot.error }
let projection: { sig: string; nodes: Node[] } | undefined

// Compute the static key once per immutable frame, and only if a static
// consumer is mounted. A newly opened editor always sees the latest frame.
function staticSnapshot(nodes: Node[] | null) {
  const list = nodes ?? []
  return projection ??= { sig: list.map(staticNodeKey).join("\n"), nodes: list }
}
const subscribers = new Set<() => void>()
let stream: ReturnType<typeof whileVisible> | undefined

function publish(update: Partial<StreamState>) {
  const next: StreamState = { ...snapshot, ...update }
  if (next.nodes === snapshot.nodes && next.admin === snapshot.admin && next.error === snapshot.error) return
  if (next.nodes !== snapshot.nodes) projection = undefined
  const ready = next.nodes !== null
  if (ready !== status.ready || next.error !== status.error || next.admin !== status.admin) {
    status = { ready, admin: next.admin, error: next.error }
  }
  snapshot = next
  for (const fn of subscribers) fn()
}

type SnapshotFrame = Pick<StreamState, "admin" | "nodes">
const publishFrame = ({ nodes, admin }: SnapshotFrame) => publish({ nodes, admin, error: null })

function connect() {
  let socket: WebSocket | undefined
  let poll: ReturnType<typeof setInterval> | undefined
  let retry: ReturnType<typeof setTimeout> | undefined
  let watchdog: ReturnType<typeof setTimeout> | undefined
  let revision = 0
  let loading = false

  // A delayed bootstrap response must never replace a newer live frame.
  async function pull() {
    if (loading) return
    loading = true
    const ticket = revision
    try {
      const data = await api<SnapshotFrame>("/nodes")
      if (ticket === revision) publishFrame(data)
    } catch (reason) {
      if (ticket !== revision) return
      const error = (reason as Error).message
      publish(reason instanceof ApiError && reason.status === 401 ? { error, admin: false } : { error })
    } finally {
      loading = false
    }
  }

  function arm() {
    clearTimeout(watchdog)
    watchdog = setTimeout(() => {
      publish({ error: "实时数据中断，正在重新连接" })
      stream?.refresh()
    }, 10_000)
  }

  function fallback() {
    clearTimeout(watchdog)
    poll ??= setInterval(pull, 5000)
    retry = setTimeout(dial, 5000)
  }

  function dial() {
    try {
      socket = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws`)
    } catch {
      poll ??= setInterval(pull, 5000)
      return
    }
    const current = socket
    arm()
    current.onmessage = event => {
      try {
        const frame: SnapshotFrame = JSON.parse(event.data)
        if (!Array.isArray(frame?.nodes)) return
        revision++
        clearInterval(poll)
        poll = undefined
        arm()
        publishFrame(frame)
      } catch (error) {
        console.warn("live frame dropped:", error)
      }
    }
    current.onerror = () => current.close()
    current.onclose = fallback
  }

  void pull()
  dial()
  return () => {
    revision++
    if (socket) {
      socket.onmessage = socket.onclose = socket.onerror = null
      socket.close()
    }
    clearInterval(poll)
    clearTimeout(retry)
    clearTimeout(watchdog)
  }
}

function subscribe(cb: () => void) {
  subscribers.add(cb)
  stream ??= whileVisible(connect)
  return () => {
    subscribers.delete(cb)
    if (!subscribers.size) {
      stream?.dispose()
      stream = undefined
    }
  }
}

export const refreshNodes = () => stream?.refresh()

export function useNodes() {
  const snap = useSyncExternalStore(subscribe, () => snapshot)
  return { ...snap, refresh: refreshNodes }
}

export function useNodesStatus() {
  const state = useSyncExternalStore(subscribe, () => status)
  return { ...state, refresh: refreshNodes }
}

export function useStaticNodes() {
  const prev = useRef<{ sig: string; nodes: Node[] } | null>(null)
  const nodes = useSyncExternalStore(subscribe, () => {
    const next = staticSnapshot(snapshot.nodes)
    if (prev.current?.sig !== next.sig) prev.current = next
    return prev.current.nodes
  })
  return { nodes, refresh: refreshNodes }
}
