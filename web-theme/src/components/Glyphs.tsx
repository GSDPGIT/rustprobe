import type { CSSProperties, JSX } from "preact"
import { cn } from "@/lib/classNames"
import { lookupDistroGlyph } from "@/lib/distroGlyphs"
import { osName } from "@/lib/readings"

export type GlyphProps = JSX.SVGAttributes<SVGSVGElement> & { className?: string }

type ShapeSpec =
  | ["p", string]
  | ["c", number, number, number, boolean?]
  | ["r", number, number, number, number, number]

const GLYPH_SPEC = {
  sun: [["c", 12, 12, 4], ["p", "M12 2.5v2M12 19.5v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2.5 12h2M19.5 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41"]],
  moon: [["p", "M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z"]],
  system: [["r", 3, 4, 18, 12, 2], ["p", "M8 20h8M12 16v4"]],
  palette: [["p", "M12 2.75a9.25 9.25 0 1 0 0 18.5h1.1a2.15 2.15 0 0 0 1.6-3.6l-.3-.32a2.15 2.15 0 0 1 1.56-3.63h2.14A3.15 3.15 0 0 0 21.25 10.6C21.25 6.18 17.07 2.75 12 2.75Z"], ["c", 7.5, 10.5, 1, true], ["c", 10.5, 7.2, 1, true], ["c", 14.5, 7.5, 1, true], ["c", 16.8, 10.8, 1, true]],
  grid: [["r", 3, 3, 7.5, 7.5, 1.8], ["r", 13.5, 3, 7.5, 7.5, 1.8], ["r", 3, 13.5, 7.5, 7.5, 1.8], ["r", 13.5, 13.5, 7.5, 7.5, 1.8]],
  rows: [["r", 3, 4, 18, 4, 1.2], ["r", 3, 10, 18, 4, 1.2], ["r", 3, 16, 18, 4, 1.2]],
  table: [["r", 3, 4, 18, 16, 2], ["p", "M3 9.5h18M3 14.5h18M9 9.5V20"]],
  matrix: [["c", 6.5, 6.5, 2], ["c", 12, 6.5, 2], ["c", 17.5, 6.5, 2], ["c", 6.5, 12, 2], ["c", 12, 12, 2], ["c", 17.5, 12, 2], ["c", 6.5, 17.5, 2], ["c", 12, 17.5, 2], ["c", 17.5, 17.5, 2]],
  search: [["c", 11, 11, 7], ["p", "m20 20-3.8-3.8"]],
  x: [["p", "M18 6 6 18M6 6l12 12"]],
  arrowDown: [["p", "M12 4v16m0 0-5.5-5.5M12 20l5.5-5.5"]],
  arrowUp: [["p", "M12 20V4m0 0-5.5 5.5M12 4l5.5 5.5"]],
  sort: [["p", "m7 15 5 5 5-5M7 9l5-5 5 5"]],
  arrowLeft: [["p", "M19 12H5m0 0 6-6m-6 6 6 6"]],
  chevronRight: [["p", "m9 6 6 6-6 6"]],
  chevronDown: [["p", "m6 9 6 6 6-6"]],
  server: [["r", 3, 3.5, 18, 7, 2], ["r", 3, 13.5, 18, 7, 2], ["p", "M7 7h.01M7 17h.01"]],
  serverOff: [["p", "M7 3.5h12a2 2 0 0 1 2 2v3a2 2 0 0 1-1.2 1.84M3 6.5v2a2 2 0 0 0 2 2h5.5M3 15.5a2 2 0 0 1 2-2h8.5M21 18.5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-3M3 3l18 18"]],
  activity: [["p", "M3 12h3.5l2.5-7 4 14 2.5-7H21"]],
  gauge: [["p", "M12 14 15.5 9.5M4.5 18a9 9 0 1 1 15 0"], ["c", 12, 14, 1.5]],
  cpu: [["r", 5, 5, 14, 14, 2], ["r", 9, 9, 6, 6, 1], ["p", "M9 2v3M15 2v3M9 19v3M15 19v3M2 9h3M2 15h3M19 9h3M19 15h3"]],
  hardDrive: [["p", "M3.5 13h17M5.5 5h13l2 8v5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2v-5l2-8Z"], ["p", "M7.5 16.5h.01M11 16.5h.01"]],
  wallet: [["r", 3, 5, 18, 14, 2.5], ["p", "M16 12h5M3 9.5h18"]],
  thermometer: [["p", "M14 14.76V4.5a2 2 0 1 0-4 0v10.26a4 4 0 1 0 4 0Z"]],
  lock: [["r", 4.5, 10.5, 15, 10, 2], ["p", "M8 10.5V7a4 4 0 0 1 8 0v3.5"]],
  megaphone: [["p", "m3 11 15-5v12L3 13v-2Zm4.5 2.5L9 19"]],
  settings: [["p", "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76Z"]],
  refresh: [["p", "M21 12a9 9 0 1 1-2.64-6.36L21 8.5M21 3.5v5h-5"]],
  globe: [["c", 12, 12, 9], ["p", "M3.6 9h16.8M3.6 15h16.8M12 3a14.5 14.5 0 0 0 0 18M12 3a14.5 14.5 0 0 1 0 18"]],
  share: [["r", 3, 4, 18, 16, 2.5], ["p", "M7.5 9.5h5M7.5 14h3.5M15.5 14.5l2-2-2-2"]],
  copy: [["r", 9, 9, 11, 11, 2], ["p", "M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"]],
  check: [["p", "m5 12.5 4.5 4.5L19 7.5"]],
  download: [["p", "M12 3v12m0 0-4.5-4.5M12 15l4.5-4.5M4 19.5h16"]],
  container: [["p", "M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"], ["p", "m3.3 7 8.7 5 8.7-5M12 22V12"]],
  gpu: [["r", 2.5, 6, 19, 11, 2], ["c", 8.5, 11.5, 2.5], ["c", 15.5, 11.5, 2.5], ["p", "M6 17v2.5M10 17v2.5M18 6V3.5"]],
  route: [["c", 6, 18, 2.5], ["c", 18, 6, 2.5], ["p", "M8.5 18h4a3.5 3.5 0 0 0 0-7h-1a3.5 3.5 0 0 1 0-7h4"]],
  sparkles: [["p", "m12 3 1.9 4.6L18.5 9.5l-4.6 1.9L12 16l-1.9-4.6L5.5 9.5l4.6-1.9L12 3Z"], ["p", "m18.5 15 1 2.2 2.2 1-2.2 1-1 2.2-1-2.2-2.2-1 2.2-1 1-2.2Z"]],
  shield: [["p", "M12 2.5 4.5 5.8v5.5c0 5 3.2 8.7 7.5 10.2 4.3-1.5 7.5-5.2 7.5-10.2V5.8L12 2.5Z"], ["p", "m9 12 2.2 2.2L15.5 10"]],
  rss: [["p", "M4 11a9 9 0 0 1 9 9"], ["p", "M4 4a16 16 0 0 1 16 16"], ["c", 5.5, 18.5, 1.5, true]],
  bell: [["p", "M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"], ["p", "M10.3 21a1.94 1.94 0 0 0 3.4 0"]],
  alert: [["p", "M10.3 3.9 2.6 17.2A2 2 0 0 0 4.3 20h15.4a2 2 0 0 0 1.7-2.8L13.7 3.9a2 2 0 0 0-3.4 0Z"], ["p", "M12 9v4M12 16.5h.01"]],
} as const satisfies Record<string, readonly ShapeSpec[]>

type GlyphName = keyof typeof GLYPH_SPEC

function makeGlyph(name: GlyphName) {
  const shapes = GLYPH_SPEC[name]
  return function Glyph({ className, ...rest }: GlyphProps) {
    return (
      <svg
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width={1.65}
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
        className={cn("size-4 shrink-0", className)}
        {...rest}
      >
        {shapes.map((s, idx) =>
          s[0] === "p" ? (
            <path key={idx} d={s[1]} />
          ) : s[0] === "c" ? (
            <circle key={idx} cx={s[1]} cy={s[2]} r={s[3]} fill={s[4] ? "currentColor" : undefined} stroke={s[4] ? "none" : undefined} />
          ) : (
            <rect key={idx} x={s[1]} y={s[2]} width={s[3]} height={s[4]} rx={s[5]} />
          ),
        )}
      </svg>
    )
  }
}

export const IconSun = makeGlyph("sun")
export const IconMoon = makeGlyph("moon")
export const IconSystem = makeGlyph("system")
export const IconPalette = makeGlyph("palette")
export const IconGrid = makeGlyph("grid")
export const IconRows = makeGlyph("rows")
export const IconTable = makeGlyph("table")
export const IconMatrix = makeGlyph("matrix")
export const IconSearch = makeGlyph("search")
export const IconX = makeGlyph("x")
export const IconArrowDown = makeGlyph("arrowDown")
export const IconArrowUp = makeGlyph("arrowUp")
export const IconSort = makeGlyph("sort")
export const IconArrowLeft = makeGlyph("arrowLeft")
export const IconChevronRight = makeGlyph("chevronRight")
export const IconChevronDown = makeGlyph("chevronDown")
export const IconServer = makeGlyph("server")
export const IconServerOff = makeGlyph("serverOff")
export const IconActivity = makeGlyph("activity")
export const IconGauge = makeGlyph("gauge")
export const IconCpu = makeGlyph("cpu")
export const IconHardDrive = makeGlyph("hardDrive")
export const IconWallet = makeGlyph("wallet")
export const IconThermometer = makeGlyph("thermometer")
export const IconLock = makeGlyph("lock")
export const IconMegaphone = makeGlyph("megaphone")
export const IconSettings = makeGlyph("settings")
export const IconRefresh = makeGlyph("refresh")
export const IconGlobe = makeGlyph("globe")
export const IconShare = makeGlyph("share")
export const IconCopy = makeGlyph("copy")
export const IconCheck = makeGlyph("check")
export const IconDownload = makeGlyph("download")
export const IconContainer = makeGlyph("container")
export const IconGpu = makeGlyph("gpu")
export const IconRoute = makeGlyph("route")
export const IconSparkles = makeGlyph("sparkles")
export const IconShield = makeGlyph("shield")
export const IconRss = makeGlyph("rss")
export const IconBell = makeGlyph("bell")
export const IconAlert = makeGlyph("alert")

export function OsIcon({ os, className }: { os: string; className?: string }) {
  if (!os) return null
  const glyph = lookupDistroGlyph(os)
  return (
    <svg
      viewBox="0 0 24 24"
      role="img"
      aria-label={osName(os)}
      style={{ "--os-brand": `#${glyph.hex}` } as CSSProperties}
      className={cn(
        "size-3.5 shrink-0 fill-(--os-brand) dark:fill-[color-mix(in_oklab,var(--os-brand)_68%,white)]",
        className,
      )}
    >
      <title>{osName(os)}</title>
      <path d={glyph.d} />
    </svg>
  )
}
