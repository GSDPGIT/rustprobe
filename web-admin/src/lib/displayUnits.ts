const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB", "PB"] as const
export const FOREVER = "∞"

export function bytes(amount: number, decimals?: number, radix = 1024): string {
  if (!amount || amount < 1) return "0 B"
  const exp = Math.min(Math.floor(Math.log(amount) / Math.log(radix)), BYTE_UNITS.length - 1)
  const scaled = amount / radix ** exp
  const precision = exp === 0 ? 0 : (decimals ?? (scaled >= 100 ? 0 : scaled >= 10 ? 1 : 2))
  return `${scaled.toFixed(precision)} ${BYTE_UNITS[exp]}`
}

export const rate = (bps: number): string => (!bps || bps < 1 ? "0 B/s" : `${bytes(bps)}/s`)

export function uptime(secs: number): string {
  if (!secs) return "—"
  const d = Math.floor(secs / 86_400)
  const h = Math.floor((secs % 86_400) / 3600)
  const m = Math.floor((secs % 3600) / 60)
  if (d > 0) return `${d} 天 ${h} 小时`
  if (h > 0) return `${h} 小时 ${m} 分`
  return `${m} 分`
}

const CURRENCY_FMT = new Map<string, Intl.NumberFormat>()

export function money(val: number, currency: string): string {
  try {
    let fmt = CURRENCY_FMT.get(currency)
    if (!fmt) {
      fmt = new Intl.NumberFormat("zh-CN", { style: "currency", currency, maximumFractionDigits: 2 })
      CURRENCY_FMT.set(currency, fmt)
    }
    return fmt.format(val)
  } catch {
    return `${currency} ${val.toFixed(2)}`.trim()
  }
}

export function utcOffset(secEast: number): string {
  const mins = Math.round(Math.abs(secEast) / 60)
  const hh = String(Math.floor(mins / 60)).padStart(2, "0")
  const mm = String(mins % 60).padStart(2, "0")
  return `UTC${secEast < 0 ? "-" : "+"}${hh}:${mm}`
}

export const browserOffset = () => -new Date().getTimezoneOffset() * 60
export const browserZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone ?? ""

function canonicalZone(tz: string): string | undefined {
  try {
    return new Intl.DateTimeFormat("en-US", { timeZone: tz }).resolvedOptions().timeZone
  } catch {
    return undefined
  }
}

export function hubZoneName(zone: string, available: string[]): string {
  if (!zone || available.includes(zone)) return zone
  const resolved = canonicalZone(zone)
  return (resolved && available.find((cand) => canonicalZone(cand) === resolved)) || zone
}

export function zoneNames(): string[] {
  try {
    return Intl.supportedValuesOf("timeZone")
  } catch {
    return []
  }
}

const ZONE_FMT_CACHE = new Map<string, Intl.DateTimeFormat | null>()

export function zoneOffset(zone: string): string | undefined {
  let fmt = ZONE_FMT_CACHE.get(zone)
  if (fmt === undefined) {
    try {
      fmt = new Intl.DateTimeFormat("en-US", { timeZone: zone, timeZoneName: "longOffset" })
    } catch {
      fmt = null
    }
    ZONE_FMT_CACHE.set(zone, fmt)
  }
  if (!fmt) return undefined
  const part = fmt.formatToParts(new Date()).find((p) => p.type === "timeZoneName")?.value
  return part?.replace(/^GMT$/, "GMT+00:00").replace("GMT", "UTC")
}

export function clockTime(sec: number): string {
  const pad = (v: number) => String(Math.floor(v)).padStart(2, "0")
  return `${pad(sec / 3600)}:${pad((sec % 3600) / 60)}:${pad(sec % 60)}`
}

export function clockSeconds(raw: string): number {
  const [h = 0, m = 0, s = 0] = raw.split(":").map(Number)
  return Number.isInteger(h) && Number.isInteger(m) && Number.isInteger(s) ? h * 3600 + m * 60 + s : 0
}

const CYCLE_META: Record<string, { months: number; label: string }> = {
  monthly: { months: 1, label: "月付" },
  quarterly: { months: 3, label: "季付" },
  semiannual: { months: 6, label: "半年" },
  yearly: { months: 12, label: "年付" },
  biennial: { months: 24, label: "两年" },
  triennial: { months: 36, label: "三年" },
  once: { months: 0, label: "买断" },
}

export function cycleMonths(cycle: string): number {
  const hit = CYCLE_META[cycle]
  if (hit) return hit.months
  const custom = Number(/^(\d+)m$/.exec(cycle)?.[1])
  return custom > 0 ? custom : NaN
}

export function cycleLabel(cycle: string): string {
  const hit = CYCLE_META[cycle]
  if (hit) return hit.label
  const m = cycleMonths(cycle)
  if (!Number.isFinite(m) || m <= 0) return ""
  return m % 12 === 0 ? `${m / 12}年` : `${m}月`
}

const FALLBACK_CNY: Record<string, number> = {
  CNY: 1, USD: 7.24, EUR: 7.86, GBP: 9.18, HKD: 0.93, JPY: 0.048,
  TWD: 0.225, SGD: 5.4, CAD: 5.2, AUD: 4.7, KRW: 0.0052, CHF: 8.1, RUB: 0.075, MYR: 1.62,
}

export interface MonthlySpendSummary {
  totalText: string
  breakdownText: string
  recurringCount: number
  onceCount: number
  rateHint?: string
}

const normCode = (raw: string | undefined, fallback: string) => {
  const c = (raw || fallback).trim().toUpperCase()
  return c === "RMB" ? "CNY" : c
}

export function estimateMonthlySpend(
  nodes: { price: number; currency: string; billing_cycle: string }[],
  targetCurrency = "CNY",
  usdRates?: Record<string, number> | null,
  rateSource?: "live" | "cache" | "fallback",
): MonthlySpendSummary {
  const totals = new Map<string, number>()
  let recurringCount = 0
  let onceCount = 0

  for (const n of nodes) {
    if (!(n.price > 0)) continue
    const months = cycleMonths(n.billing_cycle)
    if (months === 0) {
      onceCount += 1
      continue
    }
    if (!Number.isFinite(months) || months < 0) continue
    const code = normCode(n.currency, "USD")
    totals.set(code, (totals.get(code) ?? 0) + n.price / months)
    recurringCount += 1
  }

  if (!totals.size) {
    return {
      totalText: "免费",
      breakdownText: onceCount > 0 ? `含 ${onceCount} 台一次性买断（不计月费）` : "未设置周期账单",
      recurringCount: 0,
      onceCount,
    }
  }

  if (totals.size === 1) {
    const [[code, sum]] = [...totals.entries()]
    return {
      totalText: `${money(sum, code)}/月`,
      breakdownText: `${recurringCount} 台周期计费${onceCount > 0 ? ` · ${onceCount}台买断不计月费` : ""}`,
      recurringCount,
      onceCount,
    }
  }

  const target = normCode(targetCurrency, "CNY")
  const targetCny = FALLBACK_CNY[target]
  const usdRateOf = (code: string): number | undefined => {
    if (!usdRates) return undefined
    const k = code === "RMB" ? "CNY" : code
    const v = usdRates[k] ?? (k === "USD" ? 1 : undefined)
    return typeof v === "number" && Number.isFinite(v) && v > 0 ? v : undefined
  }
  const targetUsd = usdRateOf(target)
  const liveMode = rateSource === undefined ? Boolean(usdRates) : rateSource === "live" || rateSource === "cache"

  let sumTarget = 0
  let converted = 0
  let usedLive = false
  let usedRef = false
  const skipped: string[] = []
  const labels: string[] = []

  for (const [code, amt] of totals) {
    const text = money(amt, code)
    labels.push(text)
    if (code === target) {
      sumTarget += amt
      converted += 1
      continue
    }
    const srcUsd = targetUsd !== undefined ? usdRateOf(code) : undefined
    if (targetUsd !== undefined && srcUsd !== undefined) {
      sumTarget += amt * (targetUsd / srcUsd)
      converted += 1
      usedLive = true
    } else if (targetCny !== undefined && FALLBACK_CNY[code] !== undefined) {
      sumTarget += (amt * FALLBACK_CNY[code]) / targetCny
      converted += 1
      usedRef = true
    } else {
      skipped.push(text)
    }
  }

  const segments = [labels.join(" + ")]
  if (skipped.length) segments.push("另含未换算币种")
  if (onceCount > 0) segments.push(`${onceCount}台买断不计月费`)

  let rateHint: string
  if (usedLive && targetUsd !== undefined) {
    const prefix = liveMode ? "实时汇率" : "参考汇率"
    const baseHint = target === "USD" ? prefix : `${prefix} 1 USD ≈ ${money(targetUsd, target)}`
    rateHint = liveMode && usedRef ? `${baseHint}（部分币种使用参考汇率）` : baseHint
  } else {
    rateHint =
      target === "USD" || targetCny === undefined
        ? "参考汇率"
        : `参考汇率 1 USD ≈ ${money(FALLBACK_CNY.USD / targetCny, target)}`
  }

  return {
    totalText: converted > 0 ? `≈ ${money(sumTarget, target)}/月` : `${labels.join(" + ")}/月`,
    breakdownText: segments.join(" · "),
    recurringCount,
    onceCount,
    rateHint,
  }
}

export function addMonths(isoDate: string, deltaMonths: number): string {
  const [yr, mo, day] = isoDate.split("-").map(Number)
  const dt = new Date(0)
  dt.setUTCFullYear(yr, mo + deltaMonths, 0)
  dt.setUTCDate(Math.min(day, dt.getUTCDate()))
  return dt.toISOString().slice(0, 10)
}
