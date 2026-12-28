import { orderedPushSamples, parsePushHistory, readPushState, type PushHistory } from "./pushHistory"
import { orderedTelemetry, validLatency } from "./telemetryBars"
import { readNodeHistory } from "./nodeHistory"
import { ApiError, responseError } from "../../../web-shared/response.ts"
export { ApiError }
import { disposeTogether, whileVisible } from "../../../web-shared/viewport.ts"
import type { MatrixCell } from "../../../web-shared/latency.ts"
export type { MatrixCell }
import { useCallback, useEffect, useRef, useState } from "preact/hooks"
import * as frames from "./wsMerge"
import type { Incident, Node } from "./wsMerge"
import type { WorkerCmd, WorkerMsg } from "./wsWorker"
import * as demo from "./demoPreviewNodes"

export type * from "./wsMerge"
export { applyWsFrame, safeNodes } from "./wsMerge"

export interface MetricPoint {
  ts: number; minutes?: number; cpu: number; cpu_max?: number; cpu_steal?: number
  mem_used: number; swap_used?: number; disk_used: number; disk_read?: number; disk_write?: number
  net_rx: number; net_tx: number; net_rx_max?: number; net_tx_max?: number
  tcp?: number; udp?: number; procs?: number; temp?: number
}

export interface PingPoint { task_id: number; ts: number; latency: number | null; band?: [number, number]; loss?: number }
export interface ProbeMeta { kind: string; chain: string; interval: number; card_pin?: boolean }
export interface HistoryResponse {
  unavailable?: "metrics" | "ping"
  unavailableProbes?: number[]
  metrics: MetricPoint[]; ping: PingPoint[]; step?: number
  probes: Record<string, string>; loss?: Record<string, number>; probe_meta?: Record<string, ProbeMeta>
}
export interface FocusProbeBar { ts: number; ms: number | null; ok: boolean }
export interface FocusProbeItem {
  refreshState?: "waiting" | "failed"
  source: "ping"; task_id: number; name: string; kind: string; chain: string
  interval: number; latest_ms: number | null; fail_rate: number; bars: FocusProbeBar[]
}
// Keep a failed slot in position without inventing a task id or a reading.
export type FocusProbeRow = FocusProbeItem | {
  name: string; refreshState: "failed"; latest_ms: null; fail_rate: null; bars: []
}
export type FocusProbesMap = Record<string, FocusProbeRow[]>
export interface PushCheckSample { ts: number; ok: boolean; ping_ms: number | null; msg: string }
export interface PublicPushCheck {
  refreshState?: "waiting" | "failed"
  id: number; name: string; group_name: string; node_id: number | null; chain: string
  interval_secs: number | null; grace_secs: number | null; last_push_at: number; last_status: string
  last_ping_ms: number | null; last_msg: string; stale: boolean; alert_after: number | null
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

export { groupsOf } from "../../../web-shared/groups.ts"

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
export const displayOrder = (a: Node, b: Node) => a.sort - b.sort || a.id - b.id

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

export const REQUEST_TIMEOUT_MS = 20_000
const MAX_TIMEOUT_RETRIES = 6

function buildApiError(res: Response) {
  const message = res.status >= 500 ? "服务暂时无法访问" : "请求被拦截"
  return responseError(res, `${message}（HTTP ${res.status}），稍后再试`)
}

async function requestJson<T>(path: string, retries: number, write?: { body: unknown }): Promise<T> {
  for (let remaining = retries; ; remaining--) {
    try {
      const options: RequestInit = { signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) }
      if (write) {
        options.method = "POST"
        options.headers = { "content-type": "application/json" }
        options.body = JSON.stringify(write.body)
      }
      const response = await fetch(`/api${path}`, options)
      if (!response.ok) throw await buildApiError(response)
      return await response.json().catch(cause => {
        if (write) return {}
        if (cause instanceof SyntaxError) throw new ApiError(response.status, "收到的不是状态数据，稍后再试")
        throw cause
      })
    } catch (cause) {
      if (cause instanceof ApiError) throw cause
      const timedOut = cause instanceof Error && (cause.name === "TimeoutError" || cause.name === "AbortError")
      if (!timedOut || remaining <= 0) throw new ApiError(0, "网络连接失败，稍后再试")
    }
  }
}

export const api = <T>(path: string, retries = MAX_TIMEOUT_RETRIES) => requestJson<T>(path, retries)
export const apiPost = <T>(path: string, body: unknown) => requestJson<T>(path, 0, { body })

function unwrapArray<T>(raw: unknown, ...keys: string[]): T[] {
  if (Array.isArray(raw)) return raw as T[]
  const obj = raw && typeof raw === "object" ? raw as Record<string, unknown> : {}
  const key = keys.find(name => Array.isArray(obj[name]))
  if (!key) throw new Error("缺少链路列表")
  return obj[key] as T[]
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
  const key = historyCacheKey(nodeId, hours, series, points)
  const hit = historyStore.get(key)
  if (!hit) return null
  const age = Date.now() - hit.at
  if (age < 0 || age >= HISTORY_TTL_MS) {
    historyStore.delete(key)
    return null
  }
  // A hover can mount in the middle of a manual refresh. Let its reader
  // join that request, keeping the old entry only as a fallback on error.
  return historyPending.has(key) ? null : hit.data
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
    const cached = peekNodeHistory(nodeId, hours, series, points) ?? historyPending.get(key)
    if (cached) return cached
  }

  const suffix = series === "all" ? "" : `&series=${series}`
  const task: Promise<HistoryResponse> = api<unknown>(`/nodes/${nodeId}/metrics?hours=${hours}&points=${points}${suffix}`)
    .then(raw => readNodeHistory(raw, series))
    .catch((err) => {
      if (demo.isDemoShowcaseHost()) return demo.buildDemoNodeHistory(nodeId, hours) as HistoryResponse
      throw err
    })
    .then((payload) => {
      // A forced refresh can replace this request. Its predecessor still
      // resolves for existing callers but no longer owns the shared cache.
      if (historyPending.get(key) !== task) return payload
      if (payload.unavailable || payload.unavailableProbes?.length) {
        historyStore.delete(key)
        return payload
      }
      historyStore.set(key, { at: Date.now(), data: payload })
      if (historyStore.size > HISTORY_CACHE_CAP) {
        const firstKey = historyStore.keys().next().value
        if (firstKey !== undefined) historyStore.delete(firstKey)
      }
      return payload
    })
    .finally(() => {
      if (historyPending.get(key) === task) historyPending.delete(key)
    })

  historyPending.set(key, task)
  return task
}

export function normalizeFocusProbes(raw: unknown): FocusProbesMap {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error("缺少探测数据")
  const record = raw as Record<string, unknown>
  const nested = "probes" in record ? record.probes : "nodes" in record ? record.nodes : record
  if (!nested || typeof nested !== "object" || Array.isArray(nested)) throw new Error("探测列表无效")

  const normalized: FocusProbesMap = {}
  let valid = 0, invalid = 0
  for (const [nodeKey, value] of Object.entries(nested)) {
    const items: FocusProbeItem[] = Array.isArray(value) ? value : [value]
    if (!/^[1-9]\d*$/.test(nodeKey) || !Number.isSafeInteger(Number(nodeKey))) throw new Error("探测采样无效")
    normalized[nodeKey] = items.map((item): FocusProbeRow => {
      try {
        const pin = normalizePin(item)
        valid++
        return pin
      } catch {
        invalid++
        const name = typeof item?.name === "string" && item.name.trim() ? item.name : "—"
        return { name, refreshState: "failed", latest_ms: null, fail_rate: null, bars: [] }
      }
    })
  }
  // A wholly unreadable response still uses the feed-wide failure path.
  if (invalid && !valid) throw new Error("探测采样无效")
  return normalized
}

function normalizePin(row: FocusProbeItem) {
  if (typeof row?.name !== "string") throw new Error("探测名称无效")
  const bars = orderedTelemetry(row.bars, "探测", (a, b) => a.ms === b.ms)
  // FocusCard::read computes both fields from exactly these bars, unlike
  // the separately aggregated one-hour statistics for push checks.
  let failures = 0
  for (const bar of bars) {
    if (bar.ok ? !validLatency(bar.ms) : bar.ms != null) throw new Error("探测结果与延迟不符")
    if (!bar.ok) failures++
  }
  const latest_ms = bars.at(-1)?.ms ?? null
  const fail_rate = Math.round(failures * 1000 / Math.max(1, bars.length)) / 10
  return row.refreshState === undefined && bars === row.bars && row.latest_ms === latest_ms && row.fail_rate === fail_rate
    ? row : { ...row, bars, latest_ms, fail_rate, refreshState: undefined }
}

const checkSetting = (value: number | null, min: number) =>
  value !== null && Number.isSafeInteger(value) && value >= min ? value : null

function readPublicChecks(raw: unknown) {
  const checks = unwrapArray<PublicPushCheck>(raw, "checks", "items")
  const ids = new Set<number>()
  let invalid = 0
  const rows = checks.map((row): PublicPushCheck => {
    // Only isolate broken readings after verifying identity and routing.
    if (!Number.isSafeInteger(row?.id) || row.id <= 0 || ids.has(row.id) ||
        (row.node_id != null && (!Number.isSafeInteger(row.node_id) || row.node_id < 0)) ||
        typeof row.name !== "string" || typeof (row.group_name ?? "") !== "string") throw new Error("链路采样无效")
    ids.add(row.id)
    // Tooltips can still open for a failed reading. Do not coerce arbitrary
    // JSON into text or substitute a guessed alert policy for missing data.
    const check = { ...row,
      chain: typeof row.chain === "string" ? row.chain : "",
      last_msg: typeof row.last_msg === "string" ? row.last_msg : "",
      interval_secs: checkSetting(row.interval_secs, 1),
      grace_secs: checkSetting(row.grace_secs, 0),
      alert_after: checkSetting(row.alert_after, 1),
    }
    try {
      const state = readPushState(check)
      const samples = row.samples == null ? [] : orderedPushSamples(row.samples)
      return samples === row.samples ? state : { ...state, samples }
    } catch {
      invalid++
      return { ...check, samples: [], refreshState: "failed", last_status: "unknown", stale: false,
        last_push_at: 0, last_ping_ms: null, last_msg: "",
        fail_rate_1h: null, avg_ms_1h: null, p99_ms_1h: null }
    }
  })
  if (invalid && invalid === rows.length) throw new Error("链路采样无效")
  return rows
}

// A transient failure can retain a timeline, an explicit refusal cannot.
export type StripRead<T> = T | null | "denied"
async function stripSnapshot<T>(path: string, read: (raw: unknown) => T, empty: (values: T) => boolean, fallback: () => T): Promise<StripRead<T>> {
  // The next poll is the retry. A timeout must not start another six
  // attempts that outlive their 60-second refresh or a hidden page.
  try {
    const values = read(await api<unknown>(path, 0))
    return empty(values) && demo.isDemoShowcaseHost() ? fallback() : values
  } catch (error) {
    if (error instanceof ApiError && (error.status === 401 || error.status === 403)) return "denied"
    return demo.isDemoShowcaseHost() ? fallback() : null
  }
}

export const fetchFocusProbes = (limit = 24) => stripSnapshot(
  `/nodes/focus-probes?limit=${limit}`, normalizeFocusProbes,
  entries => !Object.keys(entries).length, () => demo.buildDemoFocusProbes(limit),
)

export const fetchPublicPushChecks = () => stripSnapshot(
  "/push-checks/public", readPublicChecks,
  rows => !rows.length, demo.buildDemoPublicPushChecks,
)

export async function fetchPushCheckHistory(id: number, hours: number): Promise<PushHistory> {
  try {
    const raw = await api<unknown>(`/push-checks/${id}/history?hours=${hours}`)
    const history = parsePushHistory(raw, id, hours)
    return !history.samples.length && demo.isDemoShowcaseHost() ? { samples: demo.buildDemoPushCheckHistory(id, hours), hours } : history
  } catch (error) {
    if (demo.isDemoShowcaseHost()) return { samples: demo.buildDemoPushCheckHistory(id, hours), hours }
    throw error
  }
}

const SPEED_SERIES_CAP = 60
const POLL_MS = 5000
type Throughput = { rx: number; tx: number }
export const speedHistory = new Map<string | null, Throughput[]>()
export const speedSeriesKey = (mode: "region" | "group", name: string | null) =>
  name === null ? null : `${mode}:${name}`

export function hasThroughput(m: Node["metrics"]): m is NonNullable<Node["metrics"]> {
  return m != null && Number.isFinite(m.net_rx) && m.net_rx >= 0 && Number.isFinite(m.net_tx) && m.net_tx >= 0
}

export function sample(nodes: Node[]): void {
  const sums = new Map<string | null, Throughput>()
  const accumulate = (key: string | null, rx: number, tx: number) => {
    const current = sums.get(key)
    if (!current) return void sums.set(key, { rx, tx })
    current.rx += rx
    current.tx += tx
  }
  for (const { country, group, online, metrics } of nodes) {
    // No valid sample for a group ends its current series. A measured
    // zero remains a real sample and does not interrupt the line.
    if (!online || !hasThroughput(metrics)) continue
    const cc = (country ?? "").trim().toUpperCase()
    const rx = metrics.net_rx
    const tx = metrics.net_tx
    accumulate(null, rx, tx)
    accumulate(speedSeriesKey("group", group ?? ""), rx, tx)
    accumulate(speedSeriesKey("region", cc === "UK" ? "GB" : cc), rx, tx)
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
  const [view, update] = useState({
    nodes: null as Node[] | null,
    incidents: [] as Incident[],
    error: null as string | null,
    closed: false,
    lastSyncedAt: null as number | null,
    syncDegraded: false,
  })
  const reconnectRef = useRef<(() => void) | null>(null)

  const retryNow = useCallback(() => reconnectRef.current?.(), [reconnectRef])

  useEffect(() => enabled ? connect() : undefined, [enabled])

  function connect() {

    const wsUrl = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/ws${frames.WS_QUERY}`
    const previewMock = Boolean((globalThis as { __RUSTPROBE_PREVIEW_HUB__?: boolean }).__RUSTPROBE_PREVIEW_HUB__)

    const state = {
      ws: undefined as ReturnType<typeof frames.watchStream> | undefined,
      worker: null as Worker | null,
      workerOwnsWs: false,
      workerFailures: 0,
      pollTimer: null as ReturnType<typeof setInterval> | null,
      retryTimer: null as ReturnType<typeof setTimeout> | null,
      backoffStep: 0,
      lastSampleAt: null as number | null,
      latest: null as Node[] | null,
      epoch: 0,
      liveStream: false,
      streamSeq: 0,
    }

    const markDegraded = (error?: Error) => {
      const stale = state.latest !== null
      if (stale || error) update(prev => ({
        ...prev,
        syncDegraded: stale || prev.syncDegraded,
        error: error?.message ?? prev.error,
        closed: prev.closed || (error instanceof ApiError && error.status === 401),
      }))
    }

    const stopPoll = () => {
      if (!state.pollTimer) return
      clearInterval(state.pollTimer)
      state.pollTimer = null
    }

    const withWorker = (run: (worker: Worker) => void) => {
      try { if (state.worker) run(state.worker) } catch { /* Already detached. */ }
    }
    const sendWorker = (cmd: WorkerCmd) => withWorker(worker => worker.postMessage({ ...cmd, epoch: state.epoch }))

    const commitSnapshot = (merged: { nodes: Node[]; incidents?: Incident[] }) => {
      state.latest = merged.nodes
      const viewList = !merged.nodes.length && demo.isDemoShowcaseHost() ? demo.buildDemoPreviewNodes() : merged.nodes
      const lastSyncedAt = Date.now()
      // Sparklines space samples uniformly. Do not draw a line across a
      // long outage, a clock rollback, or a new foreground session.
      const elapsed = state.lastSampleAt === null ? Infinity : lastSyncedAt - state.lastSampleAt
      if (elapsed < 0 || elapsed > 2 * POLL_MS) speedHistory.clear()
      state.lastSampleAt = lastSyncedAt
      sample(viewList)
      update(prev => ({
        nodes: viewList, incidents: merged.incidents ?? prev.incidents,
        lastSyncedAt, syncDegraded: false, error: null, closed: false,
      }))
    }

    const acceptStream = (snapshot: ReturnType<typeof frames.applyWsFrame>) => {
      state.workerFailures = state.backoffStep = 0
      state.liveStream = true
      state.streamSeq++
      state.ws?.arm()
      stopPoll()
      commitSnapshot(snapshot)
    }

    // Polls can overlap. Advance each channel only when it replies, so a
    // slow connection can still make progress across multiple timer ticks.
    let pollSeq = 0, nodesSeq = 0, incidentsSeq = 0
    const pollSnapshot = () => {
      const seq = ++pollSeq
      const { epoch, streamSeq } = state
      const current = () => epoch === state.epoch && streamSeq === state.streamSeq && !state.liveStream
      const publishIncidents = (incidents: Incident[]) => {
        if (!current() || seq < incidentsSeq || !Array.isArray(incidents)) return
        incidentsSeq = seq
        update(prev => ({ ...prev, incidents }))
      }
      // The five-second timer is already the retry policy. Per-request
      // retries would keep multiplying even after a live stream took over.
      void api<{ incidents: Incident[] }>("/incidents", 0).then(({ incidents }) => publishIncidents(incidents)).catch(() => {})

      return api<ReturnType<typeof frames.applyWsFrame>>("/nodes", 0).then(frame => {
        if (!current()) return
        if (!frames.isStreamFrame(frame, false)) throw new ApiError(200, "节点数据不完整，等待下次刷新")
        // Apply embedded incidents here so a delayed worker seed cannot
        // overwrite a newer incident response on its way back.
        if (Array.isArray(frame.incidents)) {
          publishIncidents(frame.incidents)
          frame = { ...frame, incidents: undefined }
        }
        if (seq < nodesSeq) return
        nodesSeq = seq
        if (state.worker) sendWorker({ cmd: "seed", frame })
        else commitSnapshot(frames.applyWsFrame(state.latest, frame))
      }).catch((error: Error) => {
        if (!current() || seq < nodesSeq || (error instanceof ApiError && error.status === 0 && state.ws?.online())) return
        nodesSeq = seq
        markDegraded(error)
      })
    }

    const ensurePolling = () => {
      state.pollTimer ??= setInterval(pollSnapshot, POLL_MS)
    }

    const cancelRetry = () => {
      if (state.retryTimer) clearTimeout(state.retryTimer)
      state.retryTimer = null
    }

    const queueReconnect = () => {
      cancelRetry()
      const capMs = Math.min(30_000, 1000 * 2 ** Math.min(state.backoffStep, 5))
      state.backoffStep += 1
      const jitterMs = Math.round(capMs * (0.5 + Math.random() * 0.5))
      state.retryTimer = setTimeout(() => {
        state.retryTimer = null
        openStream()
      }, jitterMs)
    }

    const openMainSocket = () => {
      state.ws?.dispose()
      state.ws = undefined
      const read = frames.frameReader()
      try {
        const stream = frames.watchStream(wsUrl, {
          silent: onSilence,
          data(chunk) {
            const current = () => state.ws === stream && stream.online()
            if (!current()) return
            if (state.worker) sendWorker({ cmd: "ingest", data: chunk })
            else read(chunk, frame => {
              if (!current()) return
              if (!frames.isStreamFrame(frame, state.liveStream)) return onGap()
              acceptStream(frames.applyWsFrame(state.latest, frame))
            }, () => { if (current()) onGap() })
          },
          closed() {
            if (state.ws !== stream) return
            state.ws = undefined
            state.liveStream = false
            markDegraded()
            sendWorker({ cmd: "disconnect" })
            ensurePolling()
            queueReconnect()
          },
        })
        state.ws = stream
      } catch { markDegraded(); ensurePolling(); queueReconnect() }
    }

    function onSilence() {
      markDegraded(new Error("实时数据流中断，正在重新连接…"))
      reconnectRef.current?.()
    }

    const openStream = () => {
      cancelRetry()
      if (state.worker && state.workerOwnsWs) sendWorker({ cmd: "connect", url: wsUrl })
      else openMainSocket()
    }

    const suspend = () => {
      state.epoch += 1
      state.liveStream = false
      sendWorker({ cmd: "disconnect" })
      state.ws?.dispose()
      state.ws = undefined
      stopPoll()
      cancelRetry()
    }

    // A later heartbeat cannot replay an omitted removal or metadata change.
    // Retire queued frames, refresh via REST and wait for a new WS snapshot.
    function onGap() {
      if (!state.liveStream) return
      suspend()
      markDegraded(new Error("实时数据不完整，正在重新同步…"))
      ensurePolling()
      void pollSnapshot()
      queueReconnect()
    }

    const begin = () => {
      state.backoffStep = 0
      state.lastSampleAt = null
      void pollSnapshot()
      openStream()
      return suspend
    }

    const disposeWorker = () => {
      withWorker(worker => worker.terminate())
      state.worker = null
      state.workerOwnsWs = false
    }

    if (canUseModuleWorker()) {
      try {
        const w = new Worker(new URL("./wsWorker.ts", import.meta.url), { type: "module" })
        state.worker = w
        state.workerOwnsWs = !previewMock
        w.onmessage = (ev: MessageEvent<WorkerMsg>) => {
          const msg = ev.data
          if (state.worker !== w || !msg || msg.epoch !== state.epoch) return
          if (msg.type === "changes") {
            if (!state.liveStream || state.latest?.length !== msg.size) return onSilence()
            const nodes = state.latest.slice()
            for (const [slot, node] of msg.updates) nodes[slot] = node
            acceptStream({ nodes, incidents: msg.incidents })
          } else if (msg.type === "frame") {
            if (msg.source === "stream") acceptStream(msg)
            else if (!state.liveStream) commitSnapshot(msg)
          } else if (msg.type === "gap") {
            onGap()
          } else if (msg.type === "silent") {
            onSilence()
          } else if (msg.type === "close") {
            state.liveStream = false
            markDegraded()
            if (msg.everOpened) {
              state.workerFailures = 0
            } else if (state.workerOwnsWs && ++state.workerFailures >= 3) {
              state.workerOwnsWs = false
              openMainSocket(); return
            }
            ensurePolling()
            queueReconnect()
          }
        }
        w.onerror = () => {
          if (state.worker !== w) return
          // The worker may own the socket or have an undecoded frame.
          // In either case restart from a snapshot, never a partial delta.
          disposeWorker()
          markDegraded()
          reconnectRef.current?.()
        }
      } catch { disposeWorker() }
    }

    const live = whileVisible(begin)
    reconnectRef.current = live.refresh
    return disposeTogether(() => { reconnectRef.current = null }, live.dispose, disposeWorker)
  }

  return { ...view, retryNow }
}
