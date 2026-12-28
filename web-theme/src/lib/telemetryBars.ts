import type { FocusProbeItem, PublicPushCheck } from "./fleetClient"

type LatencyPoint = { ms: number | null; ok: boolean }
export const validLatency = (ms: number | null | undefined): ms is number =>
  typeof ms === "number" && Number.isFinite(ms) && ms >= 0

export const telemetryPercent = (value: number | null | undefined) =>
  typeof value === "number" && value >= 0 && value <= 100 ? value : null

export function cardFailureLabel(value: number | null | undefined) {
  const rate = telemetryPercent(value)
  if (rate === null) return "—"
  if (rate > 0 && rate < 0.1) return "<0.1%"
  if (rate > 99.9 && rate < 100) return ">99.9%"
  return rate.toFixed(1) + "%"
}

type Reading = { text: string; tone: "ok" | "warn" | "fail" }
function updateNotice(state: "waiting" | "failed", en: boolean, ja: boolean): Reading {
  const text = state === "waiting" ? (en ? "Updating" : "更新中")
    : (en ? "Update failed" : ja ? "更新失敗" : "更新失败")
  return { tone: "warn", text }
}

export function pushTimeMs(ts: number) {
  if (!Number.isSafeInteger(ts) || ts <= 0 || ts > 8.64e15) return null
  return ts < 1e12 ? ts * 1000 : ts
}

// Each strip is keyed by time within one check or pinned probe. Overlapping
// pages can mix second and millisecond timestamps. Copy only on disorder.
export function orderedTelemetry<T extends { ts: number; ok: boolean }>(
  input: T[], label: string, identical: (a: T, b: T) => boolean,
) {
  if (!Array.isArray(input)) throw new Error(`缺少有效的${label}采样列表`)
  let previous = 0, ordered = true
  for (const row of input) {
    const at = pushTimeMs(row?.ts)
    if (at === null || typeof row.ok !== "boolean") throw new Error(`${label}采样时间或状态无效`)
    if (at <= previous) ordered = false
    previous = at
  }
  if (ordered) return input
  const time = (row: T) => pushTimeMs(row.ts)!
  const sorted = input.slice().sort((a, b) => time(a) - time(b))
  let n = 0
  for (const row of sorted) {
    const last = sorted[n - 1]
    if (!last || time(last) !== time(row)) {
      sorted[n++] = row
      continue
    }
    if (last.ok !== row.ok || !identical(last, row)) {
      throw new Error(`${label}采样时间重复或结果冲突，请重新读取`)
    }
  }
  sorted.length = n
  return sorted
}

export function pushReading(m: Pick<PublicPushCheck, "last_status" | "last_ping_ms" | "last_push_at" | "stale" | "refreshState">, en: boolean, ja: boolean): Reading {
  if (m.refreshState) return updateNotice(m.refreshState, en, ja)
  if (m.last_status === "down") return { tone: "fail", text: en ? "Timeout" : ja ? "タイムアウト" : "超时下线" }
  if (m.last_status === "fail") return { tone: "fail", text: en ? "Error" : ja ? "異常" : "异常" }
  if (m.stale) return { tone: "warn", text: en ? "Stale" : ja ? "期限切れ" : "已过期" }
  if (m.last_status === "pending" || pushTimeMs(m.last_push_at) === null) return { tone: "warn", text: en ? "Pending" : ja ? "待機中" : "等待上报" }
  if (m.last_status !== "ok") return { tone: "warn", text: en ? "Unknown" : ja ? "不明" : "未知" }
  return { tone: "ok", text: validLatency(m.last_ping_ms) ? `${Math.round(m.last_ping_ms)} ms` : en ? "OK" : "正常" }
}

export function focusReading(m: Pick<FocusProbeItem, "bars" | "latest_ms" | "fail_rate" | "refreshState">, en: boolean, ja: boolean): Reading & { rate: number | null } {
  if (m.refreshState) return { ...updateNotice(m.refreshState, en, ja), rate: null }
  // The hub also returns fail_rate=0 for a pin with no observations yet.
  const last = m.bars?.at(-1)
  const rate = last ? telemetryPercent(m.fail_rate) : null
  if (last?.ok === false) return { tone: "fail", text: en ? "Timeout" : ja ? "タイムアウト" : "超时", rate }
  if (validLatency(m.latest_ms)) return { tone: "ok", text: `${m.latest_ms} ms`, rate }
  return { tone: "warn", text: en ? "No data" : ja ? "データなし" : "无数据", rate }
}

export type TelemetryBarSample = Pick<LatencyPoint, "ok"> & {
  pct: number
  ms?: LatencyPoint["ms"]
  tip: string
  sla?: number
}

export type LatencyGradientRgb = {
  topRgb: string
  botRgb: string
  hex: string
}

// Primary bars show local variation. The second track mixes magnitude
// with jitter. Both share the same sample window, language and alignment.
export function normalizeLatencySamples(
  raw: LatencyPoint[],
  slots: number,
  lang = "zh-CN",
  mode: "absolute" | "local" = "absolute",
): TelemetryBarSample[] {
  const local = mode === "local"
  const [missing, timeout, failed] = lang.startsWith("en") ? ["No data", "Timeout", "Failed"]
    : lang.startsWith("ja") ? ["データなし", "タイムアウト", "失敗"] : ["无数据", "超时", "失败"]
  const tail = raw.length > slots ? raw.slice(-slots) : raw
  let low = Infinity, high = 0, mean = 0, count = 0
  for (const point of tail) {
    if (!point?.ok || !validLatency(point.ms)) continue
    const ms = point.ms
    low = Math.min(low, ms)
    high = Math.max(high, ms)
    mean += (ms - mean) / ++count
  }
  const start = count ? low : 0
  const span = Math.max(local ? 12 : 25, (count ? high : 100) - start)
  const pad = Math.max(0, Math.trunc(slots - tail.length))
  return Array.from({ length: pad + tail.length }, (_, i) => {
    const point = tail[i - pad]
    const ok = point?.ok ?? true
    const ms = validLatency(point?.ms) ? point.ms : null
    if (ms === null) {
      const tip = ok ? missing : timeout
      return local ? { pct: ok ? 16 : 68, ok, tip } : { pct: ok ? 14 : 78, ok, ms, tip }
    }
    if (!ok) return { pct: local ? 80 : 86, ok, ms, tip: failed }
    const value = local
      ? 20 + ((ms - start) / span) * 76
      : 14 + (Math.min(Math.max(ms, 0), 550) / 550) * 80 + ((ms - mean) / span) * 14
    const pct = Math.max(local ? 14 : 16, Math.min(98, Math.round(value)))
    return { pct, ok, ms, tip: `${local ? ms : Math.round(ms)} ms` }
  })
}

/** Maps a latency millisecond sample to a smooth multi-tier gradient matching the card's bar language. */
export function latencyGradientFor(
  ms: number | null | undefined,
  ok: boolean,
  fallbackTopRgb: string,
  fallbackBotRgb: string,
  dangerRgb = "248,113,113",
  dark = false,
): LatencyGradientRgb {
  if (!ok) return { topRgb: dangerRgb, botRgb: "225,29,72", hex: dark ? "#fb7185" : "#e11d48" }
  if (!validLatency(ms)) {
    return { topRgb: fallbackTopRgb, botRgb: fallbackBotRgb, hex: dark ? "#38bdf8" : "#0284c7" }
  }
  if (ms <= 120) return { topRgb: "16,185,129", botRgb: "56,189,248", hex: dark ? "#34d399" : "#059669" }
  if (ms <= 240) return { topRgb: fallbackTopRgb, botRgb: fallbackBotRgb, hex: dark ? "#38bdf8" : "#0284c7" }
  if (ms <= 380) return { topRgb: "245,158,11", botRgb: "251,191,36", hex: dark ? "#fbbf24" : "#d97706" }
  return { topRgb: "239,68,68", botRgb: "245,158,11", hex: dark ? "#fb7185" : "#e11d48" }
}

/** A short strip shows the most recent days; a wider one subdivides the same history. */
export const slaDayIndex = (days: number, slots: number, index: number): number =>
  slots <= days ? days - slots + index : Math.floor(index * days / slots)

/**
 * Builds 30d SLA bar samples where 100% days render full-height gradient bars,
 * partial-outage (<99.9%) or offline (0%) days drop in height and shift to amber/red,
 * and backend `255` unrecorded sentinel (or missing `fallbackPct`) renders a neutral no-data bar.
 */
export function buildSlaSamples(
  uptimeBars: number[] | undefined,
  slots: number,
  fallbackPct: number | null,
  lang = "zh-CN",
): TelemetryBarSample[] {
  const isEn = lang.startsWith("en")
  const isJa = lang.startsWith("ja")
  const noDataTip = isEn ? "No data" : isJa ? "データなし" : "暂无数据"
  const fullTip = isEn ? "Full uptime" : isJa ? "終日稼働" : "全天在线"
  const offTip = isEn ? "0.0% · Offline" : isJa ? "0.0% · オフライン" : "0.0% · 离线"
  const partialTip = isEn ? "Partial outage" : isJa ? "一部断絶" : "在线未满"
  return Array.from({ length: Math.ceil(slots) }, (_, i) => {
    const val = uptimeBars?.length ? uptimeBars[slaDayIndex(uptimeBars.length, slots, i)] : fallbackPct
    // `255` is the hub sentinel for days before a node had recorded uptime history.
    const v = telemetryPercent(val)
    if (v === null) {
      return { pct: 18, ok: true, sla: -1, tip: noDataTip }
    }
    const isFull = v >= 99.9
    const pct = isFull ? 100 : v <= 0 ? 30 : Math.max(36, Math.min(80, Math.round(32 + (v / 100) * 48)))
    const tip = isFull
      ? `${v.toFixed(1)}% · ${fullTip}`
      : v <= 0
        ? offTip
        : `${v.toFixed(1)}% · ${partialTip}`
    return { pct, ok: isFull, sla: v, tip }
  })
}

export function slaBarStyle(
  sla: number | undefined,
  topRgb: string,
  botRgb: string,
  dangerRgb = "248,113,113",
): { topRgb: string; botRgb: string; ghostBg: string | null } {
  const v = sla ?? 100
  if (v < 0) return { topRgb: "148,163,184", botRgb: "100,116,139", ghostBg: "rgba(148,163,184,0.14)" }
  if (v >= 99.9) return { topRgb, botRgb, ghostBg: null }
  if (v >= 95) return { topRgb: "245,158,11", botRgb: "251,191,36", ghostBg: "rgba(245,158,11,0.16)" }
  if (v >= 50) return { topRgb: "249,115,22", botRgb: "239,68,68", ghostBg: "rgba(249,115,22,0.18)" }
  return { topRgb: dangerRgb, botRgb: "225,29,72", ghostBg: "rgba(239,68,68,0.20)" }
}
