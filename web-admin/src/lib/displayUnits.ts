import { attempt } from "./textInput.ts"
import { bytes, cachedIntl, duration, money } from "../../../web-shared/units.ts"
export { bytes, FOREVER, money } from "../../../web-shared/units.ts"

export const rate = (bps: number): string => `${bytes(bps)}/s`
export const diskRate = (bps?: number): string =>
  bps != null && Number.isFinite(bps) && bps >= 0 ? rate(bps) : "—"
export const uptime = (secs: number) => duration(secs, "admin")

export function displayNames(type: "currency" | "region") {
  const names = attempt(() => new Intl.DisplayNames(["zh-CN"], { type }))
  return names ? cachedIntl((code) => names.of(code)) : () => undefined
}

const pad = (v: number) => String(Math.floor(v)).padStart(2, "0")

export function utcOffset(secEast: number): string {
  const mins = Math.round(Math.abs(secEast) / 60)
  return `UTC${secEast < 0 ? "-" : "+"}${pad(mins / 60)}:${pad(mins % 60)}`
}

export const browserClock = () => ({
  offset: -new Date().getTimezoneOffset() * 60,
  zone: Intl.DateTimeFormat().resolvedOptions().timeZone ?? "",
})

const canonicalZone = cachedIntl((timeZone) =>
  new Intl.DateTimeFormat("en-US", { timeZone }).resolvedOptions().timeZone,
)

export function hubZoneName(zone: string, available: string[]): string {
  if (!zone || available.includes(zone)) return zone
  const resolved = canonicalZone(zone)
  return (resolved && available.find((cand) => canonicalZone(cand) === resolved)) || zone
}

const browserZones = cachedIntl(() => Intl.supportedValuesOf("timeZone"))
export const zoneNames = (): string[] => browserZones("timeZone")?.slice() ?? []

const offsetFormat = cachedIntl((timeZone) =>
  new Intl.DateTimeFormat("en-US", { timeZone, timeZoneName: "longOffset" }),
)

export function zoneOffset(zone: string): string | undefined {
  const fmt = offsetFormat(zone)
  if (!fmt) return undefined
  const part = fmt.formatToParts(new Date()).find((p) => p.type === "timeZoneName")?.value
  return part?.replace(/^GMT$/, "GMT+00:00").replace("GMT", "UTC")
}

export const clockTime = (sec: number): string =>
  `${pad(sec / 3600)}:${pad((sec % 3600) / 60)}:${pad(sec % 60)}`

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

export const billingOptions = Object.entries(CYCLE_META).map(([key, { label, months }]) => {
  const title = months === 0 ? "一次性买断" : label.endsWith("付") ? label : label + "付"
  return { key, title: `${title} (${key})` }
})

function customMonths(cycle: string) {
  const custom = Number(/^(\d+)m$/.exec(cycle)?.[1])
  return custom > 0 ? custom : NaN
}

export const cycleMonths = (cycle: string) => CYCLE_META[cycle]?.months ?? customMonths(cycle)

export function cycleLabel(cycle: string): string {
  const preset = CYCLE_META[cycle]
  if (preset) return preset.label
  const months = customMonths(cycle)
  if (!Number.isFinite(months)) return ""
  return months % 12 ? `${months}月` : `${months / 12}年`
}

const FALLBACK_CNY: Record<string, number> = {
  CNY: 1, USD: 7.24, EUR: 7.86, GBP: 9.18, HKD: 0.93, JPY: 0.048,
  TWD: 0.225, SGD: 5.4, CAD: 5.2, AUD: 4.7, KRW: 0.0052, CHF: 8.1, RUB: 0.075, MYR: 1.62,
}

export type MonthlySpendSummary = ReturnType<typeof monthlyCharges>["counts"] &
  Record<"totalText" | "breakdownText", string> & { rateHint?: string }

const normCode = (raw: string | undefined, fallback: string) => {
  const c = (raw || fallback).trim().toUpperCase()
  return c === "RMB" ? "CNY" : c
}

type Bill = { price: number; currency: string; billing_cycle: string }

// Only node changes require a new ledger. Exchange-rate updates operate on
// the distinct currencies without re-reading individual bills.
export function monthlyCharges(bills: Bill[]) {
  const totals = new Map<string, number>()
  const counts = { recurringCount: 0, onceCount: 0 }
  for (const { price, currency, billing_cycle } of bills) {
    if (!(price > 0)) continue
    const period = cycleMonths(billing_cycle)
    if (period === 0) counts.onceCount++
    else if (Number.isFinite(period) && period > 0) {
      const code = normCode(currency, "USD")
      totals.set(code, (totals.get(code) ?? 0) + price / period)
      counts.recurringCount++
    }
  }
  return { totals, counts }
}

type Ledger = Bill[] | ReturnType<typeof monthlyCharges>
export const estimateMonthlySpend = (
  input: Ledger, targetCurrency = "CNY",
  usdRates?: Record<string, number> | null,
  rateSource?: "live" | "cache" | "fallback",
): MonthlySpendSummary => {
  const { totals, counts } = Array.isArray(input) ? monthlyCharges(input) : input
  const describe = (totalText: string, breakdownText: string, rateHint?: string) =>
    rateHint ? { totalText, breakdownText, ...counts, rateHint } : { totalText, breakdownText, ...counts }
  const { recurringCount, onceCount } = counts
  const oneTime = onceCount ? `${onceCount}台买断不计月费` : ""
  if (totals.size <= 1) {
    const first = totals.entries().next().value
    const recurring = `${recurringCount} 台周期计费`
    const noBill = onceCount ? `含 ${onceCount} 台一次性买断（不计月费）` : "未设置周期账单"
    return first
      ? describe(`${money(first[1], first[0])}/月`, [recurring, oneTime].filter(Boolean).join(" · "))
      : describe("免费", noBill)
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
    const source = code === target || targetUsd === undefined ? undefined : usdRateOf(code)
    if (code === target) sumTarget += amt
    else if (targetUsd !== undefined && source !== undefined) {
      sumTarget += amt * (targetUsd / source)
      usedLive = true
    } else if (targetCny !== undefined && FALLBACK_CNY[code] !== undefined) {
      sumTarget += (amt * FALLBACK_CNY[code]) / targetCny
      usedRef = true
    } else skipped++
  }

  const breakdown = labels.join(" + ")
  const live = usedLive && (rateSource === undefined || rateSource === "live" || rateSource === "cache")
  const unit = usedLive ? targetUsd : FALLBACK_CNY.USD / targetCny
  let rateHint = live ? "实时汇率" : "参考汇率"
  if (target !== "USD" && unit !== undefined && Number.isFinite(unit)) rateHint += ` 1 USD ≈ ${money(unit, target)}`
  if (live && usedRef) rateHint += "（部分币种使用参考汇率）"

  return describe(
    skipped < totals.size ? `≈ ${money(sumTarget, target)}/月` : `${breakdown}/月`,
    [breakdown, skipped && "另含未换算币种", oneTime].filter(Boolean).join(" · "),
    rateHint,
  )
}

export function addMonths(isoDate: string, deltaMonths: number): string {
  const [yr, mo, day] = isoDate.split("-").map(Number)
  const dt = new Date(0)
  dt.setUTCFullYear(yr, mo + deltaMonths, 0)
  dt.setUTCDate(Math.min(day, dt.getUTCDate()))
  return dt.toISOString().slice(0, 10)
}
