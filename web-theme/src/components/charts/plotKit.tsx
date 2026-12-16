import { observeSize } from "@/lib/lifetime"
import { cn } from "@/lib/classNames"
import { Action, Inline, FlexItem, Flow, Stack } from "@/components/Layout"
import type { ComponentChildren, JSX, Ref } from "preact"
import { useEffect, useId, useMemo, useState } from "preact/hooks"
import { timeIndex, clampZoomRange, tickClock, timeTicks } from "@/lib/plotScales"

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

export function probeColor(name: string, index: number, ordinal: number | ((family: number) => number) = index): string {
  const family = CARRIER_PALETTES.findIndex(([pattern]) => pattern.test(name))
  if (family < 0) return PROBE_PALETTE[index % PROBE_PALETTE.length]
  const colors = CARRIER_PALETTES[family][1]
  const position = typeof ordinal === "number" ? ordinal : ordinal(family)
  return colors[position % colors.length]
}

const FMT_BASE: Intl.DateTimeFormatOptions = { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false }
export const TIME_SHORT = new Intl.DateTimeFormat("zh-CN", FMT_BASE)
export const TIME_FULL = new Intl.DateTimeFormat("zh-CN", { ...FMT_BASE, second: "2-digit" })

export const formatMs = (v: number | null): string =>
  v === null || !Number.isFinite(v) ? "—" : v >= 100 ? `${Math.round(v)} ms` : `${v.toFixed(1)} ms`

const formatRange = (lo: number, hi: number): string =>
  lo && hi && hi > lo ? `${TIME_SHORT.format(lo)} - ${TIME_SHORT.format(hi)}` : ""

export const ToggleChip = ({ checked, label, resource, compactPadding = false, onChange }: {
  checked: boolean; label: string; resource?: boolean; compactPadding?: boolean; onChange: (next: boolean) => void
}) => (
  <label className={cn("inline-flex cursor-pointer items-center gap-1.5 rounded-lg border py-1 text-xs font-medium text-foreground select-none hover:bg-muted", resource ? "bg-muted/45" : "bg-muted/50", compactPadding ? "px-2" : "px-2.5")}>
    <input type="checkbox" checked={checked} onChange={(e) => onChange((e.target as HTMLInputElement).checked)} className="accent-brand" />{label}
  </label>
)

type BoxProps = { measure?: Ref<HTMLDivElement>; children: ComponentChildren }
export const PlotBox = ({ measure, children }: BoxProps) => (
  <div ref={measure} className="relative w-full select-none">{children}</div>
)

export function useContainerWidth(fallback = 520) {
  const [width, setWidth] = useState(fallback)
  // Empty charts may mount a plotting surface long after their enclosing component.
  const measure = useMemo(() => {
    let detach: (() => void) | undefined
    return (panel: HTMLDivElement | null) => {
      detach?.()
      detach = panel ? observeSize(panel, () => {
        const next = panel.clientWidth
        if (next > 40) setWidth(next)
      }) : undefined
    }
  }, [setWidth])
  return [measure, width] as const
}

export function findNearest<T extends { ts: number }>(rows: T[], target: number): T | null {
  if (!rows.length) return null
  // Lower bound, preferring the newer point for exact midpoint ties.
  const start = timeIndex(rows, target)
  const before = rows[start - 1]
  const after = rows[start]
  const nearest = !after || (before && target - before.ts < after.ts - target) ? before : after
  const range = rows[rows.length - 1].ts - rows[0].ts
  return Math.abs(nearest.ts - target) <= Math.max(range, 60_000) * 0.08 ? nearest : null
}

type XY = { x: number; y: number }
const xy = (x: number, y: number) => `${x.toFixed(1)},${y.toFixed(1)}`

function monotoneCurve(pts: XY[], smooth: boolean): string {
  const n = pts.length
  // The segment collector routes singletons to dots.
  const start = "M" + xy(pts[0].x, pts[0].y)
  if (!smooth || n === 2) {
    return pts.reduce((line, p, i) => i ? line + "L" + xy(p.x, p.y) : line, start)
  }

  // Adjacent secants suffice to compute each tangent. Keep just the
  // tangents: limiting an interval can still change both its endpoints.
  const tang = new Float64Array(n)
  const slopeAt = (i: number, dx: number) => dx > 1e-6 ? (pts[i + 1].y - pts[i].y) / dx : 0
  let span = pts[1].x - pts[0].x
  let slope = slopeAt(0, span)
  tang[0] = slope
  for (let i = 1; i < n; i++) {
    const nextSpan = i + 1 < n ? pts[i + 1].x - pts[i].x : 0
    const nextSlope = slopeAt(i, nextSpan)
    if (i === n - 1) tang[i] = slope
    else if (slope * nextSlope > 0) {
      const a = 2 * nextSpan + span
      const b = nextSpan + 2 * span
      tang[i] = (a + b) / (a / slope + b / nextSlope)
    }
    if (Math.abs(slope) < 1e-9) tang[i - 1] = tang[i] = 0
    else {
      const left = tang[i - 1] / slope
      const right = tang[i] / slope
      const squared = left * left + right * right
      if (squared > 9) {
        const factor = 3 / Math.sqrt(squared)
        tang[i - 1] = factor * left * slope
        tang[i] = factor * right * slope
      }
    }
    slope = nextSlope
    span = nextSpan
  }
  let curve = start
  for (let i = 0; i < n - 1; i++) {
    const a = pts[i], b = pts[i + 1]
    const step = (b.x - a.x) / 3
    const control = xy(a.x + step, a.y + tang[i] * step)
    const end = xy(b.x - step, b.y - tang[i + 1] * step)
    curve += `C${control} ${end} ${xy(b.x, b.y)}`
  }
  return curve
}

export interface SeriesGeometry { line: string; area: string; dots: XY[] }

type Timed = { ts: number; gap?: boolean }

// Reuse a single segment buffer. An explicit gap and an invalid reading
// break both the curve and the envelope unless the caller bridges gaps.
function segments<T extends Timed, P>(rows: T[], bridge: boolean, project: (row: T) => P | null, emit: (run: P[]) => void) {
  const run: P[] = []
  for (const row of rows) {
    const point = row.gap ? null : project(row)
    if (point !== null) run.push(point)
    else if (!bridge && run.length) {
      emit(run)
      run.length = 0
    }
  }
  if (run.length) emit(run)
}

export function buildCurveAndArea<T extends Timed>(
  rows: T[], xOf: (ts: number) => number, yOf: (row: T) => number | null,
  baseY: number, smooth = true, bridgeGaps = false,
): SeriesGeometry {
  const paths: SeriesGeometry = { line: "", area: "", dots: [] }
  const baseline = baseY.toFixed(1)
  segments(rows, bridgeGaps, row => {
    const y = yOf(row)
    return y !== null && Number.isFinite(y) ? { x: xOf(row.ts), y } : null
  }, points => {
    if (points.length === 1) return void paths.dots.push(points[0])
    const curve = monotoneCurve(points, smooth)
    const first = points[0].x.toFixed(1)
    const last = points[points.length - 1].x.toFixed(1)
    paths.line += curve
    paths.area += `${curve}L${last},${baseline}L${first},${baseline}Z`
  })
  return paths
}

export function buildBand<T extends Timed>(
  rows: T[], xOf: (ts: number) => number, rangeOf: (row: T) => [number, number] | null, bridgeGaps = false,
): string {
  const bands: string[] = []
  segments(rows, bridgeGaps, row => {
    const range = rangeOf(row)
    if (!range || !Number.isFinite(range[0]) || !Number.isFinite(range[1])) return null
    return { x: xOf(row.ts).toFixed(1), lo: range[0], hi: range[1] }
  }, points => {
    if (points.length < 2) return
    const first = points[0]
    let loop = `M${first.x},${first.hi.toFixed(1)}`
    for (let i = 1; i < points.length; i++) loop += `L${points[i].x},${points[i].hi.toFixed(1)}`
    for (let i = points.length - 1; i >= 0; i--) loop += `L${points[i].x},${points[i].lo.toFixed(1)}`
    bands.push(loop + "Z")
  })
  return bands.join("")
}

export function svgXOf(ev: PointerEvent, svgWidth: number): number {
  const rect = (ev.currentTarget as SVGSVGElement).getBoundingClientRect()
  const mapped = ((ev.clientX - rect.left) * svgWidth) / Math.max(rect.width, 1)
  return Math.max(PLOT_PAD.l, Math.min(svgWidth - PLOT_PAD.r, mapped))
}

export const linearY = (value: number, top: number, baseY: number, plotH: number): number =>
  baseY - Math.max(0, Math.min(1, value / Math.max(top, 1e-9))) * plotH

export function logY(value: number, domain: [number, number], baseY: number, plotH: number): number {
  const lo = Math.log10(domain[0]), span = Math.max(Math.log10(domain[1]) - lo, 1e-6)
  const clamped = Math.max(domain[0], Math.min(domain[1], value))
  const fraction = (Math.log10(clamped) - lo) / span
  return baseY - fraction * plotH
}

export const AreaGradient = ({ id, color, topOpacity = 0.24, baseY }: { id: string; color: string; topOpacity?: number; baseY: number }) => (
  <linearGradient id={id} x1="0" y1={PLOT_PAD.t} x2="0" y2={baseY} gradientUnits="userSpaceOnUse">
    <stop offset="0%" stop-color={color} stop-opacity={String(topOpacity)} />
    <stop offset="100%" stop-color={color} stop-opacity="0" />
  </linearGradient>
)

export const PlotAxes = ({ width, height, xTicks, fmtX, xOf, yTicks }: {
  width: number; height: number; xTicks: number[]; fmtX: (ms: number) => string; xOf: (ts: number) => number; yTicks: { y: number; label: string }[]
}) => (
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

export const popover = {
  resource: { inset: 8, clock: TIME_SHORT, space: "mb-1", box: "top-1.5 px-2.5 py-1.5 shadow-md" },
  latency: { inset: 10, clock: TIME_FULL, space: "mb-1.5", box: "top-2 min-w-44 px-3 py-2 shadow-lg" },
  check: { inset: 10, clock: TIME_FULL, space: "mb-1", box: "top-2 max-w-64 px-3 py-2 shadow-lg" },
}

type TipLayout = typeof popover[keyof typeof popover]
export const PlotTip = ({ detail: { inset, box, clock, space }, left, ts, children: body }: {
  detail: TipLayout; left: boolean; ts: number; children: ComponentChildren
}) => (
  <div style={left ? { left: `${PLOT_PAD.l + inset}px` } : { right: `${PLOT_PAD.r + inset}px` }}
    className={cn("pointer-events-none absolute z-10 rounded-lg border bg-popover/95 text-[11px] backdrop-blur-xs", box)}>
    <div className={cn("tnum font-medium text-muted-foreground", space)}>{clock.format(ts)}</div>
    {body}
  </div>
)

export const chartTitle = (title: string) => <h4 className="text-xs font-semibold text-foreground">{title}</h4>
const tipOnLeft = (x: number | null, width: number) => x !== null && x > width * 0.56

type PlotProps = JSX.IntrinsicElements["svg"] & { width: number; height: number; sizing?: string }
export const Plot = ({ width, height, sizing, ...attrs }: PlotProps) => (
  <svg viewBox={`0 0 ${width} ${height}`} style={sizing ? undefined : { height: `${height}px` }}
    className={`block w-full cursor-crosshair touch-pan-y overflow-hidden${sizing ? " " + sizing : ""}`} {...attrs} />
)

export interface TooltipEntry { color: string; label: string; val: string }

export const tipLine = (
  key: string | number, label: string, color: string, content: ComponentChildren, tone?: string,
) => (
  <Flow split key={key} gap={3} className="tnum">
    <Inline gap={1.5} className={tone === undefined ? "text-muted-foreground" : "text-foreground/85"}>
      <span className="size-2 rounded-full" style={{ backgroundColor: color }} />{label}
    </Inline>
    <span className={cn("font-semibold", tone ?? "text-foreground")}>{content}</span>
  </Flow>
)

export function SyncChartCard({
  measureRef, title, readout, headerExtra, panelW, height, xTicks, fmtX, xOf, yTicks,
  syncX, dragRect, tooltip, activeTs, onPointerDown, onPointerMove, onPointerUp, onPointerLeave, onDblClick, children,
}: {
  measureRef?: Ref<HTMLDivElement>; title: string; readout: string; headerExtra?: ComponentChildren
  panelW: number; height: number; xTicks: number[]; fmtX: (ms: number) => string; xOf: (ts: number) => number
  yTicks: { y: number; label: string }[]; syncX: number | null; dragRect?: { x: number; w: number } | null
  tooltip: TooltipEntry[] | null; activeTs?: number
  onPointerDown?: (e: PointerEvent) => void; onPointerMove: (e: PointerEvent) => void; onPointerUp?: (e: PointerEvent) => void
  onPointerLeave: () => void; onDblClick?: () => void; children: ComponentChildren
}) {
  const baseY = height - PLOT_PAD.b
  return (
    <Flow column align="stretch" gap={0} className="surface p-3.5">
      <Flow split align="start" className="mb-2">
        <FlexItem>
          {chartTitle(title)}
          <p className="tnum truncate text-[11px] text-muted-foreground">{readout}</p>
        </FlexItem>
        {headerExtra}
      </Flow>
      <PlotBox measure={measureRef}>
        {tooltip && syncX !== null && activeTs !== undefined && !dragRect && (
          <PlotTip detail={popover.resource} left={tipOnLeft(syncX, panelW)} ts={activeTs}>
            <Stack space={0.5}>
              {tooltip.map(({ label, color, val }) => tipLine(label, label, color, val))}
            </Stack>
          </PlotTip>
        )}
        <Plot width={panelW} height={height}
          onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={onPointerUp}
          onPointerCancel={onPointerLeave} onPointerLeave={onPointerLeave} onDblClick={onDblClick}>
          <PlotAxes width={panelW} height={height} xTicks={xTicks} fmtX={fmtX} xOf={xOf} yTicks={yTicks} />
          {children}
          <PlotOverlays dragRect={dragRect} syncX={syncX} baseY={baseY} />
        </Plot>
      </PlotBox>
    </Flow>
  )
}

type Range = [number, number] | null

// Preserve the order of the failure count and the reset action on the
// end-to-end series. Other charts show sample count before the gesture hint.
export function timeCaption(
  count: number, low: number, high: number, range: Range, reset: (range: Range) => void,
  kind: "resource" | "latency" | "push", failures?: ComponentChildren,
) {
  const samples = kind !== "push"
  const prefix = kind === "resource" || count > 1 ? "· " : ""
  return <>
    {count > 1 && <span>覆盖 {formatRange(low, high)}</span>}
    {samples && <span>{prefix}采样 {count} 个点</span>}
    <span className="hidden sm:inline">· 框选缩放 · 双击还原</span>
    {failures}
    {range && <Action onClick={() => reset(null)}
      className={cn("rounded-md border border-brand/35 bg-brand/10 px-2 py-0.5 text-[11px] font-medium text-brand", samples && "transition-colors", "hover:bg-brand/18")}>还原缩放</Action>}
  </>
}
export interface ChartControls {
  syncTs?: number | null; onSyncTsChange?: (ts: number | null) => void
  zoomRange?: Range; onZoomRangeChange?: (range: Range) => void
  connectGaps?: boolean; onConnectGapsChange?: (v: boolean) => void
}

export function useChartFrame(data: readonly unknown[], hours: number, fallback: number, controls: ChartControls = {}) {
  const uid = useId()
  const [boxRef, width] = useContainerWidth(fallback)
  const [cursor, move] = useState<number | null>(null)
  const [range, zoom] = useState<Range>(null)
  const [bridged, bridge] = useState(false)
  const { syncTs = cursor, onSyncTsChange: setSyncTs = move, zoomRange = range, onZoomRangeChange: setZoomRange = zoom,
    connectGaps = bridged, onConnectGapsChange: setConnectGaps = bridge } = controls
  useEffect(() => { setZoomRange(null) }, [hours, data])
  const view = { hours, syncTs, setSyncTs, zoomRange, setZoomRange }
  return { uid, boxRef, width, view, connectGaps, setConnectGaps }
}

export type TimeWindow<T> = ReturnType<typeof useChartFrame>["view"] & { rows: T[] }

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
  const syncX = activePoint == null ? null : xOf(activePoint.ts)
  const flipLeft = tipOnLeft(syncX, width)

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
