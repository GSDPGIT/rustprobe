import { Tracks, Action, Flow, Stack } from "@/components/Layout"
import type { ComponentChildren } from "preact"
import { useEffect, useId, useMemo, useState } from "preact/hooks"
import type { MetricPoint } from "@/lib/fleetClient"
import { cn } from "@/lib/classNames"
import { bytes, rate } from "@/lib/readings"
import { axisBytes, axisTop, clipWindow, prepareResources, quarters, RATE_FLOOR, rateAxis, withGaps, type ResourceRow } from "@/lib/plotScales"
import {
  AreaGradient, buildBand, buildCurveAndArea, formatRange,
  linearY, logY, SyncChartCard, TIME_SHORT, useContainerWidth, useTimePlot, type TimeWindow,
} from "./plotKit"

interface ResourceWindow extends TimeWindow<ResourceRow> {
  gapped: ReturnType<typeof withGaps<ResourceRow>>
  connectGaps: boolean
}

const C = {
  cpu: "oklch(0.62 0.19 258)", cpuBand: "oklch(0.62 0.19 258 / 0.14)", steal: "oklch(0.72 0.17 65)",
  temp: "oklch(0.68 0.16 165)", mem: "oklch(0.64 0.19 295)", swap: "oklch(0.68 0.14 210)",
  rx: "oklch(0.68 0.17 160)", tx: "oklch(0.62 0.19 255)", read: "oklch(0.68 0.15 205)",
  write: "oklch(0.70 0.17 55)", disk: "oklch(0.66 0.16 205)", tcp: "oklch(0.60 0.20 255)",
  udp: "oklch(0.62 0.21 300)", procs: "oklch(0.65 0.17 156)", amber: "oklch(0.70 0.18 52)", hot: "oklch(0.65 0.20 25)",
}

function ModePillSwitch<T extends string>({ value, options, onChange }: { value: T; options: readonly [T, string][]; onChange: (next: T) => void }) {
  return (
    <Flow fixed inline align="stretch" gap={0} className="rounded-md bg-muted p-0.5 text-[10px]">
      {options.map(([key, label]) => (
        <Action key={key} onClick={() => onChange(key)}
          className={cn("rounded px-1.5 py-0.5 transition-colors", value === key ? "bg-card font-medium text-foreground shadow-2xs" : "text-muted-foreground")}>{label}</Action>
      ))}
    </Flow>
  )
}

const FocusDot = ({ x, y, fill, r = 3.5 }: { x: number; y: number; fill: string; r?: number }) => (
  <circle cx={x} cy={y} r={r} fill={fill} stroke="var(--card)" stroke-width={1.5} />
)

export interface ResourceChartsProps {
  points: MetricPoint[]; hours: number; memTotal: number; diskTotal: number; compact?: boolean
  syncTs?: number | null; onSyncTsChange?: (ts: number | null) => void
  zoomRange?: [number, number] | null; onZoomRangeChange?: (range: [number, number] | null) => void
  connectGaps?: boolean; onConnectGapsChange?: (v: boolean) => void; showControls?: boolean
  renderExtended?: (window: ResourceWindow) => ComponentChildren
}

export function ResourceCharts({
  points, hours, memTotal, diskTotal, compact = false, syncTs: extSyncTs, onSyncTsChange,
  zoomRange: extZoom, onZoomRangeChange, connectGaps: extGaps, onConnectGapsChange, showControls = !compact, renderExtended,
}: ResourceChartsProps) {
  const uid = useId()
  const [measureRef, panelW] = useContainerWidth(compact ? 380 : 520)
  const [localSync, setLocalSync] = useState<number | null>(null)
  const [localZoom, setLocalZoom] = useState<[number, number] | null>(null)
  const [localGaps, setLocalGaps] = useState(false)
  const [diskView, setDiskView] = useState<"io" | "usage">("io")

  const syncTs = extSyncTs !== undefined ? extSyncTs : localSync, setSyncTs = onSyncTsChange ?? setLocalSync
  const zoomRange = extZoom !== undefined ? extZoom : localZoom, setZoomRange = onZoomRangeChange ?? setLocalZoom
  const connectGaps = extGaps !== undefined ? extGaps : localGaps, setConnectGaps = onConnectGapsChange ?? setLocalGaps

  useEffect(() => { setZoomRange(null) }, [hours, points])

  const { rows: allRows, hasDiskIo, hasExtended } = useMemo(() => prepareResources(points), [points])
  const diskMode = hasDiskIo ? diskView : "usage"
  const rows = useMemo(() => clipWindow(allRows, zoomRange), [allRows, zoomRange])
  const gapped = useMemo(() => connectGaps ? rows : withGaps(rows), [rows, connectGaps])
  const shared = { rows, gapped, hours, zoomRange, setZoomRange, syncTs, setSyncTs, connectGaps }
  const { minTs, maxTs, spanTs, plotW, plotH, baseY, xOf, activePoint: activeRow, activeKey, syncX, panelProps } =
    useTimePlot(shared, panelW, compact ? 128 : 172, { minWidth: 90, ticks: panelW < 420 ? 4 : 6 })
  const yLin = (v: number, top: number) => linearY(v, top, baseY, plotH)
  const yLog = (v: number, dom: [number, number]) => logY(v, dom, baseY, plotH)

  const scales = useMemo(() => {
    let maxCpu = 0, maxMem = memTotal, maxDisk = diskTotal, loNet = Infinity, hiNet = RATE_FLOOR, loIo = Infinity, hiIo = RATE_FLOOR
    for (const r of rows) {
      maxCpu = Math.max(maxCpu, r.cpu_max ?? r.cpu, r.cpu_steal ?? 0)
      maxMem = Math.max(maxMem, r.mem_used); maxDisk = Math.max(maxDisk, r.disk_used)
      loNet = Math.min(loNet, r.rxLift, r.txLift); hiNet = Math.max(hiNet, r.rxMaxLift, r.txMaxLift)
      loIo = Math.min(loIo, r.drLift, r.dwLift); hiIo = Math.max(hiIo, r.drLift, r.dwLift)
    }
    const cpuTop = axisTop(maxCpu, 4, 100), memCap = Math.max(maxMem, 1), diskCap = Math.max(maxDisk, 1)
    return {
      cpu: { top: cpuTop, ticks: quarters(cpuTop) }, mem: { top: memCap, ticks: quarters(memCap) },
      net: rateAxis(loNet, hiNet), io: rateAxis(loIo, hiIo), disk: { top: diskCap, ticks: quarters(diskCap) },
    }
  }, [rows, memTotal, diskTotal])

  const peakNet = useMemo(() => {
    if (!rows.some((r) => r.net_rx_max !== undefined)) return null
    let rx = 0, tx = 0
    for (const r of rows) { rx = Math.max(rx, r.net_rx_max ?? 0); tx = Math.max(tx, r.net_tx_max ?? 0) }
    return { rx, tx }
  }, [rows])

  const geos = useMemo(() => {
    const curve = (fn: (r: (typeof gapped)[number]) => number | null) => buildCurveAndArea(gapped, xOf, fn, baseY, true, connectGaps)
    const band = (fn: (r: (typeof gapped)[number]) => [number, number] | null) => buildBand(gapped, xOf, fn, connectGaps)
    return {
      cpu: {
        main: curve((r) => ("cpu" in r ? yLin(r.cpu, scales.cpu.top) : null)),
        steal: curve((r) => ("cpu" in r && (r.cpu_steal ?? 0) > 0 ? yLin(r.cpu_steal!, scales.cpu.top) : null)),
        band: band((r) => ("cpu" in r && r.cpu_max !== undefined ? [yLin(r.cpu, scales.cpu.top), yLin(r.cpu_max, scales.cpu.top)] : null)),
      },
      mem: {
        main: curve((r) => ("mem_used" in r ? yLin(r.mem_used, scales.mem.top) : null)),
        swap: curve((r) => ("mem_used" in r && (r.swap_used ?? 0) > 0 ? yLin(r.swap_used!, scales.mem.top) : null)),
      },
      net: {
        rx: curve((r) => ("rxLift" in r ? yLog(r.rxLift, scales.net.domain) : null)),
        tx: curve((r) => ("txLift" in r ? yLog(r.txLift, scales.net.domain) : null)),
        rxBand: band((r) => ("rxLift" in r ? [yLog(r.rxLift, scales.net.domain), yLog(r.rxMaxLift, scales.net.domain)] : null)),
        txBand: band((r) => ("txLift" in r ? [yLog(r.txLift, scales.net.domain), yLog(r.txMaxLift, scales.net.domain)] : null)),
      },
      disk: diskMode === "io"
        ? { mode: "io" as const, read: curve((r) => ("drLift" in r ? yLog(r.drLift, scales.io.domain) : null)), write: curve((r) => ("dwLift" in r ? yLog(r.dwLift, scales.io.domain) : null)) }
        : { mode: "usage" as const, used: curve((r) => ("disk_used" in r ? yLin(r.disk_used, scales.disk.top) : null)) },
    }
  }, [gapped, diskMode, scales, plotW, minTs, spanTs, connectGaps])

  const panels = (
    <Stack space={3}>
      {showControls && (
        <Flow wrap split className="px-0.5 text-[11px] text-muted-foreground">
          <Flow wrap className="tnum">
            {rows.length > 1 && <span>覆盖 {formatRange(minTs, maxTs)}</span>}
            <span>· 采样 {rows.length} 个点</span>
            <span className="hidden sm:inline">· 框选缩放 · 双击还原</span>
            {zoomRange && <Action onClick={() => setZoomRange(null)} className="rounded-md border border-brand/35 bg-brand/10 px-2 py-0.5 text-[11px] font-medium text-brand transition-colors hover:bg-brand/18">还原缩放</Action>}
          </Flow>
          <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border bg-muted/45 px-2.5 py-1 text-xs font-medium text-foreground select-none hover:bg-muted">
            <input type="checkbox" checked={connectGaps} onChange={(e) => setConnectGaps((e.target as HTMLInputElement).checked)} className="accent-brand" />断点连线
          </label>
        </Flow>
      )}

      <Tracks gap={4} className="lg:grid-cols-2">
        <SyncChartCard {...panelProps("cpu")} measureRef={measureRef} title="处理器负载 (CPU)"
          readout={activeRow ? `${TIME_SHORT.format(activeRow.ts)} · ${activeRow.cpu.toFixed(1)}%${activeRow.cpu_max ? ` (峰 ${activeRow.cpu_max.toFixed(1)}%)` : ""}${activeRow.cpu_steal ? ` · Steal ${activeRow.cpu_steal.toFixed(1)}%` : ""}${activeRow.temp ? ` · ${activeRow.temp.toFixed(1)}°C` : ""}` : "均值曲线 · 峰值波段 · Steal 监测"}
          yTicks={scales.cpu.ticks.map((t) => ({ y: yLin(t, scales.cpu.top), label: `${Math.round(t)}%` }))}
          tooltip={activeKey === "cpu" && activeRow ? [
            { color: C.cpu, label: "CPU 均值", val: `${activeRow.cpu.toFixed(1)}%` },
            ...(activeRow.cpu_max !== undefined ? [{ color: "oklch(0.62 0.19 258 / 0.5)", label: "区间峰值", val: `${activeRow.cpu_max.toFixed(1)}%` }] : []),
            ...(activeRow.cpu_steal ? [{ color: C.steal, label: "超售 Steal", val: `${activeRow.cpu_steal.toFixed(2)}%` }] : []),
            ...(activeRow.temp ? [{ color: C.temp, label: "核心温度", val: `${activeRow.temp.toFixed(1)}°C` }] : []),
          ] : null}>
          <defs><AreaGradient id={`grad-cpu-${uid}`} color={C.cpu} topOpacity={0.28} baseY={baseY} /></defs>
          {geos.cpu.band && <path d={geos.cpu.band} fill={C.cpuBand} />}
          {geos.cpu.main.area && <path d={geos.cpu.main.area} fill={`url(#grad-cpu-${uid})`} />}
          {geos.cpu.main.line && <path d={geos.cpu.main.line} fill="none" stroke={C.cpu} stroke-width={1.65} />}
          {geos.cpu.steal.line && <path d={geos.cpu.steal.line} fill="none" stroke={C.steal} stroke-width={1.4} stroke-dasharray="3 3" />}
          {geos.cpu.main.dots.map((d, i) => <circle key={i} cx={d.x} cy={d.y} r={2} fill={C.cpu} />)}
          {activeRow && syncX !== null && <FocusDot x={syncX} y={yLin(activeRow.cpu, scales.cpu.top)} fill={C.cpu} />}
        </SyncChartCard>

        <SyncChartCard {...panelProps("mem")} title={`物理内存 · ${bytes(memTotal)}`}
          readout={activeRow ? `${TIME_SHORT.format(activeRow.ts)} · ${bytes(activeRow.mem_used)}${activeRow.swap_used ? ` · Swap ${bytes(activeRow.swap_used)}` : ""}` : "容量封顶比例尺 · 含 Swap 曲线"}
          yTicks={scales.mem.ticks.map((t) => ({ y: yLin(t, scales.mem.top), label: axisBytes(t) }))}
          tooltip={activeKey === "mem" && activeRow ? [
            { color: C.mem, label: "已用内存", val: bytes(activeRow.mem_used) },
            ...(activeRow.swap_used ? [{ color: C.swap, label: "交换分区", val: bytes(activeRow.swap_used) }] : []),
          ] : null}>
          <defs><AreaGradient id={`grad-mem-${uid}`} color={C.mem} topOpacity={0.28} baseY={baseY} /></defs>
          {geos.mem.main.area && <path d={geos.mem.main.area} fill={`url(#grad-mem-${uid})`} />}
          {geos.mem.main.line && <path d={geos.mem.main.line} fill="none" stroke={C.mem} stroke-width={1.65} />}
          {geos.mem.swap.line && <path d={geos.mem.swap.line} fill="none" stroke={C.swap} stroke-width={1.3} stroke-dasharray="3 3" />}
          {geos.mem.main.dots.map((d, i) => <circle key={i} cx={d.x} cy={d.y} r={2} fill={C.mem} />)}
          {activeRow && syncX !== null && <FocusDot x={syncX} y={yLin(activeRow.mem_used, scales.mem.top)} fill={C.mem} />}
        </SyncChartCard>

        <SyncChartCard {...panelProps("net")} title="实时吞吐网速 (对数坐标)"
          readout={activeRow ? `${TIME_SHORT.format(activeRow.ts)} · ↓ ${rate(activeRow.net_rx)} · ↑ ${rate(activeRow.net_tx)}` : peakNet ? `窗口峰值 ↓ ${rate(peakNet.rx)} · ↑ ${rate(peakNet.tx)}` : "下行翠绿 · 上行电光蓝 · 峰值波段"}
          yTicks={scales.net.ticks.map((t) => ({ y: yLog(t, scales.net.domain), label: `${axisBytes(t)}/s` }))}
          tooltip={activeKey === "net" && activeRow ? [
            { color: C.rx, label: "下行吞吐", val: activeRow.net_rx_max !== undefined ? `${rate(activeRow.net_rx)} (峰 ${rate(activeRow.net_rx_max)})` : rate(activeRow.net_rx) },
            { color: C.tx, label: "上行吞吐", val: activeRow.net_tx_max !== undefined ? `${rate(activeRow.net_tx)} (峰 ${rate(activeRow.net_tx_max)})` : rate(activeRow.net_tx) },
          ] : null}>
          <defs>
            <AreaGradient id={`grad-rx-${uid}`} color={C.rx} topOpacity={0.22} baseY={baseY} />
            <AreaGradient id={`grad-tx-${uid}`} color={C.tx} topOpacity={0.2} baseY={baseY} />
          </defs>
          {geos.net.rxBand && <path d={geos.net.rxBand} fill="oklch(0.68 0.17 160 / 0.14)" stroke="oklch(0.68 0.17 160 / 0.45)" stroke-width={0.8} stroke-dasharray="2 2" />}
          {geos.net.txBand && <path d={geos.net.txBand} fill="oklch(0.62 0.19 255 / 0.14)" stroke="oklch(0.62 0.19 255 / 0.45)" stroke-width={0.8} stroke-dasharray="2 2" />}
          {geos.net.rx.area && <path d={geos.net.rx.area} fill={`url(#grad-rx-${uid})`} />}
          {geos.net.tx.area && <path d={geos.net.tx.area} fill={`url(#grad-tx-${uid})`} />}
          {geos.net.rx.line && <path d={geos.net.rx.line} fill="none" stroke={C.rx} stroke-width={1.65} />}
          {geos.net.tx.line && <path d={geos.net.tx.line} fill="none" stroke={C.tx} stroke-width={1.5} />}
          {activeRow && syncX !== null && (<><FocusDot x={syncX} y={yLog(activeRow.rxLift, scales.net.domain)} fill={C.rx} /><FocusDot x={syncX} y={yLog(activeRow.txLift, scales.net.domain)} fill={C.tx} /></>)}
        </SyncChartCard>

        <SyncChartCard {...panelProps("disk")} title={diskMode === "io" ? "磁盘读写吞吐 (I/O)" : `存储空间占用 · ${bytes(diskTotal)}`}
          readout={activeRow ? (diskMode === "io" ? `${TIME_SHORT.format(activeRow.ts)} · 读 ${rate(activeRow.disk_read ?? 0)} · 写 ${rate(activeRow.disk_write ?? 0)}` : `${TIME_SHORT.format(activeRow.ts)} · 已用 ${bytes(activeRow.disk_used)}`) : (diskMode === "io" ? "块设备物理读取与写入吞吐速率" : "总存储空间占用趋势")}
          headerExtra={hasDiskIo ? <ModePillSwitch value={diskMode} options={[["io", "读写 I/O"], ["usage", "空间占用"]]} onChange={setDiskView} /> : null}
          yTicks={diskMode === "io" ? scales.io.ticks.map((t) => ({ y: yLog(t, scales.io.domain), label: `${axisBytes(t)}/s` })) : scales.disk.ticks.map((t) => ({ y: yLin(t, scales.disk.top), label: axisBytes(t) }))}
          tooltip={activeKey === "disk" && activeRow ? (diskMode === "io" ? [{ color: C.read, label: "读取速率", val: rate(activeRow.disk_read ?? 0) }, { color: C.write, label: "写入速率", val: rate(activeRow.disk_write ?? 0) }] : [{ color: C.disk, label: "已用空间", val: bytes(activeRow.disk_used) }]) : null}>
          <defs><AreaGradient id={`grad-disk-${uid}`} color={C.disk} topOpacity={0.26} baseY={baseY} /></defs>
          {geos.disk.mode === "io" ? (
            <>
              {geos.disk.read.area && <path d={geos.disk.read.area} fill={`url(#grad-disk-${uid})`} />}
              {geos.disk.read.line && <path d={geos.disk.read.line} fill="none" stroke={C.read} stroke-width={1.6} />}
              {geos.disk.write.line && <path d={geos.disk.write.line} fill="none" stroke={C.write} stroke-width={1.5} />}
              {activeRow && syncX !== null && (<><FocusDot x={syncX} y={yLog(activeRow.drLift, scales.io.domain)} fill={C.read} /><FocusDot x={syncX} y={yLog(activeRow.dwLift, scales.io.domain)} fill={C.write} /></>)}
            </>
          ) : (
            <>
              {geos.disk.used.area && <path d={geos.disk.used.area} fill={`url(#grad-disk-${uid})`} />}
              {geos.disk.used.line && <path d={geos.disk.used.line} fill="none" stroke={C.disk} stroke-width={1.65} />}
              {activeRow && syncX !== null && <FocusDot x={syncX} y={yLin(activeRow.disk_used, scales.disk.top)} fill={C.disk} />}
            </>
          )}
        </SyncChartCard>
      </Tracks>
    </Stack>
  )
  return <>{panels}{hasExtended && renderExtended?.(shared)}</>
}

export function ExtendedResourceCharts({ window, swapTotal = 0 }: { window: ResourceWindow; swapTotal?: number }) {
  const uid = useId()
  const [measureRef, panelW] = useContainerWidth(380)
  const [thirdTab, setThirdTab] = useState<"swap" | "temp">("swap")
  const { rows, gapped, connectGaps } = window
  const hasTemp = useMemo(() => rows.some((r) => (r.temp ?? 0) > 0), [rows])
  const hasSwap = useMemo(() => swapTotal > 0 || rows.some((r) => (r.swap_used ?? 0) > 0), [rows, swapTotal])
  const thirdMode = hasSwap && hasTemp ? thirdTab : hasTemp ? "temp" : hasSwap ? "swap" : "steal"

  const { minTs, spanTs, plotW, plotH, baseY, xOf, activePoint: activeRow, activeKey, syncX, panelProps } =
    useTimePlot(window, panelW, 154, { minWidth: 90, ticks: panelW < 360 ? 3 : 5 })
  const yLin = (v: number, top: number) => linearY(v, Math.max(top, 1), baseY, plotH)

  const scales = useMemo(() => {
    let maxConn = 0, maxProcs = 0, maxSwap = 0, maxTemp = 0, maxSteal = 0
    for (const r of rows) {
      maxConn = Math.max(maxConn, r.tcp ?? 0, r.udp ?? 0); maxProcs = Math.max(maxProcs, r.procs ?? 0)
      maxSwap = Math.max(maxSwap, r.swap_used ?? 0); maxTemp = Math.max(maxTemp, r.temp ?? 0)
      maxSteal = Math.max(maxSteal, r.cpu_max ?? r.cpu, r.cpu_steal ?? 0)
    }
    const mk = (top: number) => ({ top, ticks: quarters(top) })
    return {
      conn: mk(axisTop(maxConn, 8, Math.max(maxConn * 1.25, 16))),
      procs: mk(axisTop(maxProcs, 20, Math.max(maxProcs * 1.25, 40))),
      swap: mk(Math.max(swapTotal, maxSwap, 1024 ** 2)),
      temp: mk(axisTop(maxTemp, 40, Math.max(100, Math.ceil(maxTemp / 10) * 10))),
      steal: mk(axisTop(maxSteal, 8, 100)),
    }
  }, [rows, swapTotal])

  const geos = useMemo(() => {
    const curve = (fn: (r: (typeof gapped)[number]) => number | null) => buildCurveAndArea(gapped, xOf, fn, baseY, true, connectGaps)
    const third = thirdMode === "swap"
      ? { primary: curve((r) => ("swap_used" in r ? yLin(r.swap_used ?? 0, scales.swap.top) : null)), secondary: null }
      : thirdMode === "temp"
        ? { primary: curve((r) => ("temp" in r && (r.temp ?? 0) > 0 ? yLin(r.temp!, scales.temp.top) : null)), secondary: null }
        : { primary: curve((r) => ("cpu" in r ? yLin(r.cpu_max ?? r.cpu, scales.steal.top) : null)), secondary: curve((r) => ("cpu_steal" in r && (r.cpu_steal ?? 0) > 0 ? yLin(r.cpu_steal!, scales.steal.top) : null)) }
    return {
      tcp: curve((r) => ("tcp" in r && r.tcp !== undefined ? yLin(r.tcp, scales.conn.top) : null)),
      udp: curve((r) => ("udp" in r && r.udp !== undefined ? yLin(r.udp, scales.conn.top) : null)),
      procs: curve((r) => ("procs" in r && r.procs !== undefined ? yLin(r.procs, scales.procs.top) : null)),
      third,
    }
  }, [gapped, thirdMode, scales, plotW, minTs, spanTs, connectGaps])

  const thirdStroke = thirdMode === "temp" ? C.hot : C.amber
  return (
    <Tracks gap={4} className="lg:grid-cols-3">
      <SyncChartCard {...panelProps("conn")} measureRef={measureRef} title="网络连接数 (TCP / UDP)"
        readout={activeRow ? `${TIME_SHORT.format(activeRow.ts)} · TCP ${activeRow.tcp ?? 0} · UDP ${activeRow.udp ?? 0}` : "TCP 蓝线 · UDP 紫线"}
        yTicks={scales.conn.ticks.map((t) => ({ y: yLin(t, scales.conn.top), label: `${Math.round(t)}` }))}
        tooltip={activeKey === "conn" && activeRow ? [{ color: C.tcp, label: "TCP 连接", val: `${activeRow.tcp ?? 0}` }, { color: C.udp, label: "UDP 连接", val: `${activeRow.udp ?? 0}` }] : null}>
        <defs><AreaGradient id={`grad-tcp-${uid}`} color={C.tcp} topOpacity={0.22} baseY={baseY} /></defs>
        {geos.tcp.area && <path d={geos.tcp.area} fill={`url(#grad-tcp-${uid})`} />}
        {geos.tcp.line && <path d={geos.tcp.line} fill="none" stroke={C.tcp} stroke-width={1.6} />}
        {geos.udp.line && <path d={geos.udp.line} fill="none" stroke={C.udp} stroke-width={1.45} />}
        {activeRow && syncX !== null && (<>{activeRow.tcp !== undefined && <FocusDot x={syncX} y={yLin(activeRow.tcp, scales.conn.top)} fill={C.tcp} r={3.2} />}{activeRow.udp !== undefined && <FocusDot x={syncX} y={yLin(activeRow.udp, scales.conn.top)} fill={C.udp} r={3.2} />}</>)}
      </SyncChartCard>

      <SyncChartCard {...panelProps("procs")} title="活跃进程数 (Procs)"
        readout={activeRow ? `${TIME_SHORT.format(activeRow.ts)} · ${activeRow.procs ?? 0} 个进程` : "系统活跃进程与线程数趋势"}
        yTicks={scales.procs.ticks.map((t) => ({ y: yLin(t, scales.procs.top), label: `${Math.round(t)}` }))}
        tooltip={activeKey === "procs" && activeRow ? [{ color: C.procs, label: "活跃进程", val: `${activeRow.procs ?? 0}` }] : null}>
        <defs><AreaGradient id={`grad-procs-${uid}`} color={C.procs} topOpacity={0.24} baseY={baseY} /></defs>
        {geos.procs.area && <path d={geos.procs.area} fill={`url(#grad-procs-${uid})`} />}
        {geos.procs.line && <path d={geos.procs.line} fill="none" stroke={C.procs} stroke-width={1.6} />}
        {activeRow && syncX !== null && activeRow.procs !== undefined && <FocusDot x={syncX} y={yLin(activeRow.procs, scales.procs.top)} fill={C.procs} r={3.2} />}
      </SyncChartCard>

      <SyncChartCard {...panelProps("third")}
        title={thirdMode === "swap" ? `Swap 交换区使用${swapTotal > 0 ? ` · ${bytes(swapTotal)}` : ""}` : thirdMode === "temp" ? "核心温度趋势 (°C)" : "CPU 峰值与超售趋势"}
        readout={activeRow
          ? (thirdMode === "swap" ? `${TIME_SHORT.format(activeRow.ts)} · Swap ${bytes(activeRow.swap_used ?? 0)}${activeRow.temp ? ` · ${activeRow.temp.toFixed(1)}°C` : ""}`
            : thirdMode === "temp" ? `${TIME_SHORT.format(activeRow.ts)} · ${activeRow.temp ? `${activeRow.temp.toFixed(1)}°C` : "—"}`
            : `${TIME_SHORT.format(activeRow.ts)} · 峰 ${(activeRow.cpu_max ?? activeRow.cpu).toFixed(1)}%${activeRow.cpu_steal ? ` · Steal ${activeRow.cpu_steal.toFixed(1)}%` : ""}`)
          : (thirdMode === "swap" ? "交换空间占用历史趋势" : thirdMode === "temp" ? "传感器核心温度变化" : "CPU 区间峰值与 Steal 趋势")}
        headerExtra={hasSwap && hasTemp ? <ModePillSwitch value={thirdMode as "swap" | "temp"} options={[["swap", "Swap"], ["temp", "温度"]]} onChange={setThirdTab} /> : null}
        yTicks={thirdMode === "swap" ? scales.swap.ticks.map((t) => ({ y: yLin(t, scales.swap.top), label: axisBytes(t) })) : thirdMode === "temp" ? scales.temp.ticks.map((t) => ({ y: yLin(t, scales.temp.top), label: `${Math.round(t)}°C` })) : scales.steal.ticks.map((t) => ({ y: yLin(t, scales.steal.top), label: `${Math.round(t)}%` }))}
        tooltip={activeKey === "third" && activeRow ? (
          thirdMode === "swap" ? [{ color: C.amber, label: "Swap 已用", val: bytes(activeRow.swap_used ?? 0) }, ...(activeRow.temp ? [{ color: C.hot, label: "核心温度", val: `${activeRow.temp.toFixed(1)}°C` }] : [])]
            : thirdMode === "temp" ? [{ color: C.hot, label: "核心温度", val: activeRow.temp ? `${activeRow.temp.toFixed(1)}°C` : "—" }, ...(activeRow.swap_used ? [{ color: C.amber, label: "Swap 已用", val: bytes(activeRow.swap_used) }] : [])]
            : [{ color: C.amber, label: "CPU 峰值", val: `${(activeRow.cpu_max ?? activeRow.cpu).toFixed(1)}%` }, ...(activeRow.cpu_steal !== undefined ? [{ color: C.hot, label: "Steal 超售", val: `${activeRow.cpu_steal.toFixed(2)}%` }] : [])]
        ) : null}>
        <defs><AreaGradient id={`grad-ext3-${uid}`} color={thirdStroke} topOpacity={0.24} baseY={baseY} /></defs>
        {geos.third.primary.area && <path d={geos.third.primary.area} fill={`url(#grad-ext3-${uid})`} />}
        {geos.third.primary.line && <path d={geos.third.primary.line} fill="none" stroke={thirdStroke} stroke-width={1.6} />}
        {geos.third.secondary?.line && <path d={geos.third.secondary.line} fill="none" stroke={C.hot} stroke-width={1.35} stroke-dasharray="3 3" />}
        {activeRow && syncX !== null && (thirdMode !== "temp" || (activeRow.temp ?? 0) > 0) && (
          <FocusDot x={syncX} y={thirdMode === "swap" ? yLin(activeRow.swap_used ?? 0, scales.swap.top) : thirdMode === "temp" ? yLin(activeRow.temp ?? 0, scales.temp.top) : yLin(activeRow.cpu_max ?? activeRow.cpu, scales.steal.top)} fill={thirdStroke} r={3.2} />
        )}
      </SyncChartCard>
    </Tracks>
  )
}
