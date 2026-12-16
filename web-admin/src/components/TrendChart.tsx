import { Flow } from "@/components/ui/layout"
import { useId, useMemo, useState, type ReactNode } from "react"

export const chartFrame = "rounded-xl border bg-muted/20 p-3.5"
export const chartPanel = (heading: ReactNode, body: ReactNode) =>
  <div className={chartFrame}>{heading}{body}</div>

export interface SeriesSpec { label: string; color: string; fill?: boolean; values: (number | null)[] }
const W = 600, H = 140, PAD = 10, PLOT = H - PAD * 2

function fmtStamp(sec: number, hours: number): string {
  const d = new Date(sec * 1000), p = (n: number) => String(n).padStart(2, "0")
  const hm = `${p(d.getHours())}:${p(d.getMinutes())}`
  return hours <= 24 ? hm : `${p(d.getMonth() + 1)}-${p(d.getDate())} ${hm}`
}

function closestIdx(ts: number[], target: number): number {
  let lo = 0, hi = ts.length - 1
  while (lo < hi) { const mid = (lo + hi) >>> 1; if (ts[mid] < target) lo = mid + 1; else hi = mid }
  return lo > 0 && Math.abs(ts[lo - 1] - target) < Math.abs(ts[lo] - target) ? lo - 1 : lo
}

export function TrendChart({ title, subtitle, timestamps, series, hours, fixedMax, formatValue, emptyText = "暂无该时段历史采样" }: {
  title: string; subtitle?: ReactNode; timestamps: number[]; series: SeriesSpec[]; hours: number
  fixedMax?: number; formatValue: (v: number) => string; emptyText?: string
}) {
  const uid = useId().replace(/:/g, ""), [cursorIdx, setCursorIdx] = useState<number | null>(null)

  const chart = useMemo(() => {
    if (!timestamps.length) return null
    let peak = fixedMax ?? 0, hasData = false
    for (const s of series) for (const v of s.values) if (v !== null && Number.isFinite(v)) { hasData = true; if (fixedMax === undefined && v > peak) peak = v }
    if (!hasData) return null

    const t0 = timestamps[0], span = Math.max(60, timestamps[timestamps.length - 1] - t0)
    const ceiling = peak > 0 ? (fixedMax ?? peak * 1.12) : 100, gap = Math.max(600, (hours * 3600) / 36), baseY = PAD + PLOT
    const xOf = (ts: number, i: number) => timestamps.length === 1 ? W / 2 : ((ts - t0) / span) * W || (i / (timestamps.length - 1)) * W
    const yOf = (val: number) => baseY - Math.max(0, Math.min(1, val / ceiling)) * PLOT

    const shapes = series.map((spec) => {
      const strokes: string[] = [], fills: string[] = []
      let path = "", first = 0, last = 0, y = "", count = 0
      // Isolated points get a short tick, never a filled area. A missing
      // value or time discontinuity ends the current run.
      function seal() {
        if (!path) return
        strokes.push(count === 1 ? `M ${(first - 1).toFixed(1)} ${y} L ${(first + 1).toFixed(1)} ${y}` : path)
        if (count > 1 && spec.fill) fills.push(`${path} L ${last.toFixed(1)} ${baseY.toFixed(1)} L ${first.toFixed(1)} ${baseY.toFixed(1)} Z`)
        path = ""
        count = 0
      }
      timestamps.forEach((time, idx) => {
        const sample = spec.values[idx]
        if (sample === null || !Number.isFinite(sample) || sample < 0) return seal()
        if (idx && time - timestamps[idx - 1] > gap) seal()
        last = xOf(time, idx)
        y = yOf(sample).toFixed(1)
        if (!count) first = last
        count++
        path += `${path ? " L" : "M"} ${last.toFixed(1)} ${y}`
      })
      seal()
      return { ...spec, stroke: strokes.join(" "), area: fills.join(" ") }
    })
    const plot = <>
      <defs>
        {shapes.map((s, idx) => s.fill ? <linearGradient key={s.label} id={`${uid}-g-${idx}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor={s.color} stopOpacity="0.24" /><stop offset="100%" stopColor={s.color} stopOpacity="0.01" /></linearGradient> : null)}
      </defs>
      {[0, 0.5, 1].map((frac) => <line key={frac} x1={0} x2={W} y1={PAD + PLOT * frac} y2={PAD + PLOT * frac} stroke="currentColor" strokeDasharray={frac === 1 ? undefined : "3 3"} className="text-border" vectorEffect="non-scaling-stroke" />)}
      {shapes.map((s, idx) => (
        <g key={s.label}>
          {s.fill && s.area && <path d={s.area} fill={`url(#${uid}-g-${idx})`} />}
          {s.stroke && <path d={s.stroke} fill="none" stroke={s.color} strokeWidth={1.75} strokeLinecap="round" strokeLinejoin="round" vectorEffect="non-scaling-stroke" />}
        </g>
      ))}
    </>
    return { ceiling, shapes, xOf, yOf, plot }
  }, [timestamps, series, fixedMax, hours, uid])

  const hovering = cursorIdx !== null && cursorIdx < timestamps.length
  const shownIdx = hovering ? cursorIdx : timestamps.length - 1
  const cx = chart && hovering ? chart.xOf(timestamps[shownIdx], shownIdx) : null
  const rawPeak = chart ? chart.ceiling / (fixedMax !== undefined ? 1 : 1.12) : 0
  const current = (s: SeriesSpec) => {
    const v = s.values[shownIdx]
    return v !== null && v >= 0 ? v : null
  }

  const legend = (
    <Flow wrap split align="baseline" className="mb-2">
      <Flow align="baseline"><h4 className="text-xs font-medium">{title}</h4>{subtitle && <span className="tnum text-[11px] text-muted-foreground">{subtitle}</span>}</Flow>
      {chart && shownIdx >= 0 && (
        <Flow wrap gap={0} className="tnum gap-x-3 gap-y-0.5 text-xs">
          {cursorIdx !== null && <span className="text-muted-foreground">{fmtStamp(timestamps[shownIdx], hours)}</span>}
          {chart.shapes.map((s) => {
            const v = current(s)
            return <span key={s.label} className="inline-flex items-center gap-1"><span className="size-2 rounded-full" style={{ backgroundColor: s.color }} /><span className="text-muted-foreground">{s.label}</span><span className="font-medium">{v !== null ? formatValue(v) : "—"}</span></span>
          })}
        </Flow>
      )}
    </Flow>
  )
  if (!chart) return chartPanel(legend, <div className="grid h-32 place-items-center text-xs text-muted-foreground">{emptyText}</div>)
  const axis = <Flow split align="stretch" gap={0} className="tnum mt-1 text-[10px] text-muted-foreground">
    <span>{fmtStamp(timestamps[0], hours)}</span><span>峰值 {formatValue(rawPeak)}</span><span>{fmtStamp(timestamps[timestamps.length - 1], hours)}</span>
  </Flow>
  const graph = (
    <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className="h-32 w-full overflow-visible"
      onPointerMove={(ev) => {
        const box = ev.currentTarget.getBoundingClientRect()
        if (!box.width) return
        const frac = Math.max(0, Math.min(1, (ev.clientX - box.left) / box.width))
        setCursorIdx(closestIdx(timestamps, timestamps[0] + frac * (timestamps[timestamps.length - 1] - timestamps[0])))
      }} onPointerLeave={() => setCursorIdx(null)}>
      {chart.plot}
      {cx !== null && <g>
        <line x1={cx} x2={cx} y1={PAD} y2={PAD + PLOT} stroke="currentColor" strokeDasharray="2 2" className="text-muted-foreground/60" vectorEffect="non-scaling-stroke" />
        {chart.shapes.map((s) => {
          const v = current(s)
          return v !== null ? <circle key={s.label} cx={cx} cy={chart.yOf(v)} r={3.5} fill={s.color} stroke="var(--background)" strokeWidth={1.5} vectorEffect="non-scaling-stroke" /> : null
        })}
      </g>}
    </svg>
  )
  return chartPanel(legend, <div className="relative select-none">{graph}{axis}</div>)
}
