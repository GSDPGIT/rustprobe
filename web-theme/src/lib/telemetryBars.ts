export type TelemetryBarSample = {
  pct: number
  ok: boolean
  tip: string
  ms?: number | null
  sla?: number
}

export type LatencyGradientRgb = {
  topRgb: string
  botRgb: string
  hex: string
}

/**
 * Scales latency samples combining absolute millisecond magnitude (so 60ms vs 220ms vs 450ms
 * have genuinely different heights) with gentle local variance so intra-node jitter remains legible.
 */
export function normalizeLatencySamples(
  raw: { ms: number | null; ok: boolean }[],
  slots: number,
  lang = "zh-CN",
): TelemetryBarSample[] {
  const isEn = lang.startsWith("en")
  const isJa = lang.startsWith("ja")
  const noDataTip = isEn ? "No data" : isJa ? "データなし" : "无数据"
  const timeoutTip = isEn ? "Timeout" : isJa ? "タイムアウト" : "超时"
  const failTip = isEn ? "Failed" : isJa ? "失敗" : "失败"
  const sliced = raw.slice(-slots)
  const pad = Math.max(0, slots - sliced.length)
  const padded = [
    ...Array.from({ length: pad }, () => ({ ms: null as number | null, ok: true })),
    ...sliced,
  ]
  const valid = padded.map((b) => b.ms).filter((v): v is number => v !== null && v > 0)
  const minMs = valid.length ? Math.min(...valid) : 0
  const maxMs = valid.length ? Math.max(...valid) : 100
  const avgMs = valid.length ? valid.reduce((a, b) => a + b, 0) / valid.length : 0
  const span = Math.max(25, maxMs - minMs)

  return padded.map((b) => {
    if (b.ms === null) {
      return { pct: b.ok ? 14 : 78, ok: b.ok, ms: null, tip: b.ok ? noDataTip : timeoutTip }
    }
    if (!b.ok) {
      return { pct: 86, ok: false, ms: b.ms, tip: failTip }
    }
    const absPct = 14 + (Math.min(Math.max(b.ms, 0), 550) / 550) * 80
    const localDelta = ((b.ms - avgMs) / span) * 14
    const pct = Math.max(16, Math.min(98, Math.round(absPct + localDelta)))
    return { pct, ok: true, ms: b.ms, tip: `${Math.round(b.ms)} ms` }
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
  if (ms == null || ms <= 0) {
    return { topRgb: fallbackTopRgb, botRgb: fallbackBotRgb, hex: dark ? "#38bdf8" : "#0284c7" }
  }
  if (ms <= 120) return { topRgb: "16,185,129", botRgb: "56,189,248", hex: dark ? "#34d399" : "#059669" }
  if (ms <= 240) return { topRgb: fallbackTopRgb, botRgb: fallbackBotRgb, hex: dark ? "#38bdf8" : "#0284c7" }
  if (ms <= 380) return { topRgb: "245,158,11", botRgb: "251,191,36", hex: dark ? "#fbbf24" : "#d97706" }
  return { topRgb: "239,68,68", botRgb: "245,158,11", hex: dark ? "#fb7185" : "#e11d48" }
}

/** A short strip shows the most recent days; a wider one subdivides the same history. */
export function slaDayIndex(days: number, slots: number, index: number): number {
  return slots <= days ? days - slots + index : Math.floor(index * days / slots)
}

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
  const hasBars = Boolean(uptimeBars && uptimeBars.length > 0)
  const src: (number | null)[] = hasBars
    ? uptimeBars!
    : Array.from({ length: slots }, () => fallbackPct)
  const out: TelemetryBarSample[] = []
  for (let i = 0; i < slots; i++) {
    const idx = slaDayIndex(src.length, slots, i)
    const val = src[idx]
    // `255` is the hub sentinel for days before a node had recorded uptime history.
    const isNoData =
      val == null || typeof val !== "number" || !Number.isFinite(val) || val < 0 || val === 255
    if (isNoData) {
      out.push({ pct: 18, ok: true, sla: -1, tip: noDataTip })
      continue
    }
    const v = Math.min(100, val)
    const isFull = v >= 99.9
    const pct = isFull ? 100 : v <= 0 ? 30 : Math.max(36, Math.min(80, Math.round(32 + (v / 100) * 48)))
    const tip = isFull
      ? `${v.toFixed(1)}% · ${fullTip}`
      : v <= 0
        ? offTip
        : `${v.toFixed(1)}% · ${partialTip}`
    out.push({ pct, ok: isFull, sla: v, tip })
  }
  return out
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
