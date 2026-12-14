import { ApiError, type PathProbeMeasurement, type PathProbeNode, type PathProbeRequest } from "./controlClient.ts"

export const MAX_PATH_NODES = 4
export type PathProbeAction = "latency" | "compare" | "download"

export type PathProbeStep = {
  path: PathProbeNode[]
  request: PathProbeRequest
  unsupported?: string
}

export type PathProbeOutcome =
  | { kind: "queued" | "running" | "stopped" }
  | { kind: "failed"; message: string }
  | { kind: "result"; measurement: PathProbeMeasurement }

export function nodeLabel(node: PathProbeNode) {
  return node.name || node.alias
}

export function targetLabel(id: string) {
  if (id === "google") return "Google DNS (8.8.8.8)"
  if (id === "cloudflare") return "Cloudflare DNS (1.1.1.1)"
  return `自定义 · ${id}`
}

export function addPathNode(route: number[], id: number) {
  return route.length < MAX_PATH_NODES && !route.includes(id) ? [...route, id] : route
}

export function movePathNode(route: number[], index: number, direction: -1 | 1) {
  const nextIndex = index + direction
  if (index < 0 || index >= route.length || nextIndex < 0 || nextIndex >= route.length) return route
  const next = [...route]
  next[index] = route[nextIndex]
  next[nextIndex] = route[index]
  return next
}

export function pathProbePlan(route: PathProbeNode[], target: string, action: PathProbeAction): PathProbeStep[] {
  if (!target || !route.length || route.length > MAX_PATH_NODES || new Set(route.map((node) => node.id)).size !== route.length) return []
  const paths = action === "compare"
    ? route.slice(1).map((_, index) => route.slice(0, index + 2))
    : [route]
  return paths.map((path) => {
    const exit = path[path.length - 1]
    const capability = exit.targets.find((item) => item.id === target)
    const mode = action === "download" ? "download" : "latency"
    let unsupported: string | undefined
    if (!capability) unsupported = `${nodeLabel(exit)} 未配置此目标`
    else if (mode === "download" && !capability.download) unsupported = `${nodeLabel(exit)} 的此目标仅支持延迟测试`
    return { path, request: { nodes: path.map((node) => node.id), target, mode }, unsupported }
  })
}

const FAILURE_MESSAGES: ReadonlyMap<string, string> = new Map([
  ["busy", "链路节点正忙"],
  ["route_unconfigured", "转发阶段 · 下一节点未配置"],
  ["peer_unreachable", "转发阶段 · 下一节点无法连接"],
  ["peer_auth", "转发阶段 · 节点身份校验失败"],
  ["exit_failed", "出口阶段 · 目标探测失败"],
  ["incomplete", "下载阶段 · 未取得完整样本"],
  ["timeout", "链路执行超时"],
  ["bad_request", "节点拒绝了测速请求"],
])

export function measurementError(error: string | null) {
  return error ? FAILURE_MESSAGES.get(error) ?? "节点返回了未知错误" : null
}

function requestFailure(error: unknown) {
  if (error instanceof ApiError) {
    switch (error.status) {
      case 400: return "参数或节点能力已变化，请刷新节点后重试"
      case 401: return "登录已失效，请重新登录"
      case 403: return "测速需要管理员权限"
      case 409: return "节点离线、配置已变化或别名冲突，请刷新节点"
      case 429: return "Hub 正忙或仍在冷却，请稍后再试"
      case 504: return "Hub 等待链路结果超时"
      default: return error.message
    }
  }
  return "测速请求失败，请重试"
}

export function formatProbeRtt(microseconds: number | null) {
  return microseconds != null && Number.isFinite(microseconds) && microseconds >= 0
    ? `${(microseconds / 1000).toFixed(2)} ms`
    : "—"
}

export function formatProbeSpeed(measurement: PathProbeMeasurement) {
  const { bytes, elapsed_us, error } = measurement
  if (error || bytes == null || elapsed_us == null || !Number.isFinite(bytes) || !Number.isFinite(elapsed_us)
    || bytes <= 0 || elapsed_us <= 0) return "—"
  return `${((bytes * 8) / elapsed_us).toFixed(2)} Mbps`
}

// Give the Hub's shared 2-second start gate time to reopen before the next prefix.
const PROBE_GAP_MS = 2100

export async function executePathProbePlan(
  plan: PathProbeStep[],
  run: (request: PathProbeRequest, signal: AbortSignal) => Promise<PathProbeMeasurement>,
  signal: AbortSignal,
  report: (index: number, outcome: PathProbeOutcome) => void,
) {
  let alreadySent = false
  let stopped = false
  for (const [index, step] of plan.entries()) {
    if (step.unsupported) continue
    if (!stopped && alreadySent) await new Promise<void>((resolve) => setTimeout(resolve, PROBE_GAP_MS))
    if (signal.aborted) return
    if (stopped) {
      report(index, { kind: "stopped" })
      continue
    }

    alreadySent = true
    report(index, { kind: "running" })
    try {
      const measurement = await run(step.request, signal)
      if (signal.aborted) return
      report(index, { kind: "result", measurement })
    } catch (error) {
      if (signal.aborted) return
      report(index, { kind: "failed", message: requestFailure(error) })
      if (error instanceof ApiError && [401, 403, 429].includes(error.status)) stopped = true
    }
  }
}
