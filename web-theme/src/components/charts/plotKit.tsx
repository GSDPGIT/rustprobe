import { Split, Stack } from "@/components/Layout"
import type { ComponentChildren, RefObject } from "preact"
import { useEffect, useMemo, useRef, useState } from "preact/hooks"
import { clampZoomRange, tickClock, timeTicks } from "@/lib/plotScales"

export const PLOT_PAD = { l: 62, r: 14, t: 12, b: 24 } as const
export const MIN_ZOOM_DRAG_PX = 12

export const PROBE_PALETTE = [
  "oklch(0.60 0.20 255)", "oklch(0.70 0.18 52)", "oklch(0.65 0.17 156)", "oklch(0.62 0.21 300)",
  "oklch(0.65 0.20 352)", "oklch(0.68 0.15 202)", "oklch(0.74 0.17 86)", "oklch(0.58 0.19 278)",
  "oklch(0.64 0.16 132)", "oklch(0.66 0.18 28)", "oklch(0.64 0.15 180)", "oklch(0.66 0.20 326)",
]

const CARRIER_PALETTES: readonly [RegExp, readonly string[]][] = [
  [/电信|telecom|\bct\b|cn2/i, ["oklch(0.60 0.20 255)", "oklch(0.66 0.16 218)", "oklch(0.56 0.19 276)", "oklch(0.68 0.14 198)"]],
  [/联通|unicom|\bcu\b|9929/i, ["oklch(0.70 0.18 52)", "oklch(0.65 0.19 28)", "oklch(0.75 0.16 84)", "oklch(0.64 0.20 352)"]],
  [/移动|mobile|\bcm\b|cmi/i, [
    "oklch(0.64 0.17 156)", "oklch(0.66 0.15 184)", "oklch(0.62 0.20 302)", "oklch(0.65 0.19 348)",
    "oklch(0.66 0.16 126)", "oklch(0.68 0.16 205)", "oklch(0.64 0.19 326)",
  ]],
]

export function probeColor(name: string, index: number, carrierOrdinal = index): string {
  const matched = CARRIER_PALETTES.find(([pattern]) => pattern.test(name))
  return matched ? matched[1][carrierOrdinal % matched[1].length] : PROBE_PALETTE[index % PROBE_PALETTE.length]
}

const FMT_BASE: Intl.DateTimeFormatOptions = { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false }
export const TIME_SHORT = new Intl.DateTimeFormat("zh-CN", FMT_BASE)
export const TIME_FULL = new Intl.DateTimeFormat("zh-CN", { ...FMT_BASE, second: "2-digit" })

export const formatMs = (v: number | null): string =>
  v === null || !Number.isFinite(v) ? "—" : v >= 100 ? `${Math.round(v)} ms` : `${v.toFixed(1)} ms`

export const formatRange = (lo: number, hi: number): string =>
  lo && hi && hi > lo ? `${TIME_SHORT.format(lo)} - ${TIME_SHORT.format(hi)}` : ""

export function useContainerWidth(fallback = 520) {
  const ref = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(fallback)
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const measure = () => { if (el.clientWidth > 40) setWidth(el.clientWidth) }
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  return [ref, width] as const
}

export function findNearest<T extends { ts: number }>(rows: T[], target: number): T | null {
  const count = rows.length
  if (!count) return null
  let lo = 0, hi = count - 1
  while (lo < hi) {
    const mid = (lo + hi) >>> 1
    if (rows[mid].ts < target) lo = mid + 1
    else hi = mid
  }
  const right = rows[lo], left = lo > 0 ? rows[lo - 1] : right
  const closest = Math.abs(right.ts - target) <= Math.abs(left.ts - target) ? right : left
  const tolerance = Math.max(rows[count - 1].ts - rows[0].ts, 60_000) * 0.08
  return Math.abs(closest.ts - target) <= tolerance ? closest : null
}

type XY = { x: number; y: number }
const xyStr = (p: XY) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`

function monotoneCurve(pts: XY[], smooth: boolean): string {
  const n = pts.length
  if (!n) return ""
  if (n === 1) return `M${xyStr(pts[0])}`
  if (!smooth || n === 2) return pts.reduce((acc, pt, idx) => `${acc}${idx ? "L" : "M"}${xyStr(pt)}`, "")

  const span = new Float64Array(n - 1), slope = new Float64Array(n - 1)
  for (let i = 0; i < n - 1; i++) {
    span[i] = pts[i + 1].x - pts[i].x
    slope[i] = span[i] > 1e-6 ? (pts[i + 1].y - pts[i].y) / span[i] : 0
  }
  const tang = new Float64Array(n)
  tang[0] = slope[0]
  tang[n - 1] = slope[n - 2]
  for (let i = 1; i < n - 1; i++) {
    if (slope[i - 1] * slope[i] > 0) {
      const w0 = 2 * span[i] + span[i - 1], w1 = span[i] + 2 * span[i - 1]
      tang[i] = (w0 + w1) / (w0 / slope[i - 1] + w1 / slope[i])
    }
  }
  for (let i = 0; i < n - 1; i++) {
    const s = slope[i]
    if (Math.abs(s) < 1e-9) { tang[i] = tang[i + 1] = 0; continue }
    const a = tang[i] / s, b = tang[i + 1] / s, normSq = a * a + b * b
    if (normSq > 9) {
      const scale = 3 / Math.sqrt(normSq)
      tang[i] = scale * a * s
      tang[i + 1] = scale * b * s
    }
  }
  let path = `M${xyStr(pts[0])}`
  for (let i = 0; i < n - 1; i++) {
    const step = span[i] / 3, a = pts[i], b = pts[i + 1]
    path += `C${(a.x + step).toFixed(1)},${(a.y + tang[i] * step).toFixed(1)} ${(b.x - step).toFixed(1)},${(b.y - tang[i + 1] * step).toFixed(1)} ${xyStr(b)}`
  }
  return path
}

export interface SeriesGeometry { line: string; area: string; dots: XY[] }

export function buildCurveAndArea<T extends { ts: number; gap?: boolean }>(
  rows: T[], xOf: (ts: number) => number, yOf: (row: T) => number | null,
  baseY: number, smooth = true, bridgeGaps = false,
): SeriesGeometry {
  let line = "", area = ""
  const dots: XY[] = []
  let segPts: XY[] = []
  const flush = () => {
    if (segPts.length === 1) dots.push(segPts[0])
    else if (segPts.length > 1) {
      const curve = monotoneCurve(segPts, smooth)
      line += curve
      area += `${curve}L${segPts[segPts.length - 1].x.toFixed(1)},${baseY.toFixed(1)}L${segPts[0].x.toFixed(1)},${baseY.toFixed(1)}Z`
    }
    segPts = []
  }
  for (const r of rows) {
    const y = r.gap ? null : yOf(r)
    if (y === null || !Number.isFinite(y)) { if (!bridgeGaps) flush(); continue }
    segPts.push({ x: xOf(r.ts), y })
  }
  flush()
  return { line, area, dots }
}

export function buildBand<T extends { ts: number; gap?: boolean }>(
  rows: T[], xOf: (ts: number) => number, rangeOf: (row: T) => [number, number] | null, bridgeGaps = false,
): string {
  let out = "", seg: { x: number; lo: number; hi: number }[] = []
  const flush = () => {
    if (seg.length >= 2) {
      const top = seg.map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(1)},${p.hi.toFixed(1)}`).join("")
      const bot = [...seg].reverse().map((p) => `L${p.x.toFixed(1)},${p.lo.toFixed(1)}`).join("")
      out += `${top}${bot}Z`
    }
    seg = []
  }
  for (const r of rows) {
    const pair = r.gap ? null : rangeOf(r)
    if (!pair || !Number.isFinite(pair[0]) || !Number.isFinite(pair[1])) { if (!bridgeGaps) flush(); continue }
    seg.push({ x: xOf(r.ts), lo: pair[0], hi: pair[1] })
  }
  flush()
  return out
}

export function svgXOf(ev: PointerEvent, svgWidth: number): number {
  const rect = (ev.currentTarget as SVGSVGElement).getBoundingClientRect()
  const mapped = ((ev.clientX - rect.left) * svgWidth) / Math.max(rect.width, 1)
  return Math.max(PLOT_PAD.l, Math.min(svgWidth - PLOT_PAD.r, mapped))
}

export const linearY = (value: number, top: number, baseY: number, plotH: number): number =>
  baseY - Math.max(0, Math.min(1, value / Math.max(top, 1e-9))) * plotH

export function logY(value: number, domain: [number, number], baseY: number, plotH: number): number {
  const lo = Math.log10(domain[0]), hi = Math.log10(domain[1])
  const clamped = Math.max(domain[0], Math.min(domain[1], value))
  return baseY - ((Math.log10(clamped) - lo) / Math.max(hi - lo, 1e-6)) * plotH
}

export const AreaGradient = ({ id, color, topOpacity = 0.24, baseY }: { id: string; color: string; topOpacity?: number; baseY: number }) => (
  <linearGradient id={id} x1="0" y1={PLOT_PAD.t} x2="0" y2={baseY} gradientUnits="userSpaceOnUse">
    <stop offset="0%" stop-color={color} stop-opacity={String(topOpacity)} />
    <stop offset="100%" stop-color={color} stop-opacity="0" />
  </linearGradient>
)

export function PlotAxes({ width, height, xTicks, fmtX, xOf, yTicks }: {
  width: number; height: number; xTicks: number[]; fmtX: (ms: number) => string; xOf: (ts: number) => number; yTicks: { y: number; label: string }[]
}) {
  return (
    <>
      {yTicks.map((tick, idx) => (
        <g key={idx}>
          <line x1={PLOT_PAD.l} x2={width - PLOT_PAD.r} y1={tick.y} y2={tick.y} stroke="var(--border)" stroke-dasharray={idx === 0 ? undefined : "3 3"} />
          <text x={PLOT_PAD.l - 8} y={tick.y + 3.5} text-anchor="end" className="tnum fill-muted-foreground text-[10px]">{tick.label}</text>
        </g>
      ))}
      {xTicks.map((ts) => {
        const x = xOf(ts)
        return x < PLOT_PAD.l + 18 || x > width - PLOT_PAD.r - 18 ? null : (
          <text key={ts} x={x} y={height - 5} text-anchor="middle" className="tnum fill-muted-foreground text-[10px]">{fmtX(ts)}</text>
        )
      })}
    </>
  )
}

export const PlotOverlays = ({ dragRect, syncX, baseY }: { dragRect?: { x: number; w: number } | null; syncX: number | null; baseY: number }) => (
  <>
    {dragRect && dragRect.w >= 2 && (
      <rect x={dragRect.x} y={PLOT_PAD.t} width={dragRect.w} height={baseY - PLOT_PAD.t} fill="var(--brand)" fill-opacity={0.16} stroke="var(--brand)" stroke-opacity={0.65} stroke-width={1} />
    )}
    {syncX !== null && (
      <line x1={syncX} x2={syncX} y1={PLOT_PAD.t} y2={baseY} stroke="var(--foreground)" stroke-opacity={0.35} stroke-width={1} stroke-dasharray="3 2" />
    )}
  </>
)

export interface TooltipEntry { color: string; label: string; val: string }

export function SyncChartCard({
  measureRef, title, readout, headerExtra, panelW, height, xTicks, fmtX, xOf, yTicks,
  syncX, dragRect, tooltip, activeTs, onPointerDown, onPointerMove, onPointerUp, onPointerLeave, onDblClick, children,
}: {
  measureRef?: RefObject<HTMLDivElement>; title: string; readout: string; headerExtra?: ComponentChildren
  panelW: number; height: number; xTicks: number[]; fmtX: (ms: number) => string; xOf: (ts: number) => number
  yTicks: { y: number; label: string }[]; syncX: number | null; dragRect?: { x: number; w: number } | null
  tooltip: TooltipEntry[] | null; activeTs?: number
  onPointerDown?: (e: PointerEvent) => void; onPointerMove: (e: PointerEvent) => void; onPointerUp?: (e: PointerEvent) => void
  onPointerLeave: () => void; onDblClick?: () => void; children: ComponentChildren
}) {
  const baseY = height - PLOT_PAD.b
  const flipLeft = syncX !== null && syncX > panelW * 0.56
  return (
    <div className="surface flex flex-col p-3.5">
      <Split align="start" className="mb-2">
        <div className="min-w-0">
          <h4 className="text-xs font-semibold text-foreground">{title}</h4>
          <p className="tnum truncate text-[11px] text-muted-foreground">{readout}</p>
        </div>
        {headerExtra}
      </Split>
      <div ref={measureRef} className="relative w-full select-none">
        {tooltip && syncX !== null && activeTs !== undefined && !dragRect && (
          <div style={flipLeft ? { left: `${PLOT_PAD.l + 8}px` } : { right: `${PLOT_PAD.r + 8}px` }}
            className="pointer-events-none absolute top-1.5 z-10 rounded-lg border bg-popover/95 px-2.5 py-1.5 text-[11px] shadow-md backdrop-blur-xs">
            <div className="tnum mb-1 font-medium text-muted-foreground">{TIME_SHORT.format(activeTs)}</div>
            <Stack space={0.5}>
              {tooltip.map((entry) => (
                <Split key={entry.label} gap={3} className="tnum">
                  <span className="inline-flex items-center gap-1.5 text-muted-foreground">
                    <span className="size-2 rounded-full" style={{ backgroundColor: entry.color }} />{entry.label}
                  </span>
                  <span className="font-semibold text-foreground">{entry.val}</span>
                </Split>
              ))}
            </Stack>
          </div>
        )}
        <svg viewBox={`0 0 ${panelW} ${height}`} style={{ height: `${height}px` }}
          className="block w-full cursor-crosshair touch-pan-y overflow-hidden"
          onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={onPointerUp}
          onPointerCancel={onPointerLeave} onPointerLeave={onPointerLeave} onDblClick={onDblClick}>
          <PlotAxes width={panelW} height={height} xTicks={xTicks} fmtX={fmtX} xOf={xOf} yTicks={yTicks} />
          {children}
          <PlotOverlays dragRect={dragRect} syncX={syncX} baseY={baseY} />
        </svg>
      </div>
    </div>
  )
}

export interface TimeWindow<T> {
  rows: T[]
  hours: number
  zoomRange: [number, number] | null
  setZoomRange: (range: [number, number] | null) => void
  syncTs: number | null
  setSyncTs: (ts: number | null) => void
}

// Each panel owns its geometry and drag state; only time is synchronized.
export function useTimePlot<T extends { ts: number }>(
  { rows, hours, zoomRange, setZoomRange, syncTs, setSyncTs }: TimeWindow<T>,
  width: number, height: number, { minWidth = 120, ticks = width < 480 ? 4 : 7, capture = false } = {},
) {
  const minTs = rows[0]?.ts ?? 0, maxTs = rows.at(-1)?.ts ?? 1, spanTs = Math.max(maxTs - minTs, 1)
  const plotW = Math.max(minWidth, width - PLOT_PAD.l - PLOT_PAD.r)
  const plotH = height - PLOT_PAD.t - PLOT_PAD.b, baseY = PLOT_PAD.t + plotH
  const xOf = (ts: number) => PLOT_PAD.l + ((ts - minTs) / spanTs) * plotW
  const tsOfX = (x: number) => minTs + Math.max(0, Math.min(1, (x - PLOT_PAD.l) / plotW)) * spanTs
  const effHours = zoomRange ? Math.max(0.25, (maxTs - minTs) / 3_600_000) : hours
  const xTicks = useMemo(() => timeTicks(minTs, maxTs, ticks), [minTs, maxTs, ticks])
  const fmtX = useMemo(() => tickClock(xTicks, effHours), [xTicks, effHours])
  const activePoint = useMemo(() => syncTs === null ? null : findNearest(rows, syncTs), [rows, syncTs])
  const syncX = activePoint ? xOf(activePoint.ts) : null
  const flipLeft = syncX !== null && syncX > width * 0.56

  const [activeKey, setActiveKey] = useState<string | null>(null)
  const [drag, setDrag] = useState<{ key: string | null; a: number; b: number } | null>(null)
  const reset = () => { setDrag(null); setSyncTs(null); setActiveKey(null) }
  const controls = (key: string | null = null) => ({
    dragRect: drag && drag.key === key ? { x: Math.min(drag.a, drag.b), w: Math.abs(drag.b - drag.a) } : null,
    handlers: {
      onPointerDown: (e: PointerEvent) => {
        if (e.button !== 0 || rows.length < 3) return
        if (capture) try { (e.currentTarget as Element).setPointerCapture(e.pointerId) } catch {}
        const x = svgXOf(e, width)
        setDrag({ key, a: x, b: x })
      },
      onPointerMove: (e: PointerEvent) => {
        const x = svgXOf(e, width)
        if (drag && drag.key === key) setDrag((prev) => prev ? { ...prev, b: x } : null)
        setSyncTs(findNearest(rows, tsOfX(x))?.ts ?? null)
        setActiveKey(key)
      },
      onPointerUp: (e: PointerEvent) => {
        if (capture) try { (e.currentTarget as Element).releasePointerCapture(e.pointerId) } catch {}
        if (drag && Math.abs(drag.b - drag.a) >= MIN_ZOOM_DRAG_PX) {
          const range = clampZoomRange(tsOfX(drag.a), tsOfX(drag.b), minTs, maxTs)
          if (range) setZoomRange(range)
        }
        setDrag(null)
      },
      onPointerCancel: reset,
      onPointerLeave: () => { if (!capture || !drag) reset() },
      onDblClick: () => setZoomRange(null),
    },
  })
  const panelProps = (key: string) => {
    const { dragRect, handlers } = controls(key)
    return { panelW: width, height, xTicks, fmtX, xOf, syncX, activeTs: activePoint?.ts, dragRect, ...handlers }
  }
  return {
    minTs, maxTs, spanTs, plotW, plotH, baseY, xOf, xTicks, fmtX, activePoint, syncX, flipLeft,
    activeKey, drag, controls, panelProps,
  }
}
