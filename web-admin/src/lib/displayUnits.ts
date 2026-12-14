const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB", "PB"] as const
export const FOREVER = "∞"

export function bytes(amount: number, decimals?: number, radix = 1024): string {
  if (!amount || amount < 1) return "0 B"
  const exp = Math.min(Math.floor(Math.log(amount) / Math.log(radix)), BYTE_UNITS.length - 1)
  const scaled = amount / radix ** exp
  const precision = exp === 0 ? 0 : (decimals ?? (scaled >= 100 ? 0 : scaled >= 10 ? 1 : 2))
  return `${scaled.toFixed(precision)} ${BYTE_UNITS[exp]}`
}

export const rate = (bps: number): string => `${bytes(bps)}/s`

export function uptime(secs: number): string {
  if (!secs) return "—"
  const d = Math.floor(secs / 86_400)
  const h = Math.floor((secs % 86_400) / 3600)
  const m = Math.floor((secs % 3600) / 60)
  if (d > 0) return `${d} 天 ${h} 小时`
  if (h > 0) return `${h} 小时 ${m} 分`
  return `${m} 分`
}

function cachedIntl<T>(build: (code: string) => T) {
  const formats = new Map<string, T | null>()
  return (code: string) => {
    if (!formats.has(code)) {
      if (formats.size >= 1024) formats.clear()
      try {
        formats.set(code, build(code))
      } catch {
        formats.set(code, null)
      }
    }
    return formats.get(code)
  }
}

const amountFormat = cachedIntl((currency) =>
  new Intl.NumberFormat("zh-CN", { style: "currency", currency, maximumFractionDigits: 2 }),
)

export function money(val: number, currency: string): string {
  return amountFormat(currency)?.format(val) ?? `${currency} ${val.toFixed(2)}`.trim()
}

export function displayNames(type: "currency" | "region") {
  let names: Intl.DisplayNames
  try {
    names = new Intl.DisplayNames(["zh-CN"], { type })
  } catch {
    return () => undefined
  }
  return cachedIntl((code) => names.of(code))
}

const pad = (v: number) => String(Math.floor(v)).padStart(2, "0")

export function utcOffset(secEast: number): string {
  const mins = Math.round(Math.abs(secEast) / 60)
  return `UTC${secEast < 0 ? "-" : "+"}${pad(mins / 60)}:${pad(mins % 60)}`
}

export const browserOffset = () => -new Date().getTimezoneOffset() * 60
export const browserZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone ?? ""

const canonicalZone = cachedIntl((timeZone) =>
  new Intl.DateTimeFormat("en-US", { timeZone }).resolvedOptions().timeZone,
)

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

const offsetFormat = cachedIntl((timeZone) =>
  new Intl.DateTimeFormat("en-US", { timeZone, timeZoneName: "longOffset" }),
)

export function zoneOffset(zone: string): string | undefined {
  const fmt = offsetFormat(zone)
  if (!fmt) return undefined
  const part = fmt.formatToParts(new Date()).find((p) => p.type === "timeZoneName")?.value
  return part?.replace(/^GMT$/, "GMT+00:00").replace("GMT", "UTC")
}

export function clockTime(sec: number): string {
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

  const counts = { recurringCount, onceCount }
  const oneTime = onceCount ? `${onceCount}台买断不计月费` : ""
  if (totals.size <= 1) {
    const first = totals.entries().next().value
    const recurring = `${recurringCount} 台周期计费`
    const noBill = onceCount ? `含 ${onceCount} 台一次性买断（不计月费）` : "未设置周期账单"
    return {
      totalText: first ? `${money(first[1], first[0])}/月` : "免费",
      breakdownText: first ? [recurring, oneTime].filter(Boolean).join(" · ") : noBill,
      ...counts,
    }
  }

  const target = normCode(targetCurrency, "CNY")
  const targetCny = FALLBACK_CNY[target]
  const usdRateOf = (code: string): number | undefined => {
    if (!usdRates) return undefined
    const rate = usdRates[code] ?? (code === "USD" ? 1 : undefined)
    return Number.isFinite(rate) && rate > 0 ? rate : undefined
  }
  const targetUsd = usdRateOf(target)

  let sumTarget = 0
  let usedLive = false
  let usedRef = false
  const labels: string[] = []
  let skipped = 0

  for (const [code, amt] of totals) {
    labels.push(money(amt, code))
    if (code === target) {
      sumTarget += amt
      continue
    }
    const srcUsd = targetUsd !== undefined ? usdRateOf(code) : undefined
    if (targetUsd !== undefined && srcUsd !== undefined) {
      sumTarget += amt * (targetUsd / srcUsd)
      usedLive = true
    } else if (targetCny !== undefined && FALLBACK_CNY[code] !== undefined) {
      sumTarget += (amt * FALLBACK_CNY[code]) / targetCny
      usedRef = true
    } else {
      skipped++
    }
  }

  const breakdown = labels.join(" + ")
  const live = usedLive && (rateSource === undefined || rateSource === "live" || rateSource === "cache")
  const unit = usedLive ? targetUsd : FALLBACK_CNY.USD / targetCny
  let rateHint = live ? "实时汇率" : "参考汇率"
  if (target !== "USD" && unit !== undefined && Number.isFinite(unit)) rateHint += ` 1 USD ≈ ${money(unit, target)}`
  if (live && usedRef) rateHint += "（部分币种使用参考汇率）"

  return {
    totalText: skipped < totals.size ? `≈ ${money(sumTarget, target)}/月` : `${breakdown}/月`,
    breakdownText: [breakdown, skipped && "另含未换算币种", oneTime].filter(Boolean).join(" · "),
    ...counts,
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
