import { attempt } from "./textInput.ts"
import { whileVisible } from "../../../web-shared/viewport.ts"
import { useRef, useSyncExternalStore } from "react"
import { api, ApiError } from "./http.ts"
import { staticNodeKey } from "./fleetHelpers.ts"
import type { Node } from "./types.ts"

type SnapshotFrame = { nodes: Node[] | null; admin: boolean | null }
type StreamState = SnapshotFrame & { error: string | null }
const empty: StreamState = { nodes: null, admin: null, error: null }
let snapshot = empty
let status = { ready: false, admin: empty.admin, error: empty.error }
type Projection = { sig: string; nodes: Node[] }
let projection: Projection | undefined

// Compute once per immutable frame, but retain identity per consumer:
// a newly mounted editor must read the freshest metrics.
function staticSnapshot() {
  const nodes = snapshot.nodes ?? []
  return projection ??= { sig: nodes.map(staticNodeKey).join("\n"), nodes }
}
const subscribers = new Set<() => void>()
let stream: ReturnType<typeof whileVisible> | undefined

function publish(update: Partial<StreamState>) {
  const next: StreamState = { ...snapshot, ...update }
  if (next.nodes === snapshot.nodes && next.admin === snapshot.admin && next.error === snapshot.error) return
  const ready = next.nodes !== null
  if (ready !== status.ready || next.error !== status.error || next.admin !== status.admin) {
    status = { ready, admin: next.admin, error: next.error }
  }
  if (next.nodes !== snapshot.nodes) projection = undefined
  snapshot = next
  for (const fn of subscribers) fn()
}

const publishFrame = ({ nodes, admin }: SnapshotFrame) => publish({ nodes, admin, error: null })

function connect() {
  let disconnect: (() => void) | undefined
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
    await api<SnapshotFrame>("/nodes").then(data => {
      if (ticket === revision) publishFrame(data)
    }).catch((reason: Error) => {
      if (ticket !== revision) return
      const error = reason.message
      publish(reason instanceof ApiError && reason.status === 401 ? { error, admin: false } : { error })
    }).finally(() => { loading = false })
  }

  const reconnectMs = 5000
  const startPolling = () => { poll ??= setInterval(pull, reconnectMs) }
  const stopPolling = () => {
    if (poll !== undefined) clearInterval(poll)
    poll = undefined
  }

  function arm() {
    clearTimeout(watchdog)
    watchdog = setTimeout(() => {
      publish({ error: "实时数据中断，正在重新连接" })
      stream?.refresh()
    }, 2 * reconnectMs)
  }

  function fallback() {
    clearTimeout(watchdog)
    startPolling()
    retry = setTimeout(dial, reconnectMs)
  }

  function dial() {
    const scheme = location.protocol === "https:" ? "wss" : "ws"
    const current = attempt(() => new WebSocket(`${scheme}://${location.host}/api/ws`))
    if (!current) return startPolling()
    arm()
    current.onmessage = event => {
      try {
        const frame: SnapshotFrame = JSON.parse(event.data)
        if (!Array.isArray(frame?.nodes)) return
        revision++
        stopPolling()
        arm()
        publishFrame(frame)
      } catch (error) {
        console.warn("live frame dropped:", error)
      }
    }
    current.onerror = () => current.close()
    current.onclose = fallback
    disconnect = () => {
      current.onmessage = current.onclose = current.onerror = null
      current.close()
    }
  }

  void pull()
  dial()
  function dispose() {
    revision++
    disconnect?.()
    stopPolling()
    clearTimeout(retry)
    clearTimeout(watchdog)
  }
  return dispose
}

function subscribe(cb: () => void) {
  subscribers.add(cb)
  stream ??= whileVisible(connect)
  function unsubscribe() {
    subscribers.delete(cb)
    if (subscribers.size) return
    stream?.dispose()
    stream = undefined
    projection = undefined
  }
  return unsubscribe
}

export const refreshNodes = () => stream?.refresh()

const useFrame = <T extends object>(read: () => T) => ({ ...useSyncExternalStore(subscribe, read), refresh: refreshNodes })
export const useNodes = () => useFrame(() => snapshot)
export const useNodesStatus = () => useFrame(() => status)
export const useStaticNodes = () => {
  const stable = useRef<Projection | undefined>(undefined)
  const select = () => {
    const current = staticSnapshot()
    if (stable.current?.sig !== current.sig) stable.current = current
    return stable.current
  }
  const { nodes } = useSyncExternalStore(subscribe, select)
  return { nodes, refresh: refreshNodes }
}
