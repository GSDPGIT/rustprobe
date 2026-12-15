export type DiskMount = { mount: string; fs: string; total: number; used: number }
export type ContainerInfo = { name: string; image?: string; state: string; status?: string; cpu: number; mem: number }
export type GpuInfo = { name: string; util: number; mem_used: number; mem_total: number; temp: number; power_w?: number }
export type SmartInfo = { device: string; model: string; health: "ok" | "warn" | "crit" | string; temp?: number; wear_pct?: number; power_hours?: number }
export type RouteInfo = { carrier: "CT" | "CU" | "CM" | "INTL" | string; detail: string; line: string; rtt_ms?: number | null }
export type ServiceStatus = { detail: string; kind: "systemd" | "proc" | "port" | "win_svc" | string; name: string; ok: boolean; target: string }
export type UnlockInfo = { region: string; service: "Netflix" | "YouTube" | "ChatGPT" | "Claude" | "Disney+" | "TikTok" | string; status: "ok" | "org" | "no" | string }
export type NetDiagState = "port_blocked" | "ip_blocked" | "true_down" | "ok" | ""
export type PveInfo = { lxc_running: number; lxc_total: number; qemu_running: number; qemu_total: number }
export type UpsInfo = { status: string; charge_pct?: number; runtime_secs?: number; load_pct?: number; power_w?: number }
export type ZfsPool = { name: string; health: string; size: number; alloc: number }

export type Metrics = {
  uptime: number; cpu: number; cpu_steal?: number; cpu_iowait?: number
  load: [number, number, number]; mem_total: number; mem_used: number; mem_cached?: number
  swap_total: number; swap_used: number; disk_total: number; disk_used: number
  disk_read?: number; disk_write?: number; disks?: DiskMount[]
  net_rx: number; net_tx: number; total_rx: number; total_tx: number
  month_rx: number; month_tx: number; tcp: number; udp: number; procs: number
  temp?: number; oom_kills?: number; containers_running?: number; containers_total?: number
  containers?: ContainerInfo[]; gpus?: GpuInfo[]; routes?: RouteInfo[]; services?: ServiceStatus[]
  smart?: SmartInfo[]; unlocks?: UnlockInfo[]; ssh_failed?: number; pve?: PveInfo; ups?: UpsInfo; zfs?: ZfsPool[]
}

export type Node = {
  id: number; name: string; sort: number; public: boolean; online: boolean; country: string
  ip_rir_country?: string; group?: string; public_remark?: string; remark?: string; mute_until?: number
  sla_30d?: number | null; uptime_bars?: number[] | null; net_diag?: NetDiagState; rbl_hits?: string[]
  last_seen: number; last_seen_ago?: number | null; metrics: Metrics | null
  os: string; kernel: string; arch: string; virt: string; cpu_name: string; cpu_cores: number
  mem_total: number; swap_total: number; disk_total: number; agent_version: string
  price: number; currency: string; billing_cycle: string; expires_at: string | null; expires_in?: number | null
  traffic_limit: number; traffic_base?: number; traffic_mode: string; traffic_reset_day: number
  total_rx: number; total_tx: number; month_rx: number; month_tx: number; month_used?: number
  month_start: string; day_rx: number; day_tx: number
}

export type NodeData = Node

export type Incident = {
  id: number; title: string
  status: "investigating" | "identified" | "watching" | "resolved" | "maintenance" | string
  severity?: "minor" | "major" | "critical" | "maintenance" | "info" | string
  message?: string; body?: string; summary?: string
  created_at: number | string; updated_at?: number | string | null; resolved_at?: number | string | null; active?: boolean
}

export type FastMetrics = {
  uptime: number; cpu: number; cpu_steal?: number; cpu_iowait?: number; load?: [number, number, number]
  mem_used: number; mem_cached?: number; net_rx: number; net_tx: number; disk_used: number
  disk_read?: number; disk_write?: number; swap_used: number; tcp: number; udp: number; procs: number
  temp?: number; oom_kills?: number
}

export type NodeDelta = {
  id: number; online: boolean; last_seen: number; last_seen_ago?: number | null; mute_until?: number
  net_diag?: NetDiagState; rbl_hits?: string[]; day_rx: number; day_tx: number
  month_rx: number; month_tx: number; month_used?: number; total_rx: number; total_tx: number
  fast?: FastMetrics | null; node?: Node
}

export type WsFrame =
  | { type: "snapshot"; nodes: Node[]; incidents?: Incident[] }
  | { type: "delta"; ts: number; upserts?: NodeDelta[]; removed?: number[]; incidents?: Incident[] }
  | { type?: undefined; nodes: Node[]; incidents?: Incident[] }

export const WS_QUERY = typeof DecompressionStream === "function" ? "?delta=1&gzip=1" : "?delta=1"

export function isStreamFrame(payload: unknown, seeded: boolean): payload is WsFrame {
  if (!payload || typeof payload !== "object") return false
  const rec = payload as Record<string, unknown>
  if (rec.type === "delta") return seeded && Number.isFinite(rec.ts)
  return (rec.type === "snapshot" || rec.type === undefined) && Array.isArray(rec.nodes)
}

export function frameText(chunk: string | Blob | ArrayBuffer): Promise<string> {
  if (typeof chunk === "string") return Promise.resolve(chunk)
  const src = chunk instanceof Blob ? chunk : new Blob([chunk])
  return new Response(src.stream().pipeThrough(new DecompressionStream("gzip"))).text()
}

const REQUIRED_METRIC_KEYS = [
  "uptime", "cpu", "mem_total", "mem_used", "swap_total", "swap_used", "disk_total", "disk_used",
  "net_rx", "net_tx", "total_rx", "total_tx", "month_rx", "month_tx", "tcp", "udp", "procs",
] as const

const isNonNegNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0

function sanitizeNode(node: Node): Node {
  const m = node.metrics
  if (!m) return node
  const { load } = m
  if (Array.isArray(load) && load.length === 3 && load.every(isNonNegNumber)) {
    for (const key of REQUIRED_METRIC_KEYS) if (!isNonNegNumber(m[key])) return { ...node, metrics: null }
    return node
  }
  return { ...node, metrics: null }
}

export const safeNodes = (nodes: Node[]): Node[] => nodes.map(sanitizeNode)

function mergeFastMetrics(prev: Node, patch: NodeDelta): Metrics | null {
  if (!patch.online || patch.fast === null) return null
  if (!patch.fast || typeof patch.fast !== "object") return prev.metrics
  const seed: Metrics = prev.metrics ?? {
    uptime: 0, cpu: 0, load: [0, 0, 0], mem_total: prev.mem_total, mem_used: 0,
    swap_total: prev.swap_total, swap_used: 0, disk_total: prev.disk_total, disk_used: 0,
    net_rx: 0, net_tx: 0, total_rx: patch.total_rx ?? prev.total_rx, total_tx: patch.total_tx ?? prev.total_tx,
    month_rx: patch.month_rx ?? prev.month_rx, month_tx: patch.month_tx ?? prev.month_tx, tcp: 0, udp: 0, procs: 0,
  }
  const load = Array.isArray(patch.fast.load) && patch.fast.load.length === 3 ? patch.fast.load : seed.load
  return {
    ...seed,
    ...patch.fast,
    load,
    mem_total: seed.mem_total || prev.mem_total,
    swap_total: seed.swap_total ?? prev.swap_total,
    disk_total: seed.disk_total || prev.disk_total,
    total_rx: patch.total_rx ?? seed.total_rx,
    total_tx: patch.total_tx ?? seed.total_tx,
    month_rx: patch.month_rx ?? seed.month_rx,
    month_tx: patch.month_tx ?? seed.month_tx,
  }
}

export function applyWsFrame(prevNodes: Node[] | null, raw: unknown): { nodes: Node[]; incidents?: Incident[] } {
  const pkt = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>
  const incidents = Array.isArray(pkt.incidents) ? (pkt.incidents as Incident[]) : undefined

  if (pkt.type !== "delta") {
    const incoming = Array.isArray(pkt.nodes) ? (pkt.nodes as Node[]) : (prevNodes ?? [])
    return { nodes: safeNodes(incoming), incidents }
  }

  const remove = pkt.removed
  const dropped = Array.isArray(remove) && remove.length ? new Set<number>(remove) : null
  const base = prevNodes ?? []
  const nextList = dropped ? base.filter(n => !dropped.has(n.id)) : base.slice()
  const patches: NodeDelta[] = Array.isArray(pkt.upserts) ? pkt.upserts : []

  // A heartbeat needs no lookup. Sparse updates scan backwards to keep the
  // last matching slot, as the dense index does for duplicate IDs.
  const dense = patches.length > 16 || patches.some(p => p?.node && p.id !== p.node.id)
  const positions = dense ? new Map<number, number>() : null
  if (positions) {
    for (let i = 0; i < nextList.length; i++) positions.set(nextList[i].id, i)
  }
  for (const patch of patches) {
    if (typeof patch?.id !== "number" || dropped?.has(patch.id)) continue
    let slot = positions ? positions.get(patch.id) ?? -1 : nextList.length - 1
    if (!positions) while (slot >= 0 && nextList[slot].id !== patch.id) slot--
    if (patch.node && typeof patch.node === "object") {
      const clean = sanitizeNode(patch.node)
      if (slot >= 0) nextList[slot] = clean
      else {
        positions?.set(clean.id, nextList.length)
        nextList.push(clean)
      }
      continue
    }
    if (slot < 0) continue
    const prior = nextList[slot]
    nextList[slot] = sanitizeNode({
      ...prior,
      online: patch.online,
      last_seen: patch.last_seen ?? prior.last_seen,
      last_seen_ago: patch.last_seen_ago !== undefined ? patch.last_seen_ago : prior.last_seen_ago,
      mute_until: patch.mute_until !== undefined ? patch.mute_until : prior.mute_until,
      net_diag: patch.net_diag !== undefined ? patch.net_diag : prior.net_diag,
      rbl_hits: patch.rbl_hits !== undefined ? patch.rbl_hits : prior.rbl_hits,
      day_rx: patch.day_rx ?? prior.day_rx,
      day_tx: patch.day_tx ?? prior.day_tx,
      month_rx: patch.month_rx ?? prior.month_rx,
      month_tx: patch.month_tx ?? prior.month_tx,
      month_used: patch.month_used !== undefined ? patch.month_used : prior.month_used,
      total_rx: patch.total_rx ?? prior.total_rx,
      total_tx: patch.total_tx ?? prior.total_tx,
      metrics: mergeFastMetrics(prior, patch),
    })
  }

  // Even an empty delta advances hub time. Never compare a remote timestamp
  // against the visitor's clock or invent an age for an unprovisioned node.
  const now = pkt.ts
  if (typeof now === "number" && Number.isFinite(now) && now > 0) {
    for (let i = 0; i < nextList.length; i++) {
      const node = nextList[i]
      if (node.online || !(node.last_seen > 0)) continue
      const age = Math.max(0, now - node.last_seen)
      if (age !== node.last_seen_ago) nextList[i] = { ...node, last_seen_ago: age }
    }
  }
  return { nodes: nextList, incidents }
}

type WireData = Parameters<typeof frameText>[0]

// Both the worker and the fallback reader must decode blobs in arrival order.
// A delayed decode must never update a replacement socket.
export function frameReader(onDrop?: (cause: unknown) => void) {
  let pending = Promise.resolve()
  return (data: WireData, apply: (frame: unknown) => void) => {
    pending = pending.then(async () => apply(JSON.parse(await frameText(data))))
      .catch(cause => { onDrop?.(cause) })
    return pending
  }
}

export function watchStream(url: string, events: {
  data: (chunk: WireData) => void
  silent: () => void
  closed: (opened: boolean) => void
  resetOnOpen?: boolean
}) {
  const transport = new WebSocket(url)
  let opened = false
  let deadline: ReturnType<typeof setTimeout>
  const arm = () => {
    clearTimeout(deadline)
    deadline = setTimeout(events.silent, 10_000)
  }
  const online = () => transport.readyState === WebSocket.OPEN
  const stop = () => {
    clearTimeout(deadline)
    transport.onopen = transport.onmessage = transport.onerror = transport.onclose = null
  }
  transport.onopen = () => {
    opened = true
    if (events.resetOnOpen) arm()
  }
  transport.onmessage = event => { if (online()) events.data(event.data) }
  transport.onerror = () => transport.close()
  transport.onclose = () => {
    stop()
    events.closed(opened)
  }
  arm()
  return { arm, online, dispose() { stop(); transport.close() } }
}
