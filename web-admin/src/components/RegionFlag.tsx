import { memo } from "react"
import { displayNames } from "@/lib/displayUnits"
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

const region = displayNames("region")
export const ALL_COUNTRY_CODES = [...FLAG_MAP.keys()].sort()

export function regionName(code: string): string {
  const iso = code.trim().toUpperCase()
  return /^[A-Z]{2}$/.test(iso) ? region(iso) || iso : iso
}

export const CountryFlag = memo(function CountryFlag({
  code,
  className = "h-3 w-4.5",
}: {
  code: string
  className?: string
}) {
  const src = FLAG_MAP.get(code.trim().toUpperCase())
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

  const content = (
    <>
      <CountryFlag code={iso} className={compact ? "h-2.5 w-[15px]" : "h-3 w-[18px]"} />
      <span>{iso}</span>
    </>
  )
  return compact ? (
    <span title={tip} className="tnum inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground">{content}</span>
  ) : (
    <Badge variant="outline" title={tip} className="tnum gap-1.5 px-1.5 py-0.5 align-middle font-normal text-muted-foreground">
      {content}
    </Badge>
  )
})
