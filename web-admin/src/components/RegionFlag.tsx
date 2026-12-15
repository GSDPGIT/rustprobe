import { memo } from "react"
import { displayNames } from "@/lib/displayUnits"
import { badgeProps } from "@/components/ui/StatusTag"

declare const __FLAG_CATALOG__: { path: string; codes: string[] }
const { path, codes } = __FLAG_CATALOG__
const flags = new Set(codes)

const region = displayNames("region")
const normalize = (code: string) => code.trim().toUpperCase()
const preferred = "CN HK TW MO JP SG KR US DE GB NL FR CA AU RU".split(" ")
export function regionName(code: string): string {
  const iso = normalize(code)
  return /^[A-Z]{2}$/.test(iso) ? region(iso) || iso : iso
}

const ordered = [...new Set([...preferred.filter(code => flags.has(code)), ...codes])]
let index: { code: string; key: string; label: string }[] | undefined

export function matchIso(needle: string) {
  if (!needle) return ordered
  index ??= ordered.map(code => ({ code, key: code.toLowerCase(), label: regionName(code).toLowerCase() }))
  return index.filter(row => row.key.includes(needle) || row.label.includes(needle)).map(row => row.code)
}

type FlagProps = { code: string; className?: string }
type BadgeProps = { code: string; pinned?: boolean; compact?: boolean }

const flagAttrs = { alt: "", "aria-hidden": true, loading: "lazy", decoding: "async" } as const
const frame = "inline-block shrink-0 rounded-[2px] object-cover ring-1 ring-black/10 dark:ring-white/15"
function flag(iso: string, size: string) {
  if (!flags.has(iso)) return null
  return <img {...flagAttrs} src={`${path}${iso}.svg`} className={`${frame} ${size}`} />
}

export const CountryFlag = memo(({ code, className = "h-3 w-4.5" }: FlagProps) => flag(normalize(code), className))

const plain = { className: "tnum inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground" }
const outlined = badgeProps("outline", "tnum gap-1.5 px-1.5 py-0.5 align-middle font-normal text-muted-foreground")

export const CountryBadge = memo(function CountryBadge({ code, compact, pinned }: BadgeProps) {
  const iso = normalize(code)
  if (!iso) return null
  const label = regionName(iso)
  const tip = pinned ? `${label}（手动指定）` : label

  const image = flag(iso, compact ? "h-2.5 w-[15px]" : "h-3 w-[18px]")
  const attrs = compact ? plain : outlined
  return <span {...attrs} title={tip}>{image}<span>{iso}</span></span>
})
