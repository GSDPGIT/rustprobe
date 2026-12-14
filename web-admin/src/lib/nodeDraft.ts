import { clockSeconds, clockTime, cycleMonths } from "./displayUnits.ts"
import { changes, gbOf, trafficCorrection } from "./fleetHelpers.ts"
import type { Node } from "./types.ts"

export const COUNTER_FIELDS = [["total_rx", "累计下行"], ["total_tx", "累计上行"], ["month_rx", "本月下行"], ["month_tx", "本月上行"]] as const

export const watchList = (raw: string) => raw.split(",").map((s) => s.trim()).filter(Boolean)

type CounterValues = Record<typeof COUNTER_FIELDS[number][0], string>

function counterSnapshot(node: Node, base: number): CounterValues {
  const unit = gbOf(base)
  return Object.fromEntries(
    COUNTER_FIELDS.map(([k]) => [k, String(Number((node[k] / unit).toFixed(3)))])
  ) as CounterValues
}

function targets(node: Node) {
  return Array.isArray(node.watch_targets) ? node.watch_targets.join(", ") : node.watch_targets ?? ""
}

// Keep live telemetry and hardware reports out of the editable snapshot.
export function editNode(node: Node) {
  const months = cycleMonths(node.billing_cycle)
  const baseline = counterSnapshot(node, node.traffic_base)
  return {
    name: node.name,
    public: node.public,
    public_remark: node.public_remark,
    remark: node.remark,
    group: node.group,
    notify: node.notify,
    mute_until: node.mute_until,
    ipv4_pin: node.ipv4_pin,
    ipv6_pin: node.ipv6_pin,
    country_pin: node.country_pin,
    watchStr: targets(node),
    baseline,
    counters: baseline,
    traffic_base: node.traffic_base,
    traffic_mode: node.traffic_mode,
    limitStr: String(node.traffic_limit / gbOf(node.traffic_base) || ""),
    dayStr: String(node.traffic_reset_day),
    timeStr: clockTime(node.traffic_reset_time ?? 0),
    billing_timezone: node.billing_timezone,
    priceStr: node.price > 0 ? String(node.price) : "",
    currency: node.currency,
    expires_at: node.expires_at,
    unitKind: months === 0 ? "once" : months % 12 ? "months" : "years",
    unitQty: String(months % 12 ? months : months / 12 || 1),
  }
}

type NodeDraft = ReturnType<typeof editNode>

export function switchMeter(node: Node, form: NodeDraft, next: number): NodeDraft {
  const baseline = counterSnapshot(node, next)
  // Only untouched counters follow the new unit. A cleared edit stays blank.
  const counters = { ...baseline, ...changes(form.baseline, form.counters) }
  return { ...form, traffic_base: next, baseline, counters }
}

export function renewalMonths(form: NodeDraft) {
  return Number(form.unitQty) * (form.unitKind === "years" ? 12 : 1)
}

type NodeSave =
  | { tab: "basic" | "traffic"; error: string }
  | { patch: Partial<Node>; correction: Record<string, number> }

export function prepareNode(node: Node, form: NodeDraft, probeExtra: number): NodeSave {
  const name = form.name.trim()
  if (!name) return { tab: "basic", error: "请填写节点名称" }
  const day = Number(form.dayStr)
  if (!Number.isInteger(day) || day < 1 || day > 31) {
    return { tab: "traffic", error: "每月重置日要填 1–31 之间的整数" }
  }
  const cycle = form.unitKind === "once" ? "once" : renewalMonths(form) + "m"
  const unit = gbOf(form.traffic_base)
  const patch = changes(node, {
    name,
    public: form.public,
    remark: form.remark,
    public_remark: form.public_remark?.trim() ?? "",
    group: form.group?.trim() ?? "",
    traffic_mode: form.traffic_mode,
    traffic_limit: Math.round(Number(form.limitStr) * unit),
    traffic_base: form.traffic_base,
    traffic_reset_day: day,
    traffic_reset_time: clockSeconds(form.timeStr),
    billing_timezone: form.billing_timezone?.trim() ?? "",
    price: Math.max(0, Number(form.priceStr) || 0),
    currency: form.currency,
    billing_cycle: cycleMonths(cycle) === cycleMonths(node.billing_cycle) ? node.billing_cycle : cycle,
    expires_at: form.expires_at || null,
    notify: Boolean(form.notify),
    mute_until: form.mute_until ?? 0,
    ipv4_pin: form.ipv4_pin?.trim() ?? "",
    ipv6_pin: form.ipv6_pin?.trim() ?? "",
    country_pin: form.country_pin?.trim().toUpperCase() ?? "",
  })
  const watches = watchList(form.watchStr).join(",")
  if (watches !== watchList(targets(node)).join(",")) patch.watch_targets = watches
  if (probeExtra !== (node.probe_extra ?? 0)) patch.probe_extra = probeExtra

  const correction = trafficCorrection(form.baseline, form.counters, unit)
  const amounts = [patch.traffic_limit, ...Object.values(correction)]
  if (amounts.some((value) => value !== undefined && (!Number.isSafeInteger(value) || value < 0))) {
    return { tab: "traffic", error: "流量必须是有效的非负数，且不能超出精确计数范围" }
  }
  return { patch, correction }
}
