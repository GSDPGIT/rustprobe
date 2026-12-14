import { memo } from "react"
import { displayNames } from "@/lib/displayUnits"
import { Badge } from "@/components/ui/StatusTag"

const FLAG_MODULES = import.meta.glob<string>("../../node_modules/country-flag-icons/3x2/*.svg", {
  eager: true,
  import: "default",
  query: "?url",
})

const region = displayNames("region")
const normalize = (code: string) => code.trim().toUpperCase()
const preferred = "CN HK TW MO JP SG KR US DE GB NL FR CA AU RU".split(" ")
const flags = new Map<string, string>()
for (const [file, url] of Object.entries(FLAG_MODULES)) {
  const iso = file.match(/\/([A-Z]{2})\.svg$/i)?.[1]
  if (iso) flags.set(normalize(iso), url)
}

export function regionName(code: string): string {
  const iso = normalize(code)
  return /^[A-Z]{2}$/.test(iso) ? region(iso) || iso : iso
}

const ordered = [...new Set([...preferred.filter(code => flags.has(code)), ...[...flags.keys()].sort()])]
let index: { code: string; key: string; label: string }[] | undefined

export function matchIso(needle: string) {
  if (!needle) return ordered
  index ??= ordered.map(code => ({ code, key: code.toLowerCase(), label: regionName(code).toLowerCase() }))
  return index.filter(row => row.key.includes(needle) || row.label.includes(needle)).map(row => row.code)
}

type FlagProps = { code: string; className?: string }
type BadgeProps = { code: string; pinned?: boolean; compact?: boolean }

export const CountryFlag = memo(function CountryFlag({ code, className = "h-3 w-4.5" }: FlagProps) {
  const src = flags.get(normalize(code))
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

export const CountryBadge = memo(function CountryBadge({ code, compact, pinned }: BadgeProps) {
  const iso = normalize(code)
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
