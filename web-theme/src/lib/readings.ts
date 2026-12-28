import { observable } from "./lifetime"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"

import { bytes as formatBytes, cachedIntl, duration } from "../../../web-shared/units.ts"
export { FOREVER, money, pair } from "../../../web-shared/units.ts"
import { capacityPercent } from "../../../web-shared/storage.ts"
export { capacityPercent }
export { mountCoverage } from "../../../web-shared/storage.ts"

const DAY_MS = 86_400_000

export const baseOf = ({ traffic_base }: Pick<Node, "traffic_base">) => traffic_base === 1000 ? 1000 : 1024
export const bytes = (val: number, precision?: number, base = 1024) =>
  formatBytes(Number.isFinite(val) ? val : 0, precision, base)
export const compactBytes = (val: number, base = 1024) =>
  formatBytes(Number.isFinite(val) ? val : 0, undefined, base, true)

export const rate = (val: number): string => `${bytes(val, 1)}/s`
export const diskRate = (val?: number): string =>
  val != null && Number.isFinite(val) && val >= 0 ? rate(val) : "—"
export const compactRate = (val: number): string => `${compactBytes(val)}/s`
export const percent = (part: number, whole: number): number => (whole > 0 ? (part / whole) * 100 : 0)

export const liveMetrics = (node: Pick<Node, "online" | "metrics">) =>
  node.online ? node.metrics : null

type Counters = Pick<Node, "month_used" | "month_rx" | "month_tx" | "traffic_mode">

export function monthUsage({ month_used, month_rx, month_tx, traffic_mode }: Counters) {
  if (typeof month_used === "number") return month_used
  switch (traffic_mode) {
    case "up": return month_tx
    case "down": return month_rx
    case "max": return Math.max(month_rx, month_tx)
    default: return month_rx + month_tx
  }
}

export type FleetOrder = "expiry" | "default" | "name" | "uptime" | "load" | "speed" | "cpu" | "mem" | "disk" | "traffic" | "sla" | "value"

export type FleetSort = { sortBy: FleetOrder; asc: boolean }

export function nextFleetSort(current: FleetSort, sortBy: FleetOrder): FleetSort {
  const asc = current.sortBy === sortBy ? !current.asc : sortBy === "name" || sortBy === "expiry"
  return { sortBy, asc }
}

function sortScore(node: Node, field: FleetOrder, currency: TargetCurrency): number | undefined {
  const m = liveMetrics(node)
  switch (field) {
    case "expiry": return expiresIn(node) ?? 999999
    case "uptime": return m?.uptime ?? -1
    case "load": return m?.load[0] ?? -1
    case "speed": return m ? m.net_rx + m.net_tx : -1
    case "cpu": return m?.cpu ?? -1
    case "mem": return m ? capacityPercent(m.mem_used, m.mem_total) : undefined
    case "disk": return m ? capacityPercent(m.disk_used, m.disk_total) : undefined
    case "traffic": return node.traffic_limit > 0 ? percent(monthUsage(node), node.traffic_limit) : monthUsage(node) / 1e12
    case "sla": return node.sla_30d ?? -1
    case "value": return remainingValue(node, currency) ?? -1
    default: return 0
  }
}

// Compute currency, uptime, and usage once per row, never in a comparator.
export function sortFleet(nodes: Node[], field: FleetOrder, direction: number, currency: TargetCurrency) {
  if (field === "default") return nodes
  if (field === "name") return [...nodes].sort((a, b) => a.name.localeCompare(b.name, "zh-CN") * direction)
  return nodes.map(node => ({ node, score: sortScore(node, field, currency) }))
    .sort((a, b) => {
      if (a.score === undefined) return b.score === undefined ? 0 : 1
      if (b.score === undefined) return -1
      return (a.score - b.score) * direction
    })
    .map(entry => entry.node)
}

export const uptime = (secs: number) => duration(secs, "full")
export const shortUptime = (secs: number) => duration(secs, "short")

export function daysUntil(isoDate?: string | null): number | null {
  if (!isoDate) return null
  const ms = Date.parse(`${isoDate}T00:00:00Z`)
  return Number.isNaN(ms) ? null : Math.ceil((ms - Date.now()) / DAY_MS)
}

export function escapeCsvCell(value: unknown): string {
  const text = String(value ?? "")
  const guarded = /^[=+\-@\t\r]/.test(text) ? `'${text}` : text
  return `"${guarded.replace(/"/g, '""')}"`
}

export const expiresIn = (node: { expires_in?: number | null; expires_at: string | null }): number | null =>
  node.expires_in !== undefined ? node.expires_in : daysUntil(node.expires_at)

export function trafficResetCountdown(resetDay?: number | null, refDate = new Date()): number | null {
  if (resetDay == null || !Number.isFinite(resetDay)) return null
  const targetDay = Math.floor(resetDay)
  if (targetDay < 1 || targetDay > 31) return null
  const y = refDate.getFullYear()
  const m = refDate.getMonth()
  const todayMs = new Date(y, m, refDate.getDate()).getTime()
  const clampDate = (yr: number, mo: number) => new Date(yr, mo, Math.min(targetDay, new Date(yr, mo + 1, 0).getDate())).getTime()
  const thisMonthMs = clampDate(y, m)
  if (thisMonthMs >= todayMs) return Math.round((thisMonthMs - todayMs) / DAY_MS)
  const nextMonthMs = clampDate(m === 11 ? y + 1 : y, (m + 1) % 12)
  return Math.round((nextMonthMs - todayMs) / DAY_MS)
}

export const splitRemarks = (text?: string | null): string[] =>
  text ? text.split(/[|·]/).map((part) => part.trim()).filter(Boolean) : []

const shortAmounts = [0, 1, 2].map((maximumFractionDigits) =>
  new Intl.NumberFormat("en-US", { minimumFractionDigits: 0, maximumFractionDigits }),
)

const SYMBOLS: Record<string, string> = {
  CNY: "¥", USD: "$", EUR: "€", GBP: "£", HKD: "HK$", JPY: "JP¥",
  KRW: "₩", AUD: "A$", CAD: "C$", SGD: "S$", TWD: "NT$",
}

const currencyCode = (input: string) => (input || "CNY").toUpperCase()

export function shortMoney(amount: number, currency: string) {
  const code = currencyCode(currency)
  const symbol = SYMBOLS[code]
  const mag = Math.abs(amount)
  const maxFrac = code === "JPY" || code === "KRW" || mag >= 1000 ? 0 : mag >= 100 ? 1 : 2
  const text = shortAmounts[maxFrac].format(amount)
  return symbol ? `${symbol}${text}` : `${code} ${text}`
}

export const FX_TO_CNY: Record<string, number> = {
  CNY: 1, RMB: 1, USD: 7.24, EUR: 7.86, GBP: 9.18, HKD: 0.93, JPY: 0.048,
  KRW: 0.0052, AUD: 4.72, CAD: 5.25, SGD: 5.38, TWD: 0.225, CHF: 8.15, RUB: 0.078, MYR: 1.62,
}

export type RatesMeta = { updatedAt: number; source: "live" | "fallback"; rates: Record<string, number> }

const exchange = observable<RatesMeta>({ updatedAt: 0, source: "fallback", rates: { ...FX_TO_CNY } })
export const { current: getRatesMeta, subscribe: subscribeRates, useSnapshot: useLiveRates } = exchange

export function applyRatesPayload(raw: unknown): RatesMeta {
  if (!raw || typeof raw !== "object") return getRatesMeta()
  const body = raw as Record<string, unknown>
  const table = (body.rates && typeof body.rates === "object" ? body.rates : body) as Record<string, unknown>
  const baseCode = typeof body.base === "string" ? body.base.toUpperCase() : ""

  const quotes = new Map<string, number>()
  for (const [key, value] of Object.entries(table)) {
    const code = key.toUpperCase()
    if (!/^[A-Z]{3}$/.test(code) || (typeof value !== "string" && typeof value !== "number")) continue
    const rate = Number(value)
    if (Number.isFinite(rate) && rate > 0) quotes.set(code, rate)
  }
  if (!quotes.size) return getRatesMeta()

  // A quote table can be either already normalized or units per base.
  const usd = quotes.get("CNY") ?? 0
  const perDollar = baseCode === "USD" && usd > 1
  const perYuan = baseCode === "CNY" && (quotes.get("USD") ?? 1) < 1
  if (perDollar) FX_TO_CNY.USD = usd
  for (const [code, price] of quotes) {
    if (code !== "CNY" && code !== "RMB") {
      FX_TO_CNY[code] = perDollar ? usd / price : perYuan ? 1 / price : price
    }
  }
  FX_TO_CNY.CNY = FX_TO_CNY.RMB = 1

  const tsRaw = typeof body.updated_at === "number" ? body.updated_at : typeof body.updatedAt === "number" ? body.updatedAt : Date.now()
  const updatedAt = tsRaw > 0 && tsRaw < 1e12 ? tsRaw * 1000 : tsRaw
  return exchange.publish({ updatedAt, source: body.source === "fallback" ? "fallback" : "live", rates: { ...FX_TO_CNY } })
}

export async function fetchLiveRates(): Promise<RatesMeta> {
  try {
    const resp = await fetch("/api/rates", { signal: AbortSignal.timeout(10_000) })
    if (resp.ok) return applyRatesPayload(await resp.json())
  } catch { /* keep the previous rates on a failed refresh */ }
  return getRatesMeta()
}

export function convertCurrency(amount: number, from: string, to: string) {
  if (!amount || !Number.isFinite(amount)) return 0
  const source = currencyCode(from)
  const target = currencyCode(to)
  const price = FX_TO_CNY[source]
  const unit = FX_TO_CNY[target]
  return source !== target && price && unit ? amount * price / unit : amount
}

const CYCLE_LEN: Record<string, number> = { monthly: 1, quarterly: 3, semiannual: 6, yearly: 12, biennial: 24, triennial: 36 }
const PERIODS: Record<number, { days: number; unit: string }> = {
  1: { days: 30, unit: "月" },
  3: { days: 91, unit: "季" },
  6: { days: 182.5, unit: "半年" },
  12: { days: 365, unit: "年" },
}

export function cycleMonths(plan: string): number | null {
  const months = CYCLE_LEN[plan] ?? Number(/^(\d+)m$/.exec(plan)?.[1])
  return months > 0 ? months : null
}

const periodDays = (months: number) =>
  PERIODS[months]?.days ?? (months % 12 === 0 ? months / 12 * 365 : months * 30.4375)

function cycleText(plan: string, compact: boolean) {
  if (plan === "once") return compact ? "买断" : "一次性"
  const months = cycleMonths(plan)
  if (!months) return plan
  const unit = PERIODS[months]?.unit
  if (unit) return compact ? unit : unit + "付"
  const years = months % 12 === 0
  const count = years ? months / 12 : months
  return compact ? count + (years ? "年" : "月") : count + (years ? " 年付" : " 个月付")
}

export const cycle = (plan: string) => cycleText(plan, false)
export const cycleShort = (plan: string) => cycleText(plan, true)

type Price = Pick<Node, "price" | "currency" | "billing_cycle">
type Bill = Price & Pick<Node, "expires_at" | "expires_in">

function balance(node: Price, target: TargetCurrency, months: number | null, left: number | null) {
  if (!months || left === null) return null
  const fraction = left / periodDays(months)
  return left <= 0 ? 0 : convertCurrency(node.price * fraction, node.currency, target)
}

const paidPeriod = (node: Price) => node.price > 0 ? cycleMonths(node.billing_cycle) : null
const perMonth = (node: Price, target: TargetCurrency, months: number | null) =>
  months ? convertCurrency(node.price / months, node.currency, target) : 0

export const remainingValue = (node: Bill, target: TargetCurrency = "CNY", days = expiresIn(node)) =>
  balance(node, target, paidPeriod(node), days)

// Cards and reports needing all three figures should resolve the expiry and period once.
export function billingSnapshot(node: Bill, target: TargetCurrency = "CNY") {
  const days = expiresIn(node), period = paidPeriod(node)
  return { days, remaining: balance(node, target, period, days), monthly: perMonth(node, target, period) }
}

export const monthlyCost = (node: Price, target: TargetCurrency = "CNY") =>
  perMonth(node, target, paidPeriod(node))

export function fleetBilling(nodes: Node[], target: TargetCurrency = "CNY") {
  const totals = { monthly: 0, annual: 0, daily: 0, remaining: 0, paidCount: 0, expiringSoon: 0 }
  for (const node of nodes) {
    const left = expiresIn(node)
    if (left !== null && left <= 7) totals.expiringSoon++
    if (!(node.price > 0)) continue
    totals.paidCount++
    const months = paidPeriod(node)
    totals.monthly += perMonth(node, target, months)
    totals.remaining += balance(node, target, months, left) ?? 0
  }
  totals.annual = totals.monthly * 12
  totals.daily = totals.annual / 365
  return totals
}

export const osName = (raw: string): string =>
  raw ? raw.replace("GNU/Linux ", "").replace(/\s*\([^)]*\)\s*$/, "").trim() : ""

export function distroShort(raw: string): string {
  const clean = osName(raw)
  const match = clean.match(/^([A-Za-z]+(?:\s+Linux)?)\s*(\d+(?:\.\d+)?)?/i)
  if (!match) return clean.slice(0, 14)
  const name = match[1].replace(/\s+Linux$/i, "")
  return match[2] ? `${name} ${match[2].split(".")[0]}` : name
}

export const cpuName = (raw: string): string =>
  raw ? raw.replace(/\((R|TM|r|tm)\)/g, "").replace(/\s+(CPU|Processor)\b/g, "").replace(/\s+\d+-Core\b/g, "").replace(/\s+/g, " ").trim() : ""

export const deployed = (node: { cpu_cores: number; mem_total: number }): boolean => node.cpu_cores > 0 || node.mem_total > 0

export const isInMaintenance = (node: { mute_until?: number }, nowSec = Date.now() / 1000): boolean =>
  typeof node.mute_until === "number" && node.mute_until > nowSec

export const muteRemainingText = (muteUntil?: number, nowSec = Date.now() / 1000): string =>
  muteUntil && muteUntil > nowSec ? `计划维护中（剩余 ${uptime(Math.ceil(muteUntil - nowSec))}）` : ""

export function powerHoursText(hours?: number): string {
  if (hours == null || !Number.isFinite(hours) || hours < 0) return "—"
  const rounded = Math.round(hours)
  const label = `${rounded.toLocaleString("en-US")}h`
  if (rounded >= 8760) return `${label} (${(rounded / 8760).toFixed(1)}年)`
  return rounded >= 48 ? `${label} (${Math.floor(rounded / 24)}天)` : label
}

export function fleetParts(
  nodes: { online: boolean; cpu_cores: number; mem_total: number; mute_until?: number }[],
  nowSec = Date.now() / 1000,
): string[] {
  if (!nodes.length) return ["暂无节点"]
  const counts = { "维护中": 0, "离线": 0, "未接入": 0 }
  for (const node of nodes) {
    if (isInMaintenance(node, nowSec)) counts["维护中"]++
    else if (!node.online) counts[deployed(node) ? "离线" : "未接入"]++
  }
  const tags = Object.entries(counts).flatMap(([label, count]) => count ? [`${count} ${label}`] : [])
  return tags.length ? tags : ["全部在线"]
}

const ZH_REGIONS: Record<string, string> = {
  HK: "香港", TW: "台湾", MO: "澳门", CN: "中国", JP: "日本", SG: "新加坡", KR: "韩国",
  US: "美国", GB: "英国", UK: "英国", DE: "德国", NL: "荷兰", FR: "法国", CA: "加拿大",
  AU: "澳大利亚", RU: "俄罗斯", IN: "印度", MY: "马来西亚", TH: "泰国", VN: "越南",
  PH: "菲律宾", ID: "印度尼西亚", TR: "土耳其", CH: "瑞士", SE: "瑞典", FI: "芬兰",
  NO: "挪威", LU: "卢森堡", IE: "爱尔兰", PL: "波兰", IT: "意大利", ES: "西班牙",
  BR: "巴西", AE: "阿联酋", ZA: "南非",
}

const regionNames = cachedIntl(lang => new Intl.DisplayNames([lang], { type: "region" }))

export function normalizeRegionCode(code?: string | null): string {
  const up = (code ?? "").trim().toUpperCase()
  return up === "UK" ? "GB" : up
}

export function countryDisplayName(code?: string | null, lang = "zh-CN"): string {
  const iso = normalizeRegionCode(code)
  if (!iso) return lang.startsWith("en") ? "Other" : lang.startsWith("ja") ? "その他" : "未知地区"
  if (lang.startsWith("zh") && ZH_REGIONS[iso]) return ZH_REGIONS[iso]
  if (/^[A-Z]{2}$/.test(iso)) {
    try {
      const name = regionNames(lang)?.of(iso)
      if (name && name !== iso) return name
    } catch {
      // Some runtimes reject unrecognized regions.
    }
  }
  return lang.startsWith("zh") ? (ZH_REGIONS[iso] ?? iso) : iso
}

export const sinceSeen = (node: { last_seen: number; last_seen_ago?: number | null }): number =>
  node.last_seen_ago !== undefined ? (node.last_seen_ago ?? 0) : node.last_seen ? Math.max(0, Date.now() / 1000 - node.last_seen) : 0
