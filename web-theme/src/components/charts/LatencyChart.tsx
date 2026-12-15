import { Action, Flow, Columns, Stack, Tiles } from "@/components/Layout"
import type { ComponentChildren } from "preact"
import { useEffect, useId, useMemo, useState } from "preact/hooks"
import { bucketBy, type PingPoint, type ProbeMeta, type PushCheckSample } from "@/lib/fleetClient"
import { IconRefresh } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { clipWindow, computeSeriesStats, despike, despikeWindow, withGaps } from "@/lib/plotScales"
import {
  AreaGradient, buildBand, buildCurveAndArea, formatMs, formatRange,
  PLOT_PAD, PlotAxes, PlotOverlays, probeColor, TIME_FULL, useContainerWidth, useTimePlot, type TimeWindow,
} from "./plotKit"

function computeMsScale(lo: number, hi: number, fallbackHi: number, padMin: number, quantum: number) {
  const [minV, maxV] = Number.isFinite(lo) && Number.isFinite(hi) ? [lo, hi] : [0, fallbackHi]
  const pad = Math.max((maxV - minV) * (quantum >= 10 ? 0.16 : 0.14), padMin)
  const domainMin = Math.max(0, Math.floor((minV - pad) / quantum) * quantum)
  const domainMax = Math.max(domainMin + (quantum >= 10 ? 10 : 4), Math.ceil((maxV + pad) / quantum) * quantum)
  const step = Math.max(1, (domainMax - domainMin) / 4)
  return { domainMin, domainMax, ticks: [0, 1, 2, 3, 4].map((i) => Math.round(domainMin + step * i)) }
}

const FailCross = ({ x, y, half, strokeW }: { x: number; y: number; half: number; strokeW: number }) => (
  <g stroke="var(--danger)" stroke-width={strokeW} stroke-linecap="round">
    <line x1={x - half} y1={y - half} x2={x + half} y2={y + half} />
    <line x1={x + half} y1={y - half} x2={x - half} y2={y + half} />
  </g>
)

const ToggleChip = ({ checked, label, compactPadding = false, onChange }: {
  checked: boolean; label: string; compactPadding?: boolean; onChange: (next: boolean) => void
}) => (
  <label className={cn("inline-flex cursor-pointer items-center gap-1.5 rounded-lg border bg-muted/50 py-1 text-xs font-medium text-foreground select-none hover:bg-muted", compactPadding ? "px-2" : "px-2.5")}>
    <input type="checkbox" checked={checked} onChange={(e) => onChange((e.target as HTMLInputElement).checked)} className="accent-brand" />{label}
  </label>
)

function useLatencyView(data: readonly unknown[], hours: number, fallback: number) {
  const uid = useId()
  const [boxRef, width] = useContainerWidth(fallback)
  const [smooth, setSmooth] = useState(true)
  const [connectGaps, setConnectGaps] = useState(false)
  const [syncTs, setSyncTs] = useState<number | null>(null)
  const [zoomRange, setZoomRange] = useState<[number, number] | null>(null)
  useEffect(() => { setZoomRange(null) }, [hours, data])
  const view = { hours, syncTs, setSyncTs, zoomRange, setZoomRange }
  return { uid, boxRef, width, smooth, setSmooth, connectGaps, setConnectGaps, view }
}

type MillisScale = ReturnType<typeof computeMsScale>

function useMillisPlot<T extends { ts: number }>(
  window: TimeWindow<T>, width: number, height: number, scale: MillisScale, capture = false,
) {
  const plot = useTimePlot(window, width, height, { capture })
  const { baseY, plotH, xOf, xTicks, fmtX } = plot
  const range = Math.max(scale.domainMax - scale.domainMin, 1)
  const yOf = (ms: number) => baseY - Math.max(0, Math.min(1, (ms - scale.domainMin) / range)) * plotH
  const yTicks = scale.ticks.map(ms => ({ y: yOf(ms), label: `${ms} ms` }))
  const axes = <PlotAxes {...{ width, height, xTicks, fmtX, xOf, yTicks }} />
  return { ...plot, ...plot.controls(), yOf, axes }
}

type ProbeSlice = { ts: number; maxLoss: number; values: Record<number, { ms: number | null; loss: number }> }

export interface LatencyChartProps {
  ping: PingPoint[]; probes: Record<string, string>; loss?: Record<string, number>
  probeMeta?: Record<string, ProbeMeta>; hours: number; compact?: boolean; embedded?: boolean
  headerExtra?: ComponentChildren; onRefresh?: () => void
}

export function LatencyChart({ ping, probes, loss, probeMeta, hours, compact = false, embedded = false, headerExtra, onRefresh }: LatencyChartProps) {
  const { uid, boxRef, width, smooth, setSmooth, connectGaps, setConnectGaps, view } = useLatencyView(ping, hours, compact ? 640 : 760)
  const { zoomRange, setZoomRange } = view
  const [hiddenIds, setHiddenIds] = useState<number[]>([])
  const [focusedId, setFocusedId] = useState<number | null>(null)

  const seriesAll = useMemo(() => {
    const byTask = bucketBy(ping, point => point.task_id)
    const counts: number[] = []
    const nextColor = (family: number) => {
      const count = counts[family] ?? 0
      counts[family] = count + 1
      return count
    }
    return Array.from(byTask, ([id, raw], index) => {
      raw.sort((a, b) => a.ts - b.ts)
      const name = probes[id] ?? `探测 ${id}`
      const meta = probeMeta?.[String(id)]
      const win = despikeWindow(raw)
      const smLat = despike(raw.map((p) => p.latency), win)
      const hasBand = raw.some(point => point.band != null)
      const smLo = hasBand ? despike(raw.map(p => p.band?.[0] ?? p.latency), win) : smLat
      const smHi = hasBand ? despike(raw.map(p => p.band?.[1] ?? p.latency), win) : smLat
      const points = raw.map((p, i) => ({
        ts: p.ts * 1000, raw: p.latency, smooth: smLat[i], loss: p.loss ?? 0, rawBand: p.band ?? null,
        smoothBand: smLo[i] !== null && smHi[i] !== null && smLat[i] !== null
          ? ([Math.min(smLo[i]!, smHi[i]!, smLat[i]!), Math.max(smLo[i]!, smHi[i]!, smLat[i]!)] as [number, number]) : null,
      }))
      const windowLoss = loss?.[id] ?? 0
      return {
        id, name, kind: meta?.kind ?? "", chain: meta?.chain ?? "", metaInterval: meta?.interval,
        color: probeColor(name, index, nextColor), windowLoss, visiblePoints: points,
        stats: computeSeriesStats(points, windowLoss, meta?.interval),
      }
    })
  }, [ping, probes, loss, probeMeta])

  const hiddenSet = useMemo(() => new Set(hiddenIds), [hiddenIds])
  const seriesZoomed = useMemo(() => {
    if (!zoomRange) return seriesAll
    const slices = seriesAll.map(s => s.visiblePoints.filter(p => p.ts >= zoomRange[0] && p.ts <= zoomRange[1]))
    const count = slices.reduce((n, pts, i) => hiddenSet.has(seriesAll[i].id) ? n : n + pts.length, 0)
    if (count < 2) return seriesAll
    return seriesAll.map((s, i) => ({
      ...s,
      visiblePoints: slices[i],
      stats: computeSeriesStats(slices[i], s.windowLoss, s.metaInterval),
    }))
  }, [seriesAll, zoomRange, hiddenSet])

  const visible = useMemo(() => seriesZoomed.filter((s) => !hiddenSet.has(s.id)), [seriesZoomed, hiddenSet])
  const { timeline, losses, bands, min, max } = useMemo(() => {
    const byTime = new Map<number, ProbeSlice>()
    const bands = new Map<number, [number, number]>()
    let min = Infinity, max = -Infinity
    for (const series of visible) {
      let low = Infinity, high = -Infinity
      for (const point of series.visiblePoints) {
        const { ts, loss } = point
        const ms = smooth ? point.smooth : point.raw
        let row = byTime.get(ts)
        if (!row) {
          row = { ts, maxLoss: 0, values: {} }
          byTime.set(ts, row)
        }
        row.values[series.id] = { ms, loss }
        if (loss > row.maxLoss) row.maxLoss = loss
        if (ms !== null) {
          min = Math.min(min, ms)
          max = Math.max(max, ms)
        }
        const band = smooth ? point.smoothBand : point.rawBand
        if (band) {
          low = Math.min(low, band[0])
          high = Math.max(high, band[1])
        }
      }
      bands.set(series.id, [low, high])
    }
    const timeline = Array.from(byTime.values()).sort((a, b) => a.ts - b.ts)
    return { timeline, losses: timeline.filter(row => row.maxLoss > 0), min, max, bands }
  }, [visible, smooth])

  // Pointer focus only changes the highlighted envelope, not the underlying sample set.
  const spotlight = visible.length === 1 ? visible[0].id : focusedId
  const limits = spotlight === null ? undefined : bands.get(spotlight)
  const yScale = useMemo(() => computeMsScale(
    Math.min(min, limits?.[0] ?? Infinity), Math.max(max, limits?.[1] ?? -Infinity), 100, 4, 5,
  ), [min, max, limits])
  const height = compact ? 206 : 278
  const {
    minTs, maxTs, spanTs, plotW, plotH, baseY, xOf, yOf, axes, activePoint, syncX, flipLeft, drag, dragRect, handlers,
  } = useMillisPlot({ rows: timeline, ...view }, width, height, yScale, true)
  const lossBarW = timeline.length <= 1 ? 4 : Math.min(7, Math.max(2, (plotW / timeline.length) * 0.85))

  const geos = useMemo(() => {
    return visible.map((s) => {
      const prepared = connectGaps ? s.visiblePoints : withGaps(s.visiblePoints)
      const geo = buildCurveAndArea(prepared, xOf, (r) => { if (!("raw" in r)) return null; const v = smooth ? r.smooth : r.raw; return v !== null ? yOf(v) : null }, baseY, smooth, connectGaps)
      const band = s.id === spotlight ? buildBand(prepared, xOf, (r) => { if (!("raw" in r)) return null; const b = smooth ? r.smoothBand : r.rawBand; return b ? [yOf(b[0]), yOf(b[1])] : null }, connectGaps) : ""
      return { ...s, geo, band, failedXs: s.visiblePoints.filter((p) => p.raw === null).map((p) => xOf(p.ts)) }
    })
  }, [visible, smooth, connectGaps, spotlight, plotW, yScale, minTs, spanTs])

  const chains = useMemo(() => {
    const seen = new Set<string>()
    return visible.filter((s) => s.chain && !seen.has(s.chain) && (seen.add(s.chain), true)).map((s) => ({ name: s.name, chain: s.chain, color: s.color }))
  }, [visible])

  const toggleSeries = (id: number) => setHiddenIds((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]))
  const allHidden = seriesAll.length > 0 && visible.length === 0

  if (!seriesAll.length) {
    return <div className={cn(embedded ? "rounded-lg border border-border/60 bg-card/60 py-8" : "surface py-12", "text-center text-sm text-muted-foreground")}>当前时间窗口内暂无延迟探测数据</div>
  }

  return (
    <div className={cn(embedded ? "rounded-lg border border-border/70 bg-card/85 p-3" : "surface space-y-3 p-4")}>
      <div className={cn("flex flex-wrap items-start justify-between gap-2.5", compact && "mb-2")}>
        <Stack space={1} className="min-w-0">
          <h4 className="text-xs font-semibold text-foreground">多线路 TCP / HTTP 延迟与丢包监测</h4>
          {!compact && (
            <Flow wrap gap={0} className="tnum gap-x-2 gap-y-1 text-[11px] text-muted-foreground">
              {timeline.length > 1 && <span>覆盖 {formatRange(minTs, maxTs)}</span>}
              <span>{timeline.length > 1 ? "· " : ""}采样 {timeline.length} 个点</span>
              <span className="hidden sm:inline">· 框选缩放 · 双击还原</span>
              {zoomRange && <Action onClick={() => setZoomRange(null)} className="rounded-md border border-brand/35 bg-brand/10 px-2 py-0.5 text-[11px] font-medium text-brand transition-colors hover:bg-brand/18">还原缩放</Action>}
            </Flow>
          )}
        </Stack>
        <Flow wrap gap={1.5}>
          {headerExtra}
          <ToggleChip checked={smooth} label={compact ? "曲线平滑" : "削峰平滑"} onChange={setSmooth} />
          {!compact && (
            <>
              <ToggleChip checked={connectGaps} label="断点连线" onChange={setConnectGaps} />
              <Action onClick={() => setHiddenIds(allHidden ? [] : seriesAll.map((s) => s.id))}
                className="rounded-lg border bg-card px-2.5 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                {allHidden ? "显示全部" : "隐藏全部"}
              </Action>
              {onRefresh && (
                <Action layout="iconSm" onClick={onRefresh} title="刷新探测数据"
                  className="rounded-lg border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                  <IconRefresh className="size-3.5" />
                </Action>
              )}
            </>
          )}
        </Flow>
      </div>

      {!compact && chains.length > 0 && (
        <Flow wrap className="rounded-lg border border-brand/25 bg-brand/[0.05] px-3 py-2 text-[11px]">
          {chains.map((c) => (
            <Flow shrinkable inline gap={1.5} key={c.chain}>
              <span className="size-2 shrink-0 rounded-full" style={{ backgroundColor: c.color }} />
              <span className="font-semibold text-foreground">{c.name}：</span>
              <span className="truncate text-muted-foreground">{c.chain}</span>
            </Flow>
          ))}
        </Flow>
      )}

      {!compact && (
        <Columns gap={2.5} className="grid-cols-1 xl:grid-cols-3">
          {seriesZoomed.map((s) => {
            const active = !hiddenSet.has(s.id), st = s.stats
            const lossTone = st.loss <= 0 ? "bg-online/12 text-online" : st.loss < 5 ? "bg-warn/14 text-warn" : "bg-danger/14 text-danger"
            return (
              <Action key={s.id} aria-pressed={active} onClick={() => toggleSeries(s.id)}
                onPointerEnter={() => active && setFocusedId(s.id)} onPointerLeave={() => setFocusedId(null)}
                style={{ borderColor: active ? `color-mix(in oklab, ${s.color} 38%, var(--border))` : undefined, backgroundColor: active ? `color-mix(in oklab, ${s.color} 5%, var(--card))` : undefined }}
                className={cn("flex flex-col gap-1.5 rounded-xl border p-2.5 text-left transition-all", active ? "shadow-2xs hover:shadow-xs" : "border-border/60 bg-muted/35 opacity-45 hover:opacity-70", focusedId === s.id && active && "ring-1 ring-brand/40")}>
                <Flow split>
                  <Flow shrinkable gap={1.5}>
                    <span className="size-2.5 shrink-0 rounded-full" style={{ backgroundColor: s.color }} />
                    <span className="truncate text-xs font-semibold text-foreground" title={s.name}>{s.name}</span>
                    {s.kind && <span className="rounded bg-muted px-1 py-px font-mono text-[9px] uppercase text-muted-foreground">{s.kind}</span>}
                  </Flow>
                  <span className="tnum shrink-0 text-sm font-bold" style={{ color: active && st.latest !== null ? s.color : undefined }}>{formatMs(st.latest)}</span>
                </Flow>
                <Flow wrap split gap={0} className="tnum gap-x-2 gap-y-1 text-[10.5px] text-muted-foreground">
                  <span>均值 <strong className="font-semibold text-foreground">{formatMs(st.avg)}</strong></span>
                  <span className={cn("rounded px-1.5 py-px font-medium", lossTone)}>{s.kind === "http" ? "失败" : "丢包"} {st.loss.toFixed(1)}%</span>
                </Flow>
                <Tiles columns={3} gap={1} className="tnum border-t border-border/50 pt-1.5 text-[10px] text-muted-foreground">
                  <div>P99 <span className="font-medium text-foreground">{formatMs(st.p99)}</span></div>
                  <div>抖动 <span className="font-medium text-foreground">{st.jitter !== null ? `±${Math.round(st.jitter)}ms` : "—"}</span></div>
                  <div className="text-right">{st.count}点{st.interval ? ` · ${st.interval}s` : ""}</div>
                  <Flow split gap={0} className="col-span-3 text-[10px] opacity-85"><span>min {formatMs(st.min)}</span><span>max {formatMs(st.max)}</span></Flow>
                </Tiles>
              </Action>
            )
          })}
        </Columns>
      )}

      <div ref={boxRef} className="relative w-full select-none">
        {!visible.length ? (
          <div className={cn("grid place-items-center text-sm text-muted-foreground", compact ? "h-[206px]" : "h-[278px]")}>请点击上方卡片开启至少一条探测线路</div>
        ) : (
          <>
            {activePoint && syncX !== null && !drag && (
              <div style={flipLeft ? { left: `${PLOT_PAD.l + 10}px` } : { right: `${PLOT_PAD.r + 10}px` }}
                className="pointer-events-none absolute top-2 z-10 min-w-44 rounded-lg border bg-popover/95 px-3 py-2 text-[11px] shadow-lg backdrop-blur-xs">
                <div className="tnum mb-1.5 font-medium text-muted-foreground">{TIME_FULL.format(activePoint.ts)}</div>
                <Stack space={1}>
                  {visible.map((s) => {
                    const cell = activePoint.values[s.id]
                    return (
                      <Flow split key={s.id} gap={3} className="tnum">
                        <span className="inline-flex items-center gap-1.5 text-foreground/85"><span className="size-2 rounded-full" style={{ backgroundColor: s.color }} />{s.name}</span>
                        <span className={cn("font-semibold", !cell ? "text-muted-foreground" : cell.ms == null ? "text-danger" : "text-foreground")}>
                          {!cell ? "—" : cell.ms != null ? `${Math.round(cell.ms)} ms` : s.kind === "http" ? "请求失败" : "超时"}
                          {cell && cell.loss > 0 && <span className="ml-1 text-[10px] text-danger">丢{Math.round(cell.loss)}%</span>}
                        </span>
                      </Flow>
                    )
                  })}
                </Stack>
              </div>
            )}
            <svg viewBox={`0 0 ${width} ${height}`} className={cn("block w-full cursor-crosshair touch-pan-y overflow-hidden", compact ? "h-[206px]" : "h-[278px]")} {...handlers}>
              <defs>{geos.map((s) => <AreaGradient key={s.id} id={`grad-probe-${uid}-${s.id}`} color={s.color} topOpacity={0.22} baseY={baseY} />)}</defs>
              {axes}
              {losses.map(row => {
                const barH = Math.max(3, (row.maxLoss / 100) * (plotH * 0.28))
                return <rect key={row.ts} x={Math.max(PLOT_PAD.l, xOf(row.ts) - lossBarW / 2)} y={baseY - barH} width={lossBarW} height={barH} rx={1} fill="oklch(0.63 0.21 25 / 0.42)" />
              })}
              {geos.map((s) => {
                const dimmed = focusedId !== null && focusedId !== s.id, solo = focusedId === s.id || geos.length === 1
                return (
                  <g key={s.id} style={{ opacity: dimmed ? 0.16 : 1, transition: "opacity 160ms ease" }}>
                    {s.band && <path d={s.band} fill={s.color} fill-opacity={0.15} />}
                    {solo && s.geo.area && <path d={s.geo.area} fill={`url(#grad-probe-${uid}-${s.id})`} />}
                    {s.geo.line && <path d={s.geo.line} fill="none" stroke={s.color} stroke-width={focusedId === s.id ? 2.4 : 1.75} stroke-linecap="round" stroke-linejoin="round" />}
                    {s.geo.dots.map((d, i) => <circle key={i} cx={d.x} cy={d.y} r={2} fill={s.color} />)}
                    {s.failedXs.map((fx, i) => <FailCross key={`f-${i}`} x={fx} y={baseY - 5} half={2.6} strokeW={1.5} />)}
                  </g>
                )
              })}
              <PlotOverlays dragRect={dragRect} syncX={syncX} baseY={baseY} />
              {activePoint && syncX !== null && visible.map((s) => {
                const ms = activePoint.values[s.id]?.ms
                return ms != null ? <circle key={s.id} cx={syncX} cy={yOf(ms)} r={3.5} fill={s.color} stroke="var(--card)" stroke-width={1.5} /> : null
              })}
            </svg>
          </>
        )}
      </div>

      {compact && (
        <Flow wrap className="mt-3 justify-center border-t pt-3">
          {seriesZoomed.map((s) => {
            const active = !hiddenSet.has(s.id)
            return (
              <Action key={s.id} aria-pressed={active} onClick={() => toggleSeries(s.id)}
                onPointerEnter={() => active && setFocusedId(s.id)} onPointerLeave={() => setFocusedId(null)}
                className={cn("inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs transition-all", active ? "bg-card text-foreground shadow-2xs hover:border-brand/50" : "border-border/60 bg-muted/40 text-muted-foreground opacity-65")}>
                <span className="size-2.5 rounded-full transition-transform" style={{ backgroundColor: s.color, opacity: active ? 1 : 0.35, transform: focusedId === s.id ? "scale(1.25)" : undefined }} />
                <span className="font-medium">{s.name}</span>
                {s.stats.jitter !== null && <span className="tnum text-[10px] text-muted-foreground" title="窗口平均往返抖动 (Jitter)">±{Math.round(s.stats.jitter)}ms</span>}
                {s.stats.loss > 0 && <span className="tnum rounded bg-danger/12 px-1 py-px text-[10px] font-medium text-danger">丢 {s.stats.loss < 1 ? "<1" : s.stats.loss.toFixed(1)}%</span>}
              </Action>
            )
          })}
        </Flow>
      )}
    </div>
  )
}

export interface E2EChartProps { samples: PushCheckSample[]; hours: number; name: string; color?: string }

export function E2EChart({ samples, hours, name, color = "oklch(0.60 0.20 255)" }: E2EChartProps) {
  const { uid, boxRef, width, smooth, setSmooth, connectGaps, setConnectGaps, view } = useLatencyView(samples, hours, 720)
  const { zoomRange, setZoomRange } = view

  const allRows = useMemo(() =>
    samples.map((s) => ({ ...s, ts: s.ts > 0 && s.ts < 1e12 ? s.ts * 1000 : s.ts, val: s.ok && s.ping_ms !== null && Number.isFinite(s.ping_ms) ? s.ping_ms : null })).sort((a, b) => a.ts - b.ts),
    [samples],
  )
  const rows = useMemo(() => clipWindow(allRows, zoomRange), [allRows, zoomRange])
  const height = 256
  const { yScale, failures } = useMemo(() => {
    const failures: number[] = []
    let min = Infinity, max = -Infinity
    for (const { ts, ok, val } of rows) {
      if (!ok) failures.push(ts)
      if (val !== null) {
        min = Math.min(min, val)
        max = Math.max(max, val)
      }
    }
    return { yScale: computeMsScale(min, max, 200, 10, 10), failures }
  }, [rows])
  const {
    minTs, maxTs, spanTs, plotW, baseY, xOf, yOf, axes, activePoint, syncX, flipLeft, drag, dragRect, handlers,
  } = useMillisPlot({ rows, ...view }, width, height, yScale)
  const geo = useMemo(() => buildCurveAndArea(connectGaps ? rows : withGaps(rows), xOf, (r) => ("val" in r && r.val !== null ? yOf(r.val) : null), baseY, smooth, connectGaps), [rows, smooth, connectGaps, plotW, yScale, minTs, spanTs])
  const failedXs = useMemo(() => failures.map(xOf), [failures, minTs, spanTs, plotW])

  if (!rows.length) {
    return <div className="rounded-xl border border-border/60 bg-muted/20 py-10 text-center text-xs text-muted-foreground">该时间窗口暂无端到端响应采样记录</div>
  }

  return (
    <Stack space={2.5}>
      <Flow wrap split className="text-[11px] text-muted-foreground">
        <Flow wrap className="tnum">
          {rows.length > 1 && <span>覆盖 {formatRange(minTs, maxTs)}</span>}
          <span className="hidden sm:inline">· 框选缩放 · 双击还原</span>
          {failedXs.length > 0 && <span className="inline-flex items-center gap-1 text-danger"><span>× 红色标记表示请求失败 ({failedXs.length})</span></span>}
          {zoomRange && <Action onClick={() => setZoomRange(null)} className="rounded-md border border-brand/35 bg-brand/10 px-2 py-0.5 text-[11px] font-medium text-brand hover:bg-brand/18">还原缩放</Action>}
        </Flow>
        <Flow gap={1.5}>
          <ToggleChip checked={smooth} label="平滑曲线" compactPadding onChange={setSmooth} />
          <ToggleChip checked={connectGaps} label="断点连线" compactPadding onChange={setConnectGaps} />
        </Flow>
      </Flow>
      <div ref={boxRef} className="relative w-full select-none">
        {activePoint && syncX !== null && !drag && (
          <div style={flipLeft ? { left: `${PLOT_PAD.l + 10}px` } : { right: `${PLOT_PAD.r + 10}px` }}
            className="pointer-events-none absolute top-2 z-10 max-w-64 rounded-lg border bg-popover/95 px-3 py-2 text-[11px] shadow-lg backdrop-blur-xs">
            <div className="tnum mb-1 font-medium text-muted-foreground">{TIME_FULL.format(activePoint.ts)}</div>
            <Flow split gap={3} className="tnum">
              <span className="inline-flex items-center gap-1.5 text-foreground/85"><span className="size-2 rounded-full" style={{ backgroundColor: activePoint.ok ? color : "var(--danger)" }} />{name}</span>
              <span className={cn("font-semibold", activePoint.ok ? "text-foreground" : "text-danger")}>
                {activePoint.ok ? (activePoint.val !== null ? `${Math.round(activePoint.val)} ms` : "正常") : "请求失败"}
              </span>
            </Flow>
            {activePoint.msg && <div className="mt-1 truncate border-t border-border/50 pt-1 text-[10px] text-muted-foreground">{activePoint.msg}</div>}
          </div>
        )}
        <svg viewBox={`0 0 ${width} ${height}`} className="block h-[256px] w-full cursor-crosshair touch-pan-y overflow-hidden" {...handlers}>
          <defs><AreaGradient id={`grad-e2e-${uid}`} color={color} topOpacity={0.26} baseY={baseY} /></defs>
          {axes}
          {geo.area && <path d={geo.area} fill={`url(#grad-e2e-${uid})`} />}
          {geo.line && <path d={geo.line} fill="none" stroke={color} stroke-width={1.85} stroke-linecap="round" stroke-linejoin="round" />}
          {geo.dots.map((d, i) => <circle key={i} cx={d.x} cy={d.y} r={2.2} fill={color} />)}
          {failedXs.map((fx, i) => <FailCross key={`ef-${i}`} x={fx} y={baseY - 6} half={3} strokeW={1.7} />)}
          <PlotOverlays dragRect={dragRect} syncX={syncX} baseY={baseY} />
          {activePoint && syncX !== null && (
            activePoint.ok
              ? <circle cx={syncX} cy={activePoint.val !== null ? yOf(activePoint.val) : baseY - 6} r={activePoint.val !== null ? 3.8 : 3.5} fill={activePoint.val !== null ? color : "var(--online)"} stroke="var(--card)" stroke-width={1.6} />
              : <circle cx={syncX} cy={baseY - 6} r={4} fill="var(--danger)" fill-opacity={0.25} stroke="var(--danger)" stroke-width={1.4} />
          )}
        </svg>
      </div>
    </Stack>
  )
}
