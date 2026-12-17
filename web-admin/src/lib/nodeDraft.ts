import { wholeIn } from "./textInput.ts"
import { clockSeconds, clockTime, cycleMonths } from "./displayUnits.ts"
import { changes, gbOf, trafficCorrection } from "./fleetHelpers.ts"
import type { Node } from "./types.ts"

export const COUNTER_FIELDS = [["total_rx", "累计下行"], ["total_tx", "累计上行"], ["month_rx", "本月下行"], ["month_tx", "本月上行"]] as const

export const watchList = (raw: string) => raw.split(",").map((s) => s.trim()).filter(Boolean)

type CounterValues = Record<typeof COUNTER_FIELDS[number][0], string>

function counterSnapshot(node: Node, base: number): CounterValues {
  const unit = gbOf(base)
  const readings = {} as CounterValues
  for (const [key] of COUNTER_FIELDS) readings[key] = String(Number((node[key] / unit).toFixed(3)))
  return readings
}

const targets = (node: Node) =>
  Array.isArray(node.watch_targets) ? node.watch_targets.join(", ") : node.watch_targets ?? ""

// The same allowlist drives initial values and the update payload. Derived
// fields (units, dates, numeric limits and the protocol bitset) stay explicit.
const plain = ["public", "remark", "traffic_base", "traffic_mode", "currency"] as const
const trimmed = ["public_remark", "group", "ipv4_pin", "ipv6_pin", "billing_timezone"] as const
type Direct = Pick<Node, typeof plain[number] | typeof trimmed[number]>

function directFields(source: Direct, saving = false): Direct {
  const values = Object.fromEntries(plain.map(key => [key, source[key]])) as Direct
  for (const key of trimmed) values[key] = saving ? source[key]?.trim() ?? "" : source[key]
  return values
}

// Keep live telemetry and hardware reports out of the editable snapshot.
export function editNode(node: Node) {
  const periodMonths = cycleMonths(node.billing_cycle)
  const baseline = counterSnapshot(node, node.traffic_base)
  return { name: node.name,
    ...directFields(node),
    notify: node.notify,
    mute_until: node.mute_until,
    probe_extra: node.probe_extra ?? 0,
    country_pin: node.country_pin,
    watchStr: targets(node),
    baseline,
    counters: baseline,
    limitStr: String(node.traffic_limit / gbOf(node.traffic_base) || ""),
    dayStr: String(node.traffic_reset_day),
    timeStr: clockTime(node.traffic_reset_time ?? 0),
    priceStr: node.price > 0 ? String(node.price) : "",
    expires_at: node.expires_at,
    unitKind: periodMonths === 0 ? "once" : periodMonths % 12 ? "months" : "years",
    unitQty: String(periodMonths % 12 ? periodMonths : periodMonths / 12 || 1),
  }
}

type NodeDraft = ReturnType<typeof editNode>

export function switchMeter(node: Node, form: NodeDraft, next: number): NodeDraft {
  const baseline = counterSnapshot(node, next)
  // Only untouched counters follow the new unit. A cleared edit stays blank.
  const counters = { ...baseline, ...changes(form.baseline, form.counters) }
  return { ...form, traffic_base: next, baseline, counters }
}

export const renewalMonths = (form: NodeDraft) =>
  Number(form.unitQty) * (form.unitKind === "years" ? 12 : 1)

type NodeSave =
  | { tab: "basic" | "traffic"; error: string }
  | { patch: Partial<Node>; correction: Record<string, number> }

export function prepareNode(node: Node, form: NodeDraft): NodeSave {
  const name = form.name.trim()
  if (!name) return { tab: "basic", error: "请填写节点名称" }
  const day = Number(form.dayStr)
  if (!wholeIn(day, { min: 1, max: 31 })) {
    return { tab: "traffic", error: "每月重置日要填 1–31 之间的整数" }
  }
  const cycle = form.unitKind === "once" ? "once" : renewalMonths(form) + "m"
  const unit = gbOf(form.traffic_base)
  const patch = changes(node, { name,
    ...directFields(form, true),
    traffic_limit: Math.round(Number(form.limitStr) * unit),
    traffic_reset_day: day,
    traffic_reset_time: clockSeconds(form.timeStr),
    price: Math.max(0, Number(form.priceStr) || 0),
    billing_cycle: cycleMonths(cycle) === cycleMonths(node.billing_cycle) ? node.billing_cycle : cycle,
    expires_at: form.expires_at || null, notify: Boolean(form.notify),
    mute_until: form.mute_until ?? 0,
    country_pin: form.country_pin?.trim().toUpperCase() ?? "",
  })
  const watches = watchList(form.watchStr).join(",")
  if (watches !== watchList(targets(node)).join(",")) patch.watch_targets = watches
  if (form.probe_extra !== (node.probe_extra ?? 0)) patch.probe_extra = form.probe_extra

  const correction = trafficCorrection(form.baseline, form.counters, unit)
  const amounts = [patch.traffic_limit, ...Object.values(correction)]
  if (amounts.some((value) => value !== undefined && (!Number.isSafeInteger(value) || value < 0))) {
    return { tab: "traffic", error: "流量必须是有效的非负数，且不能超出精确计数范围" }
  }
  return { patch, correction }
}
