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
let teardownStream: (() => void) | null = null
let triggerReload: (() => void) | null = null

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

function bootStream() {
  const wsUrl = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws`
  const ctrl = {
    ws: null as WebSocket | null,
    poll: null as ReturnType<typeof setInterval> | null,
    retry: null as ReturnType<typeof setTimeout> | null,
    watchdog: null as ReturnType<typeof setTimeout> | null,
    gen: 0,
  }

  const clearPoll = () => {
    if (!ctrl.poll) return
    clearInterval(ctrl.poll)
    ctrl.poll = null
  }

  const pullHttp = () => {
    const token = ctrl.gen
    return api<{ nodes: Node[]; admin: boolean }>("/nodes")
      .then((res) => {
        if (token === ctrl.gen) publish({ nodes: res.nodes, admin: res.admin, error: null })
      })
      .catch((err: Error) => {
        if (token !== ctrl.gen) return
        publish({
          error: err.message,
          ...(err instanceof ApiError && err.status === 401 ? { admin: false } : {}),
        })
      })
  }

  const dial = () => {
    let sock: WebSocket
    try {
      sock = new WebSocket(wsUrl)
    } catch {
      ctrl.poll ??= setInterval(pullHttp, 5000)
      return
    }
    ctrl.ws = sock

    const kickWatchdog = () => {
      if (ctrl.watchdog) clearTimeout(ctrl.watchdog)
      ctrl.watchdog = setTimeout(() => {
        publish({ error: "实时数据中断，正在重新连接" })
        reconnect()
      }, 10_000)
    }
    kickWatchdog()

    sock.onmessage = (ev) => {
      try {
        const frame = JSON.parse(ev.data) as { nodes: Node[]; admin: boolean }
        kickWatchdog()
        publish({ nodes: frame.nodes, admin: frame.admin, error: null })
        clearPoll()
      } catch (e) {
        console.warn("live frame dropped:", e)
      }
    }
    sock.onerror = () => sock.close()
    sock.onclose = () => {
      if (ctrl.watchdog) clearTimeout(ctrl.watchdog)
      ctrl.poll ??= setInterval(pullHttp, 5000)
      ctrl.retry = setTimeout(dial, 5000)
    }
  }

  const halt = () => {
    ctrl.gen += 1
    if (ctrl.ws) {
      ctrl.ws.onclose = null
      ctrl.ws.close()
      ctrl.ws = null
    }
    clearPoll()
    if (ctrl.retry) clearTimeout(ctrl.retry)
    if (ctrl.watchdog) clearTimeout(ctrl.watchdog)
    ctrl.retry = null
    ctrl.watchdog = null
  }

  const reconnect = () => {
    halt()
    pullHttp()
    dial()
  }

  const onVis = () => (document.hidden ? halt() : reconnect())
  document.addEventListener("visibilitychange", onVis)
  reconnect()

  triggerReload = reconnect
  teardownStream = () => {
    document.removeEventListener("visibilitychange", onVis)
    halt()
    triggerReload = null
    teardownStream = null
  }
}

function subscribe(cb: () => void) {
  subscribers.add(cb)
  if (subscribers.size === 1 && !teardownStream) bootStream()
  return () => {
    subscribers.delete(cb)
    if (subscribers.size === 0 && teardownStream) teardownStream()
  }
}

export const refreshNodes = () => triggerReload?.()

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
