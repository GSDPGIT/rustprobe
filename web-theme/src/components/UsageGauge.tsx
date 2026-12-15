import { type Node } from "@/lib/fleetClient"
import { drawing, Inline, Flow, Stack } from "@/components/Layout"
import type { ComponentChildren } from "preact"
import { useState } from "preact/hooks"
import type { SlaStyle } from "@/lib/appearanceSchema"
import { cn } from "@/lib/classNames"
import { slaDayIndex } from "@/lib/telemetryBars"

export type MeterTone = "cpu" | "mem" | "disk" | "traffic"
export interface MeterProps { label: string; badge?: string | null; pct: number | null; secondaryPct?: number | null; foot: string; empty?: string; tooltip?: string; tone?: MeterTone }
export interface UptimeBarsProps { bars?: number[] | null; sla?: number | null; online: boolean; spread?: boolean; styleVariant?: SlaStyle; slots?: number }

const DAYS = 30
const WIDE_W = 300
const NARROW_W = 135
const clamp = (n: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, n))

type Bucket = "empty" | "excellent" | "good" | "warn" | "bad"
const bucketOf = (v: number): Bucket => (v === 255 ? "empty" : v >= 99 ? "excellent" : v >= 95 ? "good" : v >= 80 ? "warn" : "bad")
const BG_MAP: Record<Bucket, string> = { empty: "bg-muted-foreground/20", excellent: "bg-online", good: "bg-online/70", warn: "bg-warn", bad: "bg-danger" }
const SVG_MAP: Record<Bucket, string> = { empty: "fill-muted-foreground/22", excellent: "fill-online", good: "fill-online/75", warn: "fill-warn", bad: "fill-danger" }
export const slaBarTone = (v: number) => BG_MAP[bucketOf(v)]

export function Meter({ label, badge, pct, secondaryPct, foot, empty = "—", tooltip, tone }: MeterProps) {
  const main = pct === null ? 0 : clamp(pct, 0, 100)
  const extra = pct !== null && secondaryPct ? clamp(secondaryPct, 0, 100 - main) : 0
  const fillCls = main >= 90 ? "bg-danger" : main >= 75 ? "bg-warn" : "bg-gradient-to-r from-brand to-[oklch(0.64_0.16_185)]"
  const numCls = pct === null ? "text-foreground" : pct >= 90 ? "text-danger" : pct >= 75 ? "text-warn" : "text-foreground"
  return (
    <Stack space={1.5} className="min-w-0" title={tooltip}>
      <Flow split gap={1.5} className="text-xs">
        <Inline shrinkable className="truncate text-muted-foreground">
          <span className="truncate font-medium text-foreground/85">{label}</span>
          {badge && <span className="tnum shrink-0 rounded bg-warn/15 px-1 py-px text-[10px] font-medium text-warn">{badge}</span>}
        </Inline>
        <span className={cn("tnum shrink-0 font-medium", numCls)}>{pct === null ? empty : `${pct.toFixed(pct >= 100 ? 0 : 1)}%`}</span>
      </Flow>
      <div data-tone={tone} className="meter-track relative h-1.5 w-full overflow-hidden rounded-full bg-bar-track">
        {extra > 0 && <div data-tone={tone} className="meter-sec absolute inset-0 origin-left rounded-full bg-brand/28 dark:bg-brand/35 transition-transform duration-300 ease-out will-change-transform" style={{ transform: `scaleX(${(main + extra) / 100})` }} />}
        <div data-tone={tone} className={cn("meter-fill relative h-full w-full origin-left rounded-full transition-transform duration-300 ease-out will-change-transform", fillCls)} style={{ transform: `scaleX(${main / 100})` }} />
      </div>
      <div className="tnum truncate text-[11px] text-muted-foreground">{foot}</div>
    </Stack>
  )
}

function summaryPalette(sla?: number | null, up = true) {
  if (sla == null) return { text: "text-muted-foreground", dot: up ? "bg-online" : "bg-danger", bar: "bg-muted-foreground/30", badge: "bg-muted text-muted-foreground ring-border" }
  if (sla >= 99) return { text: "text-online", dot: "bg-online", bar: "bg-gradient-to-r from-online/85 to-online", badge: "bg-online/10 text-online ring-online/25" }
  if (sla >= 95) return { text: "text-warn", dot: "bg-warn", bar: "bg-warn", badge: "bg-warn/12 text-warn ring-warn/30" }
  return { text: "text-danger", dot: "bg-danger", bar: "bg-danger", badge: "bg-danger/10 text-danger ring-danger/25" }
}

interface SlotPoint { val: number; ago: number }
function pickSlots(src: number[], req: number): SlotPoint[] {
  const n = clamp(Math.round(Number.isFinite(req) ? req : DAYS), 7, 60)
  return Array.from({ length: n }, (_, i) => {
    const idx = slaDayIndex(DAYS, n, i)
    return { val: src[idx], ago: DAYS - 1 - idx }
  })
}

const StripFrame = (p: { cls: string; tip: string; hover: SlotPoint | null; hoverIdx: number | null; total: number; onLeave: () => void; head?: ComponentChildren; children: ComponentChildren }) => (
  <div className={cn("relative", p.cls)} title={p.tip} onPointerLeave={p.onLeave}>
    {p.hover && p.hoverIdx !== null && (
      <div className={cn("pointer-events-none absolute bottom-full z-20 mb-1.5 whitespace-nowrap rounded-lg border border-border/80 bg-popover px-2.5 py-1 text-[10.5px] shadow-lg backdrop-blur-xs", p.hoverIdx < p.total * 0.28 ? "left-0" : p.hoverIdx > p.total * 0.72 ? "right-0" : "left-1/2 -translate-x-1/2")}>
        <Flow className="tnum">
          <span className="text-muted-foreground">{p.hover.ago <= 0 ? "今天" : p.hover.ago === 1 ? "昨天" : `${p.hover.ago} 天前`}</span>
          <span className={cn("font-semibold", p.hover.val === 255 ? "text-muted-foreground" : p.hover.val >= 99 ? "text-online" : p.hover.val >= 80 ? "text-warn" : "text-danger")}>{p.hover.val === 255 ? "未接入记录" : `${p.hover.val}% 在线`}</span>
        </Flow>
      </div>
    )}
    {p.head}
    {p.children}
  </div>
)

export const nodeUptime = ({ uptime_bars, sla_30d, online }: Node) =>
  <UptimeBars bars={uptime_bars} sla={sla_30d} online={online} />

export function UptimeBars({ bars, sla, online, spread = false, styleVariant, slots = DAYS }: UptimeBarsProps) {
  const [hoverIdx, setHoverIdx] = useState<number | null>(null)
  const mode: SlaStyle = styleVariant ?? (spread ? "probe_match" : "classic")
  const pal = summaryPalette(sla, online)
  const pctLbl = sla != null ? `${sla.toFixed(2)}%` : "—"
  const tip = sla != null ? `近 30 天在线率 ${sla.toFixed(2)}%` : "近 30 天可用性状态"

  if (mode === "pill_bar") {
    const ratio = sla != null ? clamp(sla, 0, 100) : online ? 100 : 0
    return (
      <Flow className="tnum w-full text-[10.5px]" title={tip}>
        <Flow fixed gap={1.5}><span className={cn("size-1.5 shrink-0 rounded-full", pal.dot)} /><span className="font-medium text-muted-foreground">30d SLA</span></Flow>
        <div className="relative h-1.5 flex-1 overflow-hidden rounded-full bg-bar-track"><div className={cn("h-full w-full origin-left rounded-full transition-transform duration-300 ease-out will-change-transform", pal.bar)} style={{ transform: `scaleX(${ratio / 100})` }} /></div>
        <span className={cn("shrink-0 font-semibold", pal.text)}>{pctLbl}</span>
      </Flow>
    )
  }
  if (mode === "badge_only") {
    return (
      <Flow split className="tnum w-full text-[11px]" title={tip}>
        <span className="inline-flex items-center gap-1.5 text-muted-foreground"><span className={cn("size-1.5 shrink-0 rounded-full", pal.dot)} /><span>近 30 天在线率</span></span>
        <span className={cn("inline-flex h-5 items-center rounded-full px-2 text-[10.5px] leading-none font-semibold ring-1 ring-inset", pal.badge)}>{pctLbl}</span>
      </Flow>
    )
  }
  const raw30 = bars && bars.length === DAYS ? bars : Array.from({ length: DAYS }, (_, i) => (i === DAYS - 1 ? (online ? 100 : 0) : 255))
  const list = pickSlots(raw30, slots)
  const count = list.length
  const classic = mode === "classic"
  const probe = mode === "probe_match"
  const width = classic ? NARROW_W : WIDE_W
  const step = width / count
  const height = classic ? 12 : probe ? 16 : clamp(step, 5, 12)
  const gap = step * (classic ? 0.32 : 0.3)
  const side = Math.min(step * 0.78, height * 0.82)
  const radius = Math.min(step * 0.32, height * 0.34)
  const title = `${Math.min(DAYS, count)} 天${mode === "heatmap" ? "热力格" : "在线率"}`
  const cls = classic
    ? spread ? "flex w-full items-center justify-between gap-2" : "inline-flex items-center gap-1.5"
    : probe ? "w-full space-y-1" : "w-full space-y-1.5"
  const head = !classic && <Flow split className="tnum text-[10.5px]">
    <Flow shrinkable gap={1.5}>
      <span className={cn("size-1.5 shrink-0 rounded-full", pal.dot)} />
      <span className="truncate font-medium text-foreground/90">{title}</span>
    </Flow>
    <span className={cn("shrink-0 font-semibold", pal.text)}>{pctLbl}</span>
  </Flow>
  const marks = list.map(({ val }, i) => {
    const empty = val === 255, active = hoverIdx === i
    const muted = classic ? "opacity-75" : mode === "heatmap" ? "opacity-60" : "opacity-65"
    const tone = active ? "opacity-100" : empty ? muted : probe ? "opacity-88" : "opacity-90"
    const className = cn("transition-opacity duration-100", SVG_MAP[bucketOf(val)], tone)
    const x = i * step
    const bar = classic ? height : height * (empty ? 0.36 : val === 0 ? 1 : 0.56 + 0.44 * (clamp(val, 0, 100) / 100))
    const corner = classic ? count >= 45 ? 0.45 : 0.9 : count >= 45 ? 0.85 : 1.3
    return <g key={i} onPointerEnter={() => setHoverIdx(i)}>
      <rect x={x} y={0} width={step} height={height} fill="transparent" />
      {mode === "dots"
        ? <circle cx={x + step / 2} cy={height / 2} r={active ? radius * 1.2 : empty ? radius * 0.8 : radius} className={className} />
        : mode === "heatmap"
          ? <rect x={x + (step - side) / 2} y={(height - side) / 2} width={side} height={side} rx={Math.max(0.8, side * 0.24)} className={className} />
          : <rect x={x + gap / 2} y={height - bar} width={step - gap} height={bar} rx={corner} className={className} />}
    </g>
  })
  const className = classic
    ? cn("block h-[12px] shrink-0", spread ? "w-[126px]" : "w-[114px]")
    : probe ? "block h-[16px] w-full" : "block w-full"
  const hover = hoverIdx !== null && hoverIdx < count ? list[hoverIdx] : null
  return <StripFrame {...{ cls, tip, hover, hoverIdx, head }} total={count} onLeave={() => setHoverIdx(null)}>
    {drawing(width, height, {
      className, role: "img", "aria-label": tip, "shape-rendering": "geometricPrecision",
      preserveAspectRatio: classic || probe ? "none" : undefined,
      style: classic || probe ? undefined : { aspectRatio: `${width} / ${height}` },
    }, marks)}
    {classic && <span className={cn("tnum shrink-0 text-[11px] leading-none font-medium", pal.text)}>{pctLbl}</span>}
  </StripFrame>
}
