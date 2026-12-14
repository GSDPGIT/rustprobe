import type { Node, PingKind, PingTask } from "./types.ts"
import { isDomesticOrHkNode } from "./fleetHelpers.ts"

export function regionChoices(nodes: Pick<Node, "id" | "country" | "country_pin">[]) {
  const domesticIds: number[] = []
  const overseasIds: number[] = []
  let unknownCount = 0
  for (const node of nodes) {
    if (isDomesticOrHkNode(node)) domesticIds.push(node.id)
    else if (node.country_pin?.trim() || node.country?.trim()) overseasIds.push(node.id)
    else unknownCount++
  }
  return { domesticIds, overseasIds, unknownCount }
}

export function editProbe(task: Partial<PingTask>) {
  const kind: PingKind = task.kind === "http" || task.kind === "icmp" ? task.kind : "tcp"
  return {
    id: task.id,
    kind,
    name: task.name ?? "",
    target: task.target ?? "",
    interval: String(task.interval ?? 60),
    code: task.expect_code ? String(task.expect_code) : "",
    expect_keyword: task.expect_keyword ?? "",
    auto_join: Boolean(task.auto_join),
    card_pin: Boolean(task.card_pin),
    chain: task.chain ?? "",
  }
}

// A bracketed IPv6 address can carry a port. An unbracketed IPv6 address
// ends in a hextet, not a port, even if it consists only of decimal digits.
function hostOnly(target: string) {
  if (target.startsWith("[")) {
    const close = target.indexOf("]")
    return close > 1 ? target.slice(1, close) : target
  }
  return /^([^:]+):\d+$/.exec(target)?.[1] ?? target
}

export const INTERVAL_SECONDS = { min: 5, max: 3600 }
export const HTTP_STATUS = { min: 100, max: 599 }

export function prepareProbe(
  draft: ReturnType<typeof editProbe>,
  selection: { base: number[]; ids: number[] },
) {
  const { id, kind, auto_join, card_pin } = draft
  const name = draft.name.trim()
  const raw = draft.target.trim()
  const target = kind === "icmp" ? hostOnly(raw) : raw
  if (!name || !target) return { error: "请填写名称和探测目标" }
  const http = kind === "http"
  if (http && !/^https?:\/\/.+/i.test(target)) {
    return { error: "HTTP / HTTPS 监控目标须以 https:// 或 http:// 开头" }
  }
  const interval = Number(draft.interval)
  if (!Number.isInteger(interval) || interval < INTERVAL_SECONDS.min || interval > INTERVAL_SECONDS.max) {
    return { error: "探测间隔要填 5–3600 之间的整数秒" }
  }
  const code = http ? Number(draft.code.trim()) : 0
  if (code !== 0 && (!Number.isInteger(code) || code < HTTP_STATUS.min || code > HTTP_STATUS.max)) {
    return { error: "期望状态码请填 0（或留空）表示 2xx/3xx，或 100–599 之间的 HTTP 状态码" }
  }
  return {
    body: {
      ...(id ? { id, base: selection.base } : {}),
      name,
      target,
      interval,
      kind,
      expect_code: code,
      expect_keyword: http ? draft.expect_keyword : "",
      nodes: selection.ids,
      auto_join,
      card_pin,
      chain: draft.chain.trim(),
    },
  }
}
