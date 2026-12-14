import type { MatrixCell } from "../../../web-shared/latency.ts"
export type { MatrixCell }
import { useCallback, useEffect, useRef, useState } from "preact/hooks"
import {
  applyWsFrame,
  frameText,
  isStreamFrame,
  WS_QUERY,
  type Incident,
  type Node,
} from "./wsMerge"
import type { WorkerCmd, WorkerMsg } from "./wsWorker"
import {
  buildDemoFocusProbes,
  buildDemoNodeHistory,
  buildDemoPreviewNodes,
  buildDemoPublicPushChecks,
  buildDemoPushCheckHistory,
  isDemoShowcaseHost,
} from "./demoPreviewNodes"

export {
  applyWsFrame,
  safeNodes,
  type ContainerInfo,
  type DiskMount,
  type FastMetrics,
  type GpuInfo,
  type Incident,
  type Metrics,
  type NetDiagState,
  type Node,
  type NodeData,
  type NodeDelta,
  type PveInfo,
  type RouteInfo,
  type ServiceStatus,
  type SmartInfo,
  type UnlockInfo,
  type UpsInfo,
  type WsFrame,
  type ZfsPool,
} from "./wsMerge"

export interface MetricPoint {
  ts: number; minutes?: number; cpu: number; cpu_max?: number; cpu_steal?: number
  mem_used: number; swap_used?: number; disk_used: number; disk_read?: number; disk_write?: number
  net_rx: number; net_tx: number; net_rx_max?: number; net_tx_max?: number
  tcp?: number; udp?: number; procs?: number; temp?: number
}

export interface PingPoint { task_id: number; ts: number; latency: number | null; band?: [number, number]; loss?: number }
export interface ProbeMeta { kind: string; chain: string; interval: number; card_pin?: boolean }
export interface HistoryResponse {
  metrics: MetricPoint[]; ping: PingPoint[]; step?: number
  probes: Record<string, string>; loss?: Record<string, number>; probe_meta?: Record<string, ProbeMeta>
}
export interface FocusProbeBar { ts: number; ms: number | null; ok: boolean }
export interface FocusProbeItem {
  source: "ping"; task_id: number; name: string; kind: string; chain: string
  interval: number; latest_ms: number | null; fail_rate: number; bars: FocusProbeBar[]
}
export type FocusProbesMap = Record<string, FocusProbeItem[]>
export interface PushCheckSample { ts: number; ok: boolean; ping_ms: number | null; msg: string }
export interface PublicPushCheck {
  id: number; name: string; group_name: string; node_id: number | null; chain: string
  interval_secs: number; grace_secs: number; last_push_at: number; last_status: string
  last_ping_ms: number | null; last_msg: string; stale: boolean; alert_after: number
  fail_rate_1h: number | null; avg_ms_1h: number | null; p99_ms_1h: number | null; samples: PushCheckSample[]
}
export interface MatrixTask { id: number; name: string; kind: "tcp" | "http" | "icmp"; cert_days: number | null; last_status: number | null; last_jitter?: number | null }
export interface LatencyMatrixResponse { hours: number; tasks: MatrixTask[]; nodes: { node_id: number; cells: Record<string, MatrixCell> }[] }
export interface MeResponse {
  authed: boolean; github: boolean; site_name: string; public_page: boolean
  history_days?: number; totp_enabled?: boolean; passkey_enabled?: boolean; oidc_enabled?: boolean; oidc_name?: string
}
export interface StatusPageMeta {
  id: number; slug: string; title: string; subtitle?: string; logo_url?: string
  custom_domain?: string; show_hardware: boolean; show_matrix: boolean
}
export interface StatusPageDomainWatch {
  id: number; name: string; domain: string; port: number; cert_days?: number | null; domain_days?: number | null
  chain_ok?: boolean | null; dns_ok?: boolean | null; ok: boolean; last_check_at?: number
}
export interface StatusPageData {
  page: StatusPageMeta; fleet_sla_30d?: number | null; nodes: Node[]; incidents: Incident[]
  domain_watches?: StatusPageDomainWatch[]; matrix?: LatencyMatrixResponse | null
}

export function isIncidentActive(inc: Incident): boolean {
  if (inc.status === "resolved") return false
  if (inc.resolved_at != null && inc.resolved_at !== 0 && inc.resolved_at !== "") return false
  return typeof inc.active === "boolean" ? inc.active : true
}

export function incidentBody(inc: Incident): string {
  return (inc.message ?? inc.body ?? inc.summary ?? "").trim()
}

export function groupsOf(nodes: Pick<Node, "group">[]): string[] {
  const seen = new Set<string>()
  for (const n of nodes) if (n.group) seen.add(n.group)
  return [...seen]
}

// Intersect the response with the page's node list, preserving both node
// and task order. Sparse matrices need no per-column scan of every node.
export function matrixScope(nodes: readonly Node[], data?: LatencyMatrixResponse | null) {
  const cellMap = new Map((data?.nodes ?? []).map(row => [row.node_id, row.cells]))
  const missing = new Set(data?.tasks?.map(task => String(task.id)))
  const tracked = nodes.filter(node => {
    const cells = cellMap.get(node.id)
    if (!cells) return false
    const keys = Object.keys(cells)
    if (missing.size) for (const key of keys) if (cells[key]) missing.delete(key)
    return keys.length > 0
  })
  const tasks = data?.tasks?.filter(task => !missing.has(String(task.id))) ?? []
  return { cellMap, tracked, tasks }
}

/** Group a fresh result without repeatedly copying large buckets. Null keys opt out. */
export function bucketBy<T, K>(items: readonly T[], keyOf: (item: T) => K | null): Map<K, T[]> {
  const buckets = new Map<K, T[]>()
  for (const item of items) {
    const key = keyOf(item)
    if (key === null) continue
    const list = buckets.get(key)
    if (list) list.push(item)
    else buckets.set(key, [item])
  }
  return buckets
}

export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

const REQUEST_TIMEOUT_MS = 20_000
const MAX_TIMEOUT_RETRIES = 6

async function buildApiError(res: Response): Promise<ApiError> {
  const contentType = res.headers.get("content-type") ?? ""
  let detail = ""
  if (contentType.startsWith("text/plain")) {
    detail = (await res.text()).trim()
  } else if (contentType.startsWith("application/json")) {
    const body = await res.json().catch(() => null)
    if (body && typeof body.error === "string") detail = body.error.trim()
  }
  const fallback =
    res.status >= 500
      ? `服务暂时无法访问（HTTP ${res.status}），稍后再试`
      : `请求被拦截（HTTP ${res.status}），稍后再试`
  return new ApiError(res.status, detail || fallback)
}

export async function api<T>(path: string, timeoutRetries = MAX_TIMEOUT_RETRIES): Promise<T> {
  for (let tries = 0; ; tries++) {
    try {
      const res = await fetch(`/api${path}`, { signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) })
      if (!res.ok) throw await buildApiError(res)
      try {
        return (await res.json()) as T
      } catch (err) {
        if (err instanceof SyntaxError) throw new ApiError(res.status, "收到的不是状态数据，稍后再试")
        throw err
      }
    } catch (err) {
      if (err instanceof ApiError) throw err
      const isTimeout = err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError")
      if (!isTimeout || tries >= timeoutRetries) {
        throw new ApiError(0, "网络连接失败，稍后再试")
      }
    }
  }
}

export async function apiPost<T>(path: string, body: unknown): Promise<T> {
  try {
    const res = await fetch(`/api${path}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    })
    if (!res.ok) throw await buildApiError(res)
    return (await res.json().catch(() => ({}))) as T
  } catch (err) {
    if (err instanceof ApiError) throw err
    throw new ApiError(0, "网络连接失败，稍后再试")
  }
}

function unwrapArray<T>(raw: unknown, ...keys: string[]): T[] {
  if (Array.isArray(raw)) return raw as T[]
  if (raw && typeof raw === "object") {
    const obj = raw as Record<string, unknown>
    for (const k of keys) {
      if (Array.isArray(obj[k])) return obj[k] as T[]
    }
  }
  return []
}

const HISTORY_TTL_MS = 90_000
const HISTORY_CACHE_CAP = 80
const historyStore = new Map<string, { at: number; data: HistoryResponse }>()
const historyPending = new Map<string, Promise<HistoryResponse>>()

const historyCacheKey = (nodeId: number, hours: number, series: string, points: number) =>
  `${nodeId}:${hours}:${series}:${points}`

export function peekNodeHistory(
  nodeId: number,
  hours: number,
  series: "all" | "metrics" | "ping" = "all",
  points = 480,
): HistoryResponse | null {
  const hit = historyStore.get(historyCacheKey(nodeId, hours, series, points))
  return hit && Date.now() - hit.at < HISTORY_TTL_MS ? hit.data : null
}

export async function fetchNodeHistory(
  nodeId: number,
  hours: number,
  series: "all" | "metrics" | "ping" = "all",
  points = 480,
  force = false,
): Promise<HistoryResponse> {
  const key = historyCacheKey(nodeId, hours, series, points)
  if (!force) {
    const cached = historyStore.get(key)
    if (cached && Date.now() - cached.at < HISTORY_TTL_MS) return cached.data
    const inflight = historyPending.get(key)
    if (inflight) return inflight
  }

  const suffix = series === "all" ? "" : `&series=${series}`
  const task = api<HistoryResponse>(`/nodes/${nodeId}/metrics?hours=${hours}&points=${points}${suffix}`)
    .catch((err) => {
      if (isDemoShowcaseHost()) return buildDemoNodeHistory(nodeId, hours) as HistoryResponse
      throw err
    })
    .then((payload) => {
      historyStore.set(key, { at: Date.now(), data: payload })
      if (historyStore.size > HISTORY_CACHE_CAP) {
        const firstKey = historyStore.keys().next().value
        if (firstKey !== undefined) historyStore.delete(firstKey)
      }
      return payload
    })
    .finally(() => {
      historyPending.delete(key)
    })

  historyPending.set(key, task)
  return task
}

export function normalizeFocusProbes(raw: unknown): FocusProbesMap {
  if (!raw || typeof raw !== "object") return {}
  const record = raw as Record<string, unknown>
  const nested =
    record.probes && typeof record.probes === "object" && !Array.isArray(record.probes)
      ? (record.probes as Record<string, unknown>)
      : record.nodes && typeof record.nodes === "object" && !Array.isArray(record.nodes)
        ? (record.nodes as Record<string, unknown>)
        : record

  const normalized: FocusProbesMap = {}
  for (const [nodeKey, value] of Object.entries(nested)) {
    if (Array.isArray(value)) normalized[nodeKey] = value as FocusProbeItem[]
    else if (value && typeof value === "object" && "bars" in value) {
      normalized[nodeKey] = [value as FocusProbeItem]
    }
  }
  return normalized
}

export async function fetchFocusProbes(limit = 24): Promise<FocusProbesMap | null> {
  try {
    const raw = await api<Record<string, unknown>>(`/nodes/focus-probes?limit=${limit}`)
    const parsed = normalizeFocusProbes(raw)
    if (!Object.keys(parsed).length && isDemoShowcaseHost()) return buildDemoFocusProbes(limit)
    return parsed
  } catch {
    return isDemoShowcaseHost() ? buildDemoFocusProbes(limit) : null
  }
}

export async function fetchPublicPushChecks(): Promise<PublicPushCheck[] | null> {
  try {
    const raw = await api<unknown>("/push-checks/public")
    const items = unwrapArray<PublicPushCheck>(raw, "checks", "items")
    return !items.length && isDemoShowcaseHost() ? buildDemoPublicPushChecks() : items
  } catch {
    return isDemoShowcaseHost() ? buildDemoPublicPushChecks() : null
  }
}

export async function fetchPushCheckHistory(id: number, hours: number): Promise<PushCheckSample[]> {
  try {
    const raw = await api<unknown>(`/push-checks/${id}/history?hours=${hours}`)
    const rows = unwrapArray<PushCheckSample>(raw, "samples", "history")
    return !rows.length && isDemoShowcaseHost() ? buildDemoPushCheckHistory(id, hours) : rows
  } catch (err) {
    if (isDemoShowcaseHost()) return buildDemoPushCheckHistory(id, hours)
    throw err
  }
}

const SPEED_SERIES_CAP = 60
export const speedHistory = new Map<string | null, { rx: number; tx: number }[]>()

export function sample(nodes: Node[]): void {
  const sums = new Map<string | null, { rx: number; tx: number }>()
  for (const node of nodes) {
    const cc = (node.country ?? "").trim().toUpperCase()
    const bucketKeys: (string | null)[] = [null, node.group ?? "", `__region:${cc === "UK" ? "GB" : cc}`]
    const rx = node.online && node.metrics ? node.metrics.net_rx : 0
    const tx = node.online && node.metrics ? node.metrics.net_tx : 0
    for (const k of bucketKeys) {
      const acc = sums.get(k)
      if (acc) {
        acc.rx += rx
        acc.tx += tx
      } else {
        sums.set(k, { rx, tx })
      }
    }
  }
  for (const k of speedHistory.keys()) if (!sums.has(k)) speedHistory.delete(k)
  for (const [k, point] of sums) {
    const list = speedHistory.get(k) ?? []
    list.push(point)
    if (list.length > SPEED_SERIES_CAP) list.shift()
    speedHistory.set(k, list)
  }
}

function canUseModuleWorker(): boolean {
  return typeof Worker !== "undefined" && location.origin !== "null" && location.protocol !== "file:"
}

export function useNodes(enabled = true) {
  const [nodes, setNodes] = useState<Node[] | null>(null)
  const [incidents, setIncidents] = useState<Incident[]>([])
  const [error, setError] = useState<string | null>(null)
  const [closed, setClosed] = useState(false)
  const [lastSyncedAt, setLastSyncedAt] = useState<number | null>(null)
  const [syncDegraded, setSyncDegraded] = useState(false)
  const triggerReconnect = useRef<(() => void) | null>(null)

  const retryNow = useCallback(() => {
    triggerReconnect.current?.()
  }, [])

  useEffect(() => {
    if (!enabled) return

    const wsUrl = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws${WS_QUERY}`
    const previewMock = Boolean((globalThis as { __RUSTPROBE_PREVIEW_HUB__?: boolean }).__RUSTPROBE_PREVIEW_HUB__)

    const state = {
      ws: null as WebSocket | null,
      worker: null as Worker | null,
      workerOwnsWs: false,
      workerFailures: 0,
      pollTimer: null as ReturnType<typeof setInterval> | null,
      retryTimer: null as ReturnType<typeof setTimeout> | null,
      silentTimer: null as ReturnType<typeof setTimeout> | null,
      resetWatch: null as (() => void) | null,
      backoffStep: 0,
      hadGap: false,
      latest: null as Node[] | null,
      epoch: 0,
      liveStream: false,
      streamSeq: 0,
    }

    const markDegraded = () => {
      if (state.latest !== null) setSyncDegraded(true)
    }

    const stopPoll = () => {
      if (!state.pollTimer) return
      clearInterval(state.pollTimer)
      state.pollTimer = null
    }

    const sendWorker = (cmd: WorkerCmd) => {
      try {
        state.worker?.postMessage({ ...cmd, epoch: state.epoch })
      } catch {}
    }

    const commitSnapshot = (merged: { nodes: Node[]; incidents?: Incident[] }) => {
      const list = !merged.nodes.length && isDemoShowcaseHost() ? buildDemoPreviewNodes() : merged.nodes
      state.latest = list
      if (state.hadGap) {
        speedHistory.clear()
        state.hadGap = false
      }
      sample(list)
      setNodes(list)
      if (merged.incidents !== undefined) setIncidents(merged.incidents)
      setLastSyncedAt(Date.now())
      setSyncDegraded(false)
      setError(null)
      setClosed(false)
    }

    const pollSnapshot = () => {
      const snapEpoch = state.epoch
      const snapSeq = state.streamSeq
      api<{ incidents: Incident[] }>("/incidents")
        .then((res) => {
          if (snapEpoch === state.epoch && snapSeq === state.streamSeq && !state.liveStream && Array.isArray(res.incidents)) {
            setIncidents(res.incidents)
          }
        })
        .catch(() => {})

      return api<{ nodes: Node[]; incidents?: Incident[] }>("/nodes")
        .then((res) => {
          if (snapEpoch !== state.epoch || snapSeq !== state.streamSeq || state.liveStream) return
          if (state.worker) sendWorker({ cmd: "seed", frame: res })
          else commitSnapshot(applyWsFrame(state.latest, res))
        })
        .catch((err: Error) => {
          if (snapEpoch !== state.epoch || snapSeq !== state.streamSeq || state.liveStream) return
          if (err instanceof ApiError && err.status === 0 && state.ws?.readyState === WebSocket.OPEN) return
          markDegraded()
          setError(err.message)
          if (err instanceof ApiError && err.status === 401) setClosed(true)
        })
    }

    const ensurePolling = () => {
      state.pollTimer ??= setInterval(pollSnapshot, 5000)
    }

    const queueReconnect = () => {
      if (state.retryTimer) clearTimeout(state.retryTimer)
      const capMs = Math.min(30_000, 1000 * 2 ** Math.min(state.backoffStep, 5))
      state.backoffStep += 1
      const jitterMs = Math.round(capMs * (0.5 + Math.random() * 0.5))
      state.retryTimer = setTimeout(() => {
        state.retryTimer = null
        openStream()
      }, jitterMs)
    }

    const openMainSocket = () => {
      let sock: WebSocket
      try {
        sock = new WebSocket(wsUrl)
      } catch {
        markDegraded()
        ensurePolling()
        return
      }
      state.ws = sock

      const armWatchdog = () => {
        if (state.silentTimer) clearTimeout(state.silentTimer)
        state.silentTimer = setTimeout(() => {
          markDegraded()
          setError("实时数据流中断，正在重新连接…")
          restart()
        }, 10_000)
      }
      state.resetWatch = armWatchdog
      armWatchdog()

      let queue = Promise.resolve()
      sock.onmessage = (ev) => {
        if (state.ws !== sock || sock.readyState !== WebSocket.OPEN) return
        if (state.worker) {
          sendWorker({ cmd: "ingest", data: ev.data })
          return
        }
        queue = queue
          .then(async () => {
            const parsed = JSON.parse(await frameText(ev.data))
            if (state.ws !== sock || sock.readyState !== WebSocket.OPEN || !isStreamFrame(parsed, state.liveStream)) return
            commitSnapshot(applyWsFrame(state.latest, parsed))
            state.backoffStep = 0
            state.liveStream = true
            state.streamSeq += 1
            armWatchdog()
            stopPoll()
          })
          .catch((e) => console.warn("live frame dropped:", e))
      }
      sock.onerror = () => sock.close()
      sock.onclose = () => {
        state.liveStream = false
        state.resetWatch = null
        markDegraded()
        sendWorker({ cmd: "disconnect" })
        if (state.silentTimer) clearTimeout(state.silentTimer)
        ensurePolling()
        queueReconnect()
      }
    }

    const openStream = () => {
      if (state.retryTimer) {
        clearTimeout(state.retryTimer)
        state.retryTimer = null
      }
      if (state.worker && state.workerOwnsWs) sendWorker({ cmd: "connect", url: wsUrl })
      else openMainSocket()
    }

    const suspend = () => {
      state.epoch += 1
      state.liveStream = false
      state.resetWatch = null
      sendWorker({ cmd: "disconnect" })
      if (state.ws) {
        state.ws.onclose = null
        state.ws.close()
        state.ws = null
      }
      stopPoll()
      if (state.retryTimer) clearTimeout(state.retryTimer)
      if (state.silentTimer) clearTimeout(state.silentTimer)
      state.retryTimer = null
      state.silentTimer = null
    }

    const restart = () => {
      suspend()
      state.backoffStep = 0
      state.hadGap = true
      pollSnapshot()
      openStream()
    }

    if (canUseModuleWorker()) {
      try {
        const w = new Worker(new URL("./wsWorker.ts", import.meta.url), { type: "module" })
        state.worker = w
        state.workerOwnsWs = !previewMock
        w.onmessage = (ev: MessageEvent<WorkerMsg>) => {
          const msg = ev.data
          if (!msg || msg.epoch !== state.epoch) return
          if (msg.type === "frame") {
            if (msg.source === "seed" && state.liveStream) return
            if (msg.source === "stream") {
              state.workerFailures = 0
              state.backoffStep = 0
              state.liveStream = true
              state.streamSeq += 1
              state.resetWatch?.()
              stopPoll()
            }
            commitSnapshot(msg)
          } else if (msg.type === "silent") {
            markDegraded()
            setError("实时数据流中断，正在重新连接…")
            restart()
          } else if (msg.type === "close") {
            state.liveStream = false
            markDegraded()
            if (msg.everOpened) {
              state.workerFailures = 0
            } else if (state.workerOwnsWs && ++state.workerFailures >= 3) {
              state.workerOwnsWs = false
              openMainSocket()
              return
            }
            ensurePolling()
            queueReconnect()
          }
        }
        w.onerror = () => {
          try {
            state.worker?.terminate()
          } catch {}
          state.worker = null
          if (state.workerOwnsWs) {
            state.workerOwnsWs = false
            openMainSocket()
          }
        }
      } catch {
        state.worker = null
        state.workerOwnsWs = false
      }
    }

    triggerReconnect.current = restart
    const onVisibility = () => (document.hidden ? suspend() : restart())
    document.addEventListener("visibilitychange", onVisibility)
    restart()

    return () => {
      triggerReconnect.current = null
      document.removeEventListener("visibilitychange", onVisibility)
      suspend()
      if (state.worker) {
        try {
          state.worker.terminate()
        } catch {}
        state.worker = null
      }
    }
  }, [enabled])

  return { nodes, incidents, error, closed, lastSyncedAt, syncDegraded, retryNow }
}
