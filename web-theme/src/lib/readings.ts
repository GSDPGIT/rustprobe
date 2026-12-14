import { useEffect, useState } from "preact/hooks"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"

const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB", "PB"] as const
const COMPACT_UNITS = ["B", "K", "M", "G", "T", "P"] as const
const DAY_SECS = 86_400
const DAY_MS = 86_400_000

const scaleIndex = (val: number, base = 1024) => Math.min(Math.floor(Math.log(val) / Math.log(base)), BYTE_UNITS.length - 1)

export const baseOf = (node: { traffic_base?: number }) => (node.traffic_base === 1000 ? 1000 : 1024)
export const FOREVER = "∞"

export function bytes(val: number, precision?: number, base = 1024): string {
  if (!val || val < 1 || !Number.isFinite(val)) return "0 B"
  const idx = scaleIndex(val, base)
  const scaled = val / base ** idx
  const decimals = idx === 0 ? 0 : (precision ?? (scaled >= 100 ? 0 : scaled >= 10 ? 1 : 2))
  return `${scaled.toFixed(decimals)} ${BYTE_UNITS[idx]}`
}

export function compactBytes(val: number, base = 1024): string {
  if (!val || val < 1 || !Number.isFinite(val)) return "0B"
  const idx = scaleIndex(val, base)
  const scaled = val / base ** idx
  return `${scaled.toFixed(idx === 0 ? 0 : scaled >= 100 ? 0 : 1)}${COMPACT_UNITS[idx]}`
}

export function pair(used: number, total: number, base = 1024): string {
  if (used > 0 && total > 0) {
    const idx = scaleIndex(total, base)
    if (scaleIndex(used, base) === idx) {
      const dec = idx === 0 ? 0 : 2
      const div = base ** idx
      return `${(used / div).toFixed(dec)} / ${(total / div).toFixed(dec)} ${BYTE_UNITS[idx]}`
    }
  }
  return `${bytes(used, undefined, base)} / ${bytes(total, undefined, base)}`
}

export const rate = (val: number): string => `${bytes(val, 1)}/s`
export const compactRate = (val: number): string => `${compactBytes(val)}/s`
export const percent = (part: number, whole: number): number => (whole > 0 ? (part / whole) * 100 : 0)

export function monthUsage(node: Pick<Node, "month_used" | "month_rx" | "month_tx" | "traffic_mode">): number {
  if (typeof node.month_used === "number") return node.month_used
  const mode = node.traffic_mode
  if (mode === "up") return node.month_tx
  if (mode === "down") return node.month_rx
  if (mode === "max") return Math.max(node.month_rx, node.month_tx)
  return node.month_rx + node.month_tx
}

export function uptime(secs: number): string {
  if (!secs || secs < 1) return "—"
  const days = Math.floor(secs / DAY_SECS)
  const hrs = Math.floor((secs % DAY_SECS) / 3600)
  const mins = Math.floor((secs % 3600) / 60)
  if (days > 0) return `${days} 天 ${hrs} 时`
  if (hrs > 0) return `${hrs} 时 ${mins} 分`
  return `${Math.max(1, mins)} 分`
}

export function shortUptime(secs: number): string {
  if (!secs || secs < 1) return "—"
  const days = Math.floor(secs / DAY_SECS)
  const hrs = Math.floor((secs % DAY_SECS) / 3600)
  const mins = Math.floor((secs % 3600) / 60)
  if (days > 0) return `${days}天`
  if (hrs > 0) return `${hrs}时`
  return `${Math.max(1, mins)}分`
}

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

const currencyFmtCache = new Map<string, Intl.NumberFormat>()

export function money(amount: number, code: string): string {
  try {
    let fmt = currencyFmtCache.get(code)
    if (!fmt) {
      fmt = new Intl.NumberFormat("zh-CN", { style: "currency", currency: code, maximumFractionDigits: 2 })
      currencyFmtCache.set(code, fmt)
    }
    return fmt.format(amount)
  } catch {
    return `${code} ${amount.toFixed(2)}`.trim()
  }
}

const SYMBOLS: Record<string, string> = {
  CNY: "¥", USD: "$", EUR: "€", GBP: "£", HKD: "HK$", JPY: "JP¥",
  KRW: "₩", AUD: "A$", CAD: "C$", SGD: "S$", TWD: "NT$",
}

export function shortMoney(amount: number, currency: string): string {
  const code = (currency || "CNY").toUpperCase()
  const symbol = SYMBOLS[code]
  const mag = Math.abs(amount)
  const maxFrac = code === "JPY" || code === "KRW" || mag >= 1000 ? 0 : mag >= 100 ? 1 : 2
  const text = amount.toLocaleString("en-US", { minimumFractionDigits: 0, maximumFractionDigits: maxFrac })
  return symbol ? `${symbol}${text}` : `${code} ${text}`
}

export const FX_TO_CNY: Record<string, number> = {
  CNY: 1, RMB: 1, USD: 7.24, EUR: 7.86, GBP: 9.18, HKD: 0.93, JPY: 0.048,
  KRW: 0.0052, AUD: 4.72, CAD: 5.25, SGD: 5.38, TWD: 0.225, CHF: 8.15, RUB: 0.078, MYR: 1.62,
}

export type RatesMeta = { updatedAt: number; source: "live" | "fallback"; rates: Record<string, number> }

let currentRates: RatesMeta = { updatedAt: 0, source: "fallback", rates: { ...FX_TO_CNY } }
const listeners = new Set<() => void>()

export const getRatesMeta = (): RatesMeta => currentRates

export function subscribeRates(cb: () => void): () => void {
  listeners.add(cb)
  return () => listeners.delete(cb)
}

export function useLiveRates(): RatesMeta {
  const [snap, setSnap] = useState<RatesMeta>(() => currentRates)
  useEffect(() => {
    setSnap(currentRates)
    return subscribeRates(() => setSnap(currentRates))
  }, [])
  return snap
}

export function applyRatesPayload(raw: unknown): RatesMeta {
  if (!raw || typeof raw !== "object") return currentRates
  const body = raw as Record<string, unknown>
  const table = (body.rates && typeof body.rates === "object" ? body.rates : body) as Record<string, unknown>
  const baseCode = typeof body.base === "string" ? body.base.toUpperCase() : ""

  const parsed: Record<string, number> = {}
  for (const [k, v] of Object.entries(table)) {
    const iso = k.toUpperCase()
    const num = typeof v === "number" ? v : typeof v === "string" ? Number(v) : NaN
    if (/^[A-Z]{3}$/.test(iso) && Number.isFinite(num) && num > 0) parsed[iso] = num
  }
  if (!Object.keys(parsed).length) return currentRates

  const next: Record<string, number> = { ...FX_TO_CNY, CNY: 1, RMB: 1 }
  if (baseCode === "USD" && parsed.CNY > 1) {
    next.USD = parsed.CNY
    for (const [iso, perUsd] of Object.entries(parsed)) {
      if (iso !== "CNY" && iso !== "RMB") next[iso] = parsed.CNY / perUsd
    }
  } else if (baseCode === "CNY" && parsed.USD < 1) {
    for (const [iso, perCny] of Object.entries(parsed)) {
      if (iso !== "CNY" && iso !== "RMB") next[iso] = 1 / perCny
    }
  } else {
    Object.assign(next, parsed, { CNY: 1, RMB: 1 })
  }
  Object.assign(FX_TO_CNY, next)

  const tsRaw = typeof body.updated_at === "number" ? body.updated_at : typeof body.updatedAt === "number" ? body.updatedAt : Date.now()
  const updatedAt = tsRaw > 0 && tsRaw < 1e12 ? tsRaw * 1000 : tsRaw
  currentRates = { updatedAt, source: body.source === "fallback" ? "fallback" : "live", rates: { ...FX_TO_CNY } }
  listeners.forEach((fn) => fn())
  return currentRates
}

export async function fetchLiveRates(): Promise<RatesMeta> {
  try {
    const resp = await fetch("/api/rates", { signal: AbortSignal.timeout(10_000) })
    return resp.ok ? applyRatesPayload(await resp.json().catch(() => null)) : currentRates
  } catch {
    return currentRates
  }
}

export function convertCurrency(amount: number, from: string, to: string): number {
  if (!Number.isFinite(amount) || amount === 0) return 0
  const src = (from || "CNY").toUpperCase()
  const dst = (to || "CNY").toUpperCase()
  if (src === dst) return amount
  const rFrom = FX_TO_CNY[src]
  const rTo = FX_TO_CNY[dst]
  return rFrom && rTo ? (amount * rFrom) / rTo : amount
}

const CYCLE_LEN: Record<string, number> = { monthly: 1, quarterly: 3, semiannual: 6, yearly: 12, biennial: 24, triennial: 36 }
const CYCLE_FULL_ZH: Record<number, string> = { 1: "月付", 3: "季付", 6: "半年付", 12: "年付" }
const CYCLE_TINY_ZH: Record<number, string> = { 1: "月", 3: "季", 6: "半年", 12: "年" }

export function cycleMonths(plan: string): number | null {
  if (!plan || plan === "once") return null
  const len = CYCLE_LEN[plan] ?? Number(/^(\d+)m$/.exec(plan)?.[1])
  return len > 0 ? len : null
}

export function cycleDays(plan: string): number | null {
  const m = cycleMonths(plan)
  if (!m) return null
  if (m === 1) return 30
  if (m === 3) return 91
  if (m === 6) return 182.5
  return m % 12 === 0 ? (m / 12) * 365 : m * 30.4375
}

export function cycle(plan: string): string {
  if (plan === "once") return "一次性"
  const m = cycleMonths(plan)
  return !m ? plan : (CYCLE_FULL_ZH[m] ?? (m % 12 ? `${m} 个月付` : `${m / 12} 年付`))
}

export function cycleShort(plan: string): string {
  if (plan === "once") return "买断"
  const m = cycleMonths(plan)
  return !m ? plan : (CYCLE_TINY_ZH[m] ?? (m % 12 ? `${m}月` : `${m / 12}年`))
}

export function remainingValue(
  node: Pick<Node, "price" | "currency" | "billing_cycle" | "expires_at" | "expires_in">,
  targetCurrency: TargetCurrency = "CNY",
): number | null {
  if (!node.price || node.price <= 0) return null
  const spanDays = cycleDays(node.billing_cycle)
  const left = expiresIn(node)
  if (!spanDays || left === null) return null
  return left <= 0 ? 0 : convertCurrency(node.price * (left / spanDays), node.currency, targetCurrency)
}

export function monthlyCost(
  node: Pick<Node, "price" | "currency" | "billing_cycle">,
  targetCurrency: TargetCurrency = "CNY",
): number {
  const m = node.price > 0 ? cycleMonths(node.billing_cycle) : null
  return m ? convertCurrency(node.price / m, node.currency, targetCurrency) : 0
}

export function fleetBilling(nodes: Node[], targetCurrency: TargetCurrency = "CNY") {
  let monthly = 0
  let remaining = 0
  let paidCount = 0
  let expiringSoon = 0
  for (const n of nodes) {
    if (n.price > 0) paidCount++
    monthly += monthlyCost(n, targetCurrency)
    const rem = remainingValue(n, targetCurrency)
    if (rem !== null) remaining += rem
    const left = expiresIn(n)
    if (left !== null && left <= 7) expiringSoon++
  }
  const annual = monthly * 12
  return { monthly, annual, daily: annual / 365, remaining, paidCount, expiringSoon }
}

export const osName = (raw: string): string =>
  raw ? raw.replace("GNU/Linux ", "").replace(/\s*\([^)]*\)\s*$/, "").trim() : ""

export function distroShort(raw: string): string {
  const clean = osName(raw)
  if (!clean) return ""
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
  let maint = 0
  let off = 0
  let pending = 0
  for (const n of nodes) {
    if (isInMaintenance(n, nowSec)) maint++
    else if (!n.online) deployed(n) ? off++ : pending++
  }
  const tags = [maint ? `${maint} 维护中` : "", off ? `${off} 离线` : "", pending ? `${pending} 未接入` : ""].filter(Boolean)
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

const intlRegionCache = new Map<string, Intl.DisplayNames | null>()

export function normalizeRegionCode(code?: string | null): string {
  const up = (code ?? "").trim().toUpperCase()
  return up === "UK" ? "GB" : up
}

export function countryDisplayName(code?: string | null, lang = "zh-CN"): string {
  const iso = normalizeRegionCode(code)
  if (!iso) return lang.startsWith("en") ? "Other" : lang.startsWith("ja") ? "その他" : "未知地区"
  if (lang.startsWith("zh") && ZH_REGIONS[iso]) return ZH_REGIONS[iso]
  if (/^[A-Z]{2}$/.test(iso)) {
    if (!intlRegionCache.has(lang)) {
      try {
        intlRegionCache.set(lang, typeof Intl?.DisplayNames === "function" ? new Intl.DisplayNames([lang], { type: "region" }) : null)
      } catch {
        intlRegionCache.set(lang, null)
      }
    }
    try {
      const name = intlRegionCache.get(lang)?.of(iso)
      if (name && name !== iso) return name
    } catch {
      // Fall back to static map or ISO code.
    }
  }
  return lang.startsWith("zh") ? (ZH_REGIONS[iso] ?? iso) : iso
}

export const sinceSeen = (node: { last_seen: number; last_seen_ago?: number | null }): number =>
  node.last_seen_ago !== undefined ? (node.last_seen_ago ?? 0) : node.last_seen ? Math.max(0, Date.now() / 1000 - node.last_seen) : 0
