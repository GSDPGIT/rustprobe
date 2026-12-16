import { SettingsSection, Flow, Columns, Stack } from "@/components/ui/layout"
import { Badge, Button } from "@/components/ui"
import { useResource } from "@/lib/useCollection"
import { DialogFrame } from "@/components/ui/ModalFrame"
import { memo, useCallback, useState } from "react"
import { Activity, Cpu, Lock, MemoryStick, Network, RefreshCw, ShieldAlert, Sparkles, Terminal, Thermometer, XIcon } from "lucide-react"
import { Dialog as DialogPrimitive } from "radix-ui"
import { Segments } from "@/components/FieldKit"
import { CountryBadge } from "@/components/RegionFlag"
import { nameText } from "@/components/ScopePickers"
import { chartFrame, TrendChart } from "@/components/TrendChart"
import { api, fetchLatencyMatrix, normalizePingSeries, reprobeNode, type LatencyMatrixResponse, type MetricPoint, type Node, type NodeMetricsResponse, type PingSeries } from "@/lib/controlClient"
import { savedNotice, useDialogSave } from "@/lib/useDialogSave"
import { bytes, rate, uptime } from "@/lib/displayUnits"
import { ContainersSection, DiskList, GpuSection, HomelabSection, NodeBadgeSection, RoutesAndUnlocksSection, SecurityPostureSection, ServicesSection, SmartSection, UptimeStrip } from "./DrawerSections"
import { levelTextClass, StatusPill, UsageBar } from "./fleetUi"

type SpanKey = "1h" | "6h" | "24h" | "7d"
const SPANS: readonly { key: SpanKey; label: string; hours: number; points: number }[] = [
  { key: "1h", label: "1 小时", hours: 1, points: 120 }, { key: "6h", label: "6 小时", hours: 6, points: 360 },
  { key: "24h", label: "24 小时", hours: 24, points: 360 }, { key: "7d", label: "7 天", hours: 168, points: 336 },
]
const SPAN_OPTS = SPANS.map(({ key, label }) => ({ key, label }))
const LINE_PALETTE = ["#3b82f6", "#10b981", "#f59e0b", "#8b5cf6", "#f43f5e", "#06b6d4"]

function assemblePingPlot(tracks: PingSeries[]) {
  if (!tracks.length) return null
  const tsSet = new Set<number>()
  const parsed = tracks.map((s) => {
    const byT = new Map<number, number | null>()
    for (const pt of s.points ?? s.records ?? []) {
      const v = pt.latency ?? pt.avg ?? pt.ms ?? null
      tsSet.add(pt.ts)
      byT.set(pt.ts, v !== null && v >= 0 ? v : null)
    }
    return { name: s.name, byT }
  })
  const ts = [...tsSet].sort((a, b) => a - b)
  return ts.length ? { ts, series: parsed.map((r, i) => ({ label: r.name, color: LINE_PALETTE[i % LINE_PALETTE.length], values: ts.map((t) => r.byT.get(t) ?? null) })) } : null
}

const MetricTile = ({ icon: Icon, label, compact, reading, children }: React.PropsWithChildren<{
  icon: typeof Cpu; label: string; compact?: boolean; reading: React.ReactNode
}>) => (
  <Stack space={compact ? 1.5 : 2} className={chartFrame}>
    <Flow split gap={0} className="text-xs">
      <span className="flex items-center gap-1.5 font-medium text-muted-foreground"><Icon className="size-3.5" /> {label}</span>
      {reading}
    </Flow>
    {children}
  </Stack>
)

const cpuDetails = ({ load, cpu_steal: steal, cpu_iowait: wait }: NonNullable<Node["metrics"]>) => (
  <Flow wrap align="stretch" gap={0} className="tnum gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
    <span>负载 {load.map(n => n.toFixed(2)).join(" / ")}</span>
    {steal !== undefined && <span className={levelTextClass(steal, 10, 25)}>超售 Steal {steal.toFixed(1)}%</span>}
    {wait !== undefined && <span>IOWait {wait.toFixed(1)}%</span>}
  </Flow>
)

export function FleetDetailDrawer(p: { nodeId: number; initialNode: Node; nodes: Node[]; site: string; onOpenOps?: (node: Node) => void; onRefresh?: () => void; onClose: () => void }) {
  const node = p.nodes.find((n) => n.id === p.nodeId) ?? p.initialNode
  const { metrics: m, mute_until: until = 0 } = node
  const nowSec = Math.floor(Date.now() / 1000)
  const muteLeft = Math.max(0, (until ?? 0) - nowSec)

  const [probing, probe] = useDialogSave()
  const memCap = m?.mem_total || node.mem_total || 0
  const swapCap = m?.swap_total || node.swap_total || 0
  const occupied = (bytes: number | undefined, capacity: number) =>
    bytes !== undefined && capacity > 0 ? Math.min(100, (bytes / capacity) * 100) : 0
  const memPct = occupied(m?.mem_used, memCap)
  const swapPct = occupied(m?.swap_used, swapCap)

  const doReprobe = () => probe(async () => {
    const r = await reprobeNode(node.id)
    savedNotice(`重测已触发：${[r.ip_rir_country ? `归属 ${r.ip_rir_country}` : "已刷新归属", r.agent_notified ? "已通知 Agent 立即重测路由与解锁" : "节点离线或未推送"].join(" · ")}`)
    p.onRefresh?.()
  })

  const hostLine = [node.os, node.kernel, node.arch, node.virt, node.agent_version && `Agent v${node.agent_version}`, m?.uptime ? `运行 ${uptime(m.uptime)}` : null].filter(Boolean).join(" · ") || "尚未收到系统规格上报"

  return (
    <DialogFrame drawer preventAutoFocus onClose={p.onClose} className="fixed inset-y-0 right-0 z-50 flex h-dvh w-full max-w-2xl flex-col border-l bg-background shadow-2xl duration-200 outline-none data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right data-[state=open]:animate-in data-[state=open]:slide-in-from-right">
      <Flow split align="start" gap={4} className="border-b px-6 py-4">
        <Stack space={1.5} className="min-w-0">
          <Flow wrap>
            <DialogPrimitive.Title className="text-base font-semibold">{nameText(node.name)}</DialogPrimitive.Title>
            {node.country && <CountryBadge code={node.country} pinned={Boolean(node.country_pin)} />}
            <Badge variant={node.online ? "default" : "secondary"} className="font-normal">{node.online ? "在线" : "离线"}</Badge>
            {muteLeft > 0 && <StatusPill tone="info" className="tnum text-xs">维护中 · 剩 {uptime(muteLeft)}</StatusPill>}
            {!node.public && <Badge variant="outline" className="font-normal">私有节点</Badge>}
            {node.group && <Badge variant="secondary" className="font-normal">{node.group}</Badge>}
          </Flow>
          <DialogPrimitive.Description className="tnum text-xs text-muted-foreground">{hostLine}</DialogPrimitive.Description>
        </Stack>
        <Flow fixed gap={1}>
          {p.onOpenOps && <Button size="xs" variant="outline" disabled={probing} onClick={doReprobe} title="立即重测该节点的原生 IP 归属与流媒体/AI 解锁状态"><Sparkles className={`size-3.5 ${probing ? "animate-pulse" : ""}`} />{probing ? "重测中…" : "重测 IP/解锁"}</Button>}
          {p.onOpenOps && node.online && <Button size="xs" variant="outline" onClick={() => p.onOpenOps!(node)} title="打开零信任安全轻运维"><Terminal className="size-3.5" /> 轻运维</Button>}
          <DialogPrimitive.Close aria-label="关闭监控抽屉" className="rounded-md p-1.5 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"><XIcon className="size-4" /></DialogPrimitive.Close>
        </Flow>
      </Flow>

      <Stack space={5} className="min-h-0 flex-1 overflow-y-auto px-6 py-5 [scrollbar-gutter:stable]">
        <UptimeStrip node={node} />
        <section className="grid gap-3 sm:grid-cols-2">
          <MetricTile icon={Cpu} label="CPU 处理器" reading={
            <Flow className="tnum">
              {m?.temp !== undefined && m.temp > 0 && <span className={`inline-flex items-center gap-0.5 font-medium ${levelTextClass(m.temp, 72, 85)}`}><Thermometer className="size-3" />{m.temp.toFixed(1)}°C</span>}
              <span className={`text-sm font-semibold ${m ? levelTextClass(m.cpu, 75, 90) : ""}`}>{m ? `${m.cpu.toFixed(1)}%` : "—"}</span>
            </Flow>
          }>
            {m && <UsageBar percent={m.cpu} warn={75} crit={90} />}
            <div className="truncate text-xs text-muted-foreground" title={node.cpu_name}>{node.cpu_name || "未知型号"}{node.cpu_cores > 0 && <span className="tnum"> · {node.cpu_cores} 核</span>}</div>
            {m && cpuDetails(m)}
          </MetricTile>

          <MetricTile icon={MemoryStick} label="内存与交换分区" reading={
            <span className={`tnum text-sm font-semibold ${m ? levelTextClass(memPct, 80, 92) : ""}`}>{m && memCap > 0 ? `${memPct.toFixed(1)}%` : "—"}</span>
          }>
            {m && memCap > 0 && <UsageBar percent={memPct} warn={80} crit={92} />}
            <div className="tnum text-xs text-muted-foreground">{m ? `${bytes(m.mem_used)} / ${bytes(memCap)}` : bytes(memCap)}{m?.mem_cached !== undefined && m.mem_cached > 0 && `（缓存 ${bytes(m.mem_cached)}）`}</div>
            <Flow wrap split className="tnum text-[11px] text-muted-foreground">
              <span>Swap：{swapCap > 0 ? `${m ? bytes(m.swap_used) : "0 B"} / ${bytes(swapCap)} (${swapPct.toFixed(0)}%)` : "未启用"}</span>
              {(m?.oom_kills ?? 0) > 0 && <span className="inline-flex items-center gap-0.5 font-medium text-over"><ShieldAlert className="size-3" /> OOM {m!.oom_kills} 次</span>}
            </Flow>
          </MetricTile>

          <MetricTile icon={Network} label="实时网络与流量" compact reading={
            m && <span className="tnum text-xs font-medium">↑ {rate(m.net_tx)} · ↓ {rate(m.net_rx)}</span>
          }>
            <div className="tnum text-xs text-muted-foreground">本期：↑ {bytes(node.month_tx, undefined, node.traffic_base)} · ↓ {bytes(node.month_rx, undefined, node.traffic_base)}</div>
            <div className="tnum text-[11px] text-muted-foreground">累计：↑ {bytes(node.total_tx, undefined, node.traffic_base)} · ↓ {bytes(node.total_rx, undefined, node.traffic_base)}</div>
          </MetricTile>

          <MetricTile icon={Activity} label="连接数与磁盘吞吐" compact reading={
            m && <span className="tnum text-xs font-medium">进程 {m.procs}</span>
          }>
            <div className="tnum text-xs text-muted-foreground">{m ? `活跃连接：TCP ${m.tcp} · UDP ${m.udp}` : "节点当前离线"}</div>
            <div className="tnum text-[11px] text-muted-foreground">{m && (m.disk_read !== undefined || m.disk_write !== undefined) ? `块设备 IO：读 ${rate(m.disk_read ?? 0)} · 写 ${rate(m.disk_write ?? 0)}` : `上报周期：${node.interval ? `${node.interval} 秒` : "默认"}`}</div>
          </MetricTile>
        </section>

        <ServicesSection services={m?.services} />
        <SecurityPostureSection netDiag={node.net_diag} rblHits={node.rbl_hits} sshFailed={m?.ssh_failed} sshStatus={m?.ssh_status} />
        <HomelabSection pve={m?.pve} zfs={m?.zfs} ups={m?.ups} />
        <RoutesAndUnlocksSection routes={m?.routes} unlocks={m?.unlocks} />
        <GpuSection gpus={m?.gpus} />
        <DiskList disks={m?.disks} totalUsed={m?.disk_used ?? 0} totalSize={m?.disk_total || node.disk_total || 0} />
        <SmartSection smart={m?.smart} />
        <ContainersSection containers={m?.containers} running={m?.containers_running} total={m?.containers_total} />
        <NodeBadgeSection node={node} site={p.site} />

        <NodeHistory nodeId={node.id} {...{ memCap, swapCap }} />
      </Stack>
    </DialogFrame>
  )
}

// Live node updates do not invalidate the selected history window.
type HistoryProps = { nodeId: number; memCap: number; swapCap: number }
type SeriesSnapshot = { rows: MetricPoint[]; pingPlot: ReturnType<typeof assemblePingPlot>; mat: LatencyMatrixResponse | null }

const NodeHistory = memo(function NodeHistory({ nodeId, memCap, swapCap }: HistoryProps) {
  const [query, select] = useState({ span: SPANS[2] })
  const { span } = query
  const refreshCharts = () => select({ span })
  const loadSeries = useCallback(async (): Promise<SeriesSnapshot> => {
    const { hours, points } = query.span
    const [data, mat] = await Promise.all([
      api<NodeMetricsResponse>(`/nodes/${nodeId}/metrics?hours=${hours}&points=${points}`),
      fetchLatencyMatrix(hours).catch(() => null),
    ])
    const rows = Array.isArray(data.metrics) ? data.metrics : []
    return { rows, pingPlot: assemblePingPlot(normalizePingSeries(data)), mat }
  }, [nodeId, query])
  const { data, error, pending: loading } = useResource(loadSeries)
  const err = loading ? undefined : error?.message
  const { rows, pingPlot, mat } = data ?? { rows: [], pingPlot: null, mat: null }
  const tsList = rows.map(r => r.ts)
  const hasSteal = rows.some(r => (r.cpu_steal ?? 0) > 0.05)
  const peakTemp = rows.reduce((hi, r) => Math.max(hi, r.temp || 0), 0)
  const matRow = mat?.nodes.find(r => r.node_id === nodeId)
  const matTasks = (mat?.tasks ?? []).flatMap(task => {
    const cell = matRow?.cells[String(task.id)]
    return cell === undefined ? [] : [{ ...task, cell }]
  })
  return (
    <SettingsSection divided>
      <Flow wrap split>
        <h3 className="text-sm font-medium">历史趋势曲线</h3>
        <Flow>
          <Segments label="时间范围" value={span.key} onPick={key => { if (key !== span.key) select({ span: SPANS.find(s => s.key === key) ?? SPANS[2] }) }} options={SPAN_OPTS} />
          <Button variant="ghost" size="icon" className="size-8" disabled={loading} onClick={refreshCharts} title="刷新历史数据" aria-label="刷新历史数据"><RefreshCw className={`size-3.5 ${loading ? "animate-spin" : ""}`} /></Button>
        </Flow>
      </Flow>
      {err && <p className="text-xs text-destructive">读取历史数据失败：{err}</p>}
      <Stack space={3}>
        <TrendChart title="CPU 使用率" subtitle={peakTemp > 0 ? `最高温度 ${peakTemp.toFixed(1)}°C` : undefined} timestamps={tsList} hours={span.hours} fixedMax={100} formatValue={(v) => `${v.toFixed(1)}%`} series={[{ label: "CPU", color: "#3b82f6", fill: true, values: rows.map((r) => r.cpu) }, ...(hasSteal ? [{ label: "Steal", color: "#f59e0b", values: rows.map((r) => r.cpu_steal ?? 0) }] : [])]} />
        <TrendChart title="内存占用" subtitle={memCap > 0 ? `总量 ${bytes(memCap)}` : undefined} timestamps={tsList} hours={span.hours} fixedMax={memCap > 0 ? 100 : undefined} formatValue={(v) => (memCap > 0 ? `${v.toFixed(1)}%` : bytes(v))} series={[{ label: "内存", color: "#8b5cf6", fill: true, values: rows.map((r) => (memCap > 0 ? Math.min(100, (r.mem_used / memCap) * 100) : r.mem_used)) }, ...(swapCap > 0 ? [{ label: "Swap", color: "#64748b", values: rows.map((r) => Math.min(100, (r.swap_used / swapCap) * 100)) }] : [])]} />
        <TrendChart title="网络吞吐速率" timestamps={tsList} hours={span.hours} formatValue={(v) => rate(v)} series={[{ label: "下行", color: "#06b6d4", fill: true, values: rows.map((r) => r.net_rx) }, { label: "上行", color: "#10b981", fill: true, values: rows.map((r) => r.net_tx) }]} />
        {pingPlot && <TrendChart title="探测延迟曲线" timestamps={pingPlot.ts} hours={span.hours} formatValue={(v) => `${Math.round(v)} ms`} series={pingPlot.series} />}
        {matTasks.length > 0 && (
          <div className={chartFrame}>
            <h4 className="mb-2.5 text-xs font-medium">服务拨测与三网延迟（近 {span.label}）</h4>
            <Columns gap={2}>
              {matTasks.map(({ cell: c, ...t }) => {
                const jit = c.jitter ?? t.last_jitter ?? null
                const hasDetails = t.last_status !== null || t.cert_days !== null
                const lossCls = c.loss >= 10 ? "text-over font-medium" : c.loss > 0 ? "text-near" : ""
                return (
                  <Flow split key={t.id} className="rounded-lg border bg-background/60 px-3 py-2 text-xs">
                    <Stack space={0.5} className="min-w-0">
                      <Flow gap={1.5}><Badge variant="outline" className="px-1 py-0 text-[10px] font-normal uppercase">{t.kind}</Badge><span className="truncate font-medium">{t.name}</span></Flow>
                      {hasDetails && (
                        <Flow className="tnum text-[11px] text-muted-foreground">
                          {t.last_status !== null && <span>HTTP {t.last_status}</span>}
                          {t.cert_days !== null && <span className={t.cert_days < 7 ? "text-over" : t.cert_days < 14 ? "text-near" : ""}><Lock className="mr-0.5 inline size-2.5" />{t.cert_days < 0 ? `过期 ${Math.abs(t.cert_days)}天` : `${t.cert_days}天`}</span>}
                        </Flow>
                      )}
                    </Stack>
                    <div className="tnum shrink-0 text-right">
                      <div className="font-medium">{c.latest !== null && c.latest >= 0 ? `${Math.round(c.latest)} ms` : "超时"}{jit !== null && jit >= 0 && <span className="ml-1 text-[11px] font-normal text-muted-foreground">±{Math.round(jit)}ms</span>}</div>
                      <div className="text-[11px] text-muted-foreground">均 {c.avg !== null ? `${Math.round(c.avg)}ms` : "—"} · <span className={lossCls}>丢包 {c.loss.toFixed(1)}%</span></div>
                    </div>
                  </Flow>
                )
              })}
            </Columns>
          </div>
        )}
      </Stack>
    </SettingsSection>
  )
})
