import { memo } from "react"
import { Badge } from "@/components/ui/StatusTag"

const FLAG_MODULES = import.meta.glob<string>("../../node_modules/country-flag-icons/3x2/*.svg", {
  eager: true,
  import: "default",
  query: "?url",
})

const FLAG_MAP = new Map<string, string>()
for (const [assetPath, assetUrl] of Object.entries(FLAG_MODULES)) {
  const iso = /\/([A-Z]{2})\.svg$/i.exec(assetPath)?.[1]?.toUpperCase()
  if (iso) FLAG_MAP.set(iso, assetUrl)
}

let displayRegions: Intl.DisplayNames | null = null
try {
  displayRegions = new Intl.DisplayNames(["zh-CN"], { type: "region" })
} catch {}

export const ALL_COUNTRY_CODES = [...FLAG_MAP.keys()].sort()

export function flagUrl(code: string): string | undefined {
  return code ? FLAG_MAP.get(code.trim().toUpperCase()) : undefined
}

export function regionName(code: string): string {
  const iso = code.trim().toUpperCase()
  if (!/^[A-Z]{2}$/.test(iso)) return iso
  try {
    return displayRegions?.of(iso) || iso
  } catch {
    return iso
  }
}

export const CountryFlag = memo(function CountryFlag({
  code,
  className = "h-3 w-4.5",
}: {
  code: string
  className?: string
}) {
  const src = flagUrl(code)
  if (!src) return null
  return (
    <img
      src={src}
      alt=""
      aria-hidden
      loading="lazy"
      decoding="async"
      className={`inline-block shrink-0 rounded-[2px] object-cover ring-1 ring-black/10 dark:ring-white/15 ${className}`}
    />
  )
})

export const CountryBadge = memo(function CountryBadge({
  code,
  pinned = false,
  compact = false,
}: {
  code: string
  pinned?: boolean
  compact?: boolean
}) {
  const iso = code.trim().toUpperCase()
  if (!iso) return null
  const label = regionName(iso)
  const tip = pinned ? `${label}（手动指定）` : label

  if (compact) {
    return (
      <span title={tip} className="tnum inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
        <CountryFlag code={iso} className="h-2.5 w-[15px]" />
        <span>{iso}</span>
      </span>
    )
  }
  return (
    <Badge variant="outline" title={tip} className="tnum gap-1.5 px-1.5 py-0.5 align-middle font-normal text-muted-foreground">
      <CountryFlag code={iso} className="h-3 w-[18px]" />
      <span>{iso}</span>
    </Badge>
  )
})
