const UNITS = ["B", "KB", "MB", "GB", "TB", "PB"]
export const FOREVER = "∞"

const scaleIndex = (amount: number, base: number) =>
  Math.min(Math.floor(Math.log(amount) / Math.log(base)), UNITS.length - 1)

export function bytes(amount: number, decimals?: number, base = 1024, compact = false): string {
  if (!amount || amount < 1) return compact ? "0B" : "0 B"
  const index = scaleIndex(amount, base)
  const scaled = amount / base ** index
  const auto = scaled >= 100 ? 0 : compact || scaled >= 10 ? 1 : 2
  const number = scaled.toFixed(index === 0 ? 0 : decimals ?? auto)
  return compact ? number + UNITS[index][0] : `${number} ${UNITS[index]}`
}

export function duration(seconds: number, style: "admin" | "full" | "short"): string {
  const admin = style === "admin"
  if (!seconds || (!admin && seconds < 1)) return "—"
  const days = Math.floor(seconds / 86_400)
  const hours = Math.floor((seconds % 86_400) / 3600)
  const minutes = Math.floor((seconds % 3600) / 60)
  const hourUnit = admin ? "小时" : "时"
  if (style === "short") {
    if (days) return `${days}天`
    return hours ? `${hours}时` : `${Math.max(1, minutes)}分`
  }
  if (days > 0) return `${days} 天 ${hours} ${hourUnit}`
  if (hours > 0) return `${hours} ${hourUnit} ${minutes} 分`
  return `${admin ? minutes : Math.max(1, minutes)} 分`
}

export function cachedIntl<T>(build: (code: string) => T) {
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

export function pair(used: number, total: number, base = 1024): string {
  if (used > 0 && total > 0) {
    const idx = scaleIndex(total, base)
    if (scaleIndex(used, base) === idx) {
      const dec = idx === 0 ? 0 : 2
      const div = base ** idx
      return `${(used / div).toFixed(dec)} / ${(total / div).toFixed(dec)} ${UNITS[idx]}`
    }
  }
  const label = (n: number) => bytes(Number.isFinite(n) ? n : 0, undefined, base)
  return `${label(used)} / ${label(total)}`
}
