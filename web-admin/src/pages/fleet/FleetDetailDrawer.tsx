import { useCallback, useEffect, useMemo, useState } from "react"
import { Activity, Cpu, Lock, MemoryStick, Network, RefreshCw, ShieldAlert, Sparkles, Terminal, Thermometer, XIcon } from "lucide-react"
import { Dialog as DialogPrimitive } from "radix-ui"
import { toast } from "sonner"
import { Segments } from "@/components/common"
import { CountryBadge } from "@/components/Flag"
import { nameText } from "@/components/pickers"
import { TrendChart } from "@/components/TrendChart"
import { Badge, Button, Columns, Row, Stack } from "@/components/ui"
import { api, fetchLatencyMatrix, normalizePingSeries, reprobeNode, type LatencyMatrixResponse, type MetricPoint, type Node, type NodeMetricsResponse, type PingSeries } from "@/lib/api"
import { bytes, rate, uptime } from "@/lib/format"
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
  if (!ts.length) return null
  return { ts, series: parsed.map((r, i) => ({ label: r.name, color: LINE_PALETTE[i % LINE_PALETTE.length], values: ts.map((t) => r.byT.get(t) ?? null) })) }
}

export function FleetDetailDrawer(p: { nodeId: number; initialNode: Node; nodes: Node[]; site: string; onOpenOps?: (node: Node) => void; onRefresh?: () => void; onClose: () => void }) {
  const node = p.nodes.find((n) => n.id === p.nodeId) ?? p.initialNode
  const m = node.metrics
  const nowSec = Math.floor(Date.now() / 1000)
  const muteLeft = (node.mute_until ?? 0) > nowSec ? (node.mute_until ?? 0) - nowSec : 0

  const [spanKey, setSpanKey] = useState<SpanKey>("24h")
  const [probing, setProbing] = useState(false)
  const [rows, setRows] = useState<MetricPoint[]>([])
  const [pings, setPings] = useState<PingSeries[]>([])
  const [mat, setMat] = useState<LatencyMatrixResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [err, setErr] = useState("")
  const [tick, setTick] = useState(0)
  const span = SPANS.find((s) => s.key === spanKey) ?? SPANS[2]

  const pickSpan = useCallback((k: SpanKey) => { setSpanKey(k); setLoading(true); setErr("") }, [])
  const refreshCharts = useCallback(() => { setLoading(true); setErr(""); setTick((n) => n + 1) }, [])

  useEffect(() => {
    let gone = false
    Promise.all([
      api<NodeMetricsResponse>(`/nodes/${p.nodeId}/metrics?hours=${span.hours}&points=${span.points}`),
      fetchLatencyMatrix(span.hours).catch(() => null),
    ]).then(([h, l]) => {
      if (gone) return
      setRows(Array.isArray(h.metrics) ? h.metrics : []); setPings(normalizePingSeries(h)); setMat(l); setErr("")
    }).catch((e: Error) => !gone && setErr(e.message)).finally(() => !gone && setLoading(false))
    return () => { gone = true }
  }, [p.nodeId, span, tick])

  const tsList = useMemo(() => rows.map((r) => r.ts), [rows])
  const hasSteal = useMemo(() => rows.some((r) => (r.cpu_steal ?? 0) > 0.05), [rows])
  const peakTemp = useMemo(() => rows.reduce((hi, r) => (r.temp && r.temp > hi ? r.temp : hi), 0), [rows])
  const pingPlot = useMemo(() => assemblePingPlot(pings), [pings])

  const memCap = m?.mem_total || node.mem_total || 0
  const swapCap = m?.swap_total || node.swap_total || 0
  const memPct = m && memCap > 0 ? Math.min(100, (m.mem_used / memCap) * 100) : 0
  const swapPct = m && swapCap > 0 ? Math.min(100, (m.swap_used / swapCap) * 100) : 0
  const matRow = mat?.nodes.find((r) => r.node_id === node.id)
  const matTasks = (mat?.tasks ?? []).filter((t) => matRow?.cells[String(t.id)] !== undefined)

  const doReprobe = async () => {
    setProbing(true)
    try {
      const r = await reprobeNode(node.id)
      toast.success(`重测已触发：${[r.ip_rir_country ? `归属 ${r.ip_rir_country}` : "已刷新归属", r.agent_notified ? "已通知 Agent 立即重测路由与解锁" : "节点离线或未推送"].join(" · ")}`)
      p.onRefresh?.()
    } catch (e) { toast.error((e as Error).message) } finally { setProbing(false) }
  }

  const hostLine = [node.os, node.kernel, node.arch, node.virt, node.agent_version && `Agent v${node.agent_version}`, m?.uptime ? `运行 ${uptime(m.uptime)}` : null].filter(Boolean).join(" · ") || "尚未收到系统规格上报"

  return (
    <DialogPrimitive.Root open onOpenChange={(o) => !o && p.onClose()}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-50 bg-black/50 backdrop-blur-[1px] data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0" />
        <DialogPrimitive.Content onOpenAutoFocus={(e) => e.preventDefault()} className="fixed inset-y-0 right-0 z-50 flex h-dvh w-full max-w-2xl flex-col border-l bg-background shadow-2xl duration-200 outline-none data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right data-[state=open]:animate-in data-[state=open]:slide-in-from-right">
          <Row split align="start" gap={4} className="border-b px-6 py-4">
            <Stack space={1.5} className="min-w-0">
              <Row wrap>
                <DialogPrimitive.Title className="text-base font-semibold">{nameText(node.name)}</DialogPrimitive.Title>
                {node.country && <CountryBadge code={node.country} pinned={Boolean(node.country_pin)} />}
                <Badge variant={node.online ? "default" : "secondary"} className="font-normal">{node.online ? "在线" : "离线"}</Badge>
                {muteLeft > 0 && <StatusPill tone="info" className="tnum text-xs">维护中 · 剩 {uptime(muteLeft)}</StatusPill>}
                {!node.public && <Badge variant="outline" className="font-normal">私有节点</Badge>}
                {node.group && <Badge variant="secondary" className="font-normal">{node.group}</Badge>}
              </Row>
              <DialogPrimitive.Description className="tnum text-xs text-muted-foreground">{hostLine}</DialogPrimitive.Description>
            </Stack>
            <Row gap={1} className="shrink-0">
              {p.onOpenOps && <Button size="xs" variant="outline" disabled={probing} onClick={doReprobe} title="立即重测该节点的原生 IP 归属与流媒体/AI 解锁状态"><Sparkles className={`size-3.5 ${probing ? "animate-pulse" : ""}`} />{probing ? "重测中…" : "重测 IP/解锁"}</Button>}
              {p.onOpenOps && node.online && <Button size="xs" variant="outline" onClick={() => p.onOpenOps!(node)} title="打开零信任安全轻运维"><Terminal className="size-3.5" /> 轻运维</Button>}
              <DialogPrimitive.Close aria-label="关闭监控抽屉" className="rounded-md p-1.5 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"><XIcon className="size-4" /></DialogPrimitive.Close>
            </Row>
          </Row>

          <Stack space={5} className="min-h-0 flex-1 overflow-y-auto px-6 py-5 [scrollbar-gutter:stable]">
            <UptimeStrip sla={node.sla_30d} bars={node.uptime_bars} />
            <section className="grid gap-3 sm:grid-cols-2">
              <Stack space={2} className="rounded-xl border bg-muted/20 p-3.5">
                <Row split gap={0} className="text-xs">
                  <span className="flex items-center gap-1.5 font-medium text-muted-foreground"><Cpu className="size-3.5" /> CPU 处理器</span>
                  <Row className="tnum">
                    {m?.temp !== undefined && m.temp > 0 && <span className={`inline-flex items-center gap-0.5 font-medium ${levelTextClass(m.temp, 72, 85)}`}><Thermometer className="size-3" />{m.temp.toFixed(1)}°C</span>}
                    <span className={`text-sm font-semibold ${m ? levelTextClass(m.cpu, 75, 90) : ""}`}>{m ? `${m.cpu.toFixed(1)}%` : "—"}</span>
                  </Row>
                </Row>
                {m && <UsageBar percent={m.cpu} warn={75} crit={90} />}
                <div className="truncate text-xs text-muted-foreground" title={node.cpu_name}>{node.cpu_name || "未知型号"}{node.cpu_cores > 0 && <span className="tnum"> · {node.cpu_cores} 核</span>}</div>
                {m && (
                  <Row wrap align="stretch" gap={0} className="tnum gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
                    <span>负载 {m.load.map((v) => v.toFixed(2)).join(" / ")}</span>
                    {m.cpu_steal !== undefined && <span className={levelTextClass(m.cpu_steal, 10, 25)}>超售 Steal {m.cpu_steal.toFixed(1)}%</span>}
                    {m.cpu_iowait !== undefined && <span>IOWait {m.cpu_iowait.toFixed(1)}%</span>}
                  </Row>
                )}
              </Stack>

              <Stack space={2} className="rounded-xl border bg-muted/20 p-3.5">
                <Row split gap={0} className="text-xs">
                  <span className="flex items-center gap-1.5 font-medium text-muted-foreground"><MemoryStick className="size-3.5" /> 内存与交换分区</span>
                  <span className={`tnum text-sm font-semibold ${m ? levelTextClass(memPct, 80, 92) : ""}`}>{m && memCap > 0 ? `${memPct.toFixed(1)}%` : "—"}</span>
                </Row>
                {m && memCap > 0 && <UsageBar percent={memPct} warn={80} crit={92} />}
                <div className="tnum text-xs text-muted-foreground">{m ? `${bytes(m.mem_used)} / ${bytes(memCap)}` : bytes(memCap)}{m?.mem_cached !== undefined && m.mem_cached > 0 && `（缓存 ${bytes(m.mem_cached)}）`}</div>
                <Row wrap split className="tnum text-[11px] text-muted-foreground">
                  <span>Swap：{swapCap > 0 ? `${m ? bytes(m.swap_used) : "0 B"} / ${bytes(swapCap)} (${swapPct.toFixed(0)}%)` : "未启用"}</span>
                  {(m?.oom_kills ?? 0) > 0 && <span className="inline-flex items-center gap-0.5 font-medium text-over"><ShieldAlert className="size-3" /> OOM {m!.oom_kills} 次</span>}
                </Row>
              </Stack>

              <Stack space={1.5} className="rounded-xl border bg-muted/20 p-3.5">
                <Row split gap={0} className="text-xs">
                  <span className="flex items-center gap-1.5 font-medium text-muted-foreground"><Network className="size-3.5" /> 实时网络与流量</span>
                  {m && <span className="tnum text-xs font-medium">↑ {rate(m.net_tx)} · ↓ {rate(m.net_rx)}</span>}
                </Row>
                <div className="tnum text-xs text-muted-foreground">本期：↑ {bytes(node.month_tx, undefined, node.traffic_base)} · ↓ {bytes(node.month_rx, undefined, node.traffic_base)}</div>
                <div className="tnum text-[11px] text-muted-foreground">累计：↑ {bytes(node.total_tx, undefined, node.traffic_base)} · ↓ {bytes(node.total_rx, undefined, node.traffic_base)}</div>
              </Stack>

              <Stack space={1.5} className="rounded-xl border bg-muted/20 p-3.5">
                <Row split gap={0} className="text-xs">
                  <span className="flex items-center gap-1.5 font-medium text-muted-foreground"><Activity className="size-3.5" /> 连接数与磁盘吞吐</span>
                  {m && <span className="tnum text-xs font-medium">进程 {m.procs}</span>}
                </Row>
                <div className="tnum text-xs text-muted-foreground">{m ? `活跃连接：TCP ${m.tcp} · UDP ${m.udp}` : "节点当前离线"}</div>
                <div className="tnum text-[11px] text-muted-foreground">{m && (m.disk_read !== undefined || m.disk_write !== undefined) ? `块设备 IO：读 ${rate(m.disk_read ?? 0)} · 写 ${rate(m.disk_write ?? 0)}` : `上报周期：${node.interval ? `${node.interval} 秒` : "默认"}`}</div>
              </Stack>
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

            <section className="space-y-3 border-t pt-5">
              <Row wrap split>
                <h3 className="text-sm font-medium">历史趋势曲线</h3>
                <Row>
                  <Segments label="时间范围" value={spanKey} onPick={pickSpan} options={SPAN_OPTS} />
                  <Button variant="ghost" size="icon" className="size-8" disabled={loading} onClick={refreshCharts} title="刷新历史数据" aria-label="刷新历史数据"><RefreshCw className={`size-3.5 ${loading ? "animate-spin" : ""}`} /></Button>
                </Row>
              </Row>
              {err && <p className="text-xs text-destructive">读取历史数据失败：{err}</p>}
              <Stack space={3}>
                <TrendChart title="CPU 使用率" subtitle={peakTemp > 0 ? `最高温度 ${peakTemp.toFixed(1)}°C` : undefined} timestamps={tsList} hours={span.hours} fixedMax={100} formatValue={(v) => `${v.toFixed(1)}%`} series={[{ label: "CPU", color: "#3b82f6", fill: true, values: rows.map((r) => r.cpu) }, ...(hasSteal ? [{ label: "Steal", color: "#f59e0b", values: rows.map((r) => r.cpu_steal ?? 0) }] : [])]} />
                <TrendChart title="内存占用" subtitle={memCap > 0 ? `总量 ${bytes(memCap)}` : undefined} timestamps={tsList} hours={span.hours} fixedMax={memCap > 0 ? 100 : undefined} formatValue={(v) => (memCap > 0 ? `${v.toFixed(1)}%` : bytes(v))} series={[{ label: "内存", color: "#8b5cf6", fill: true, values: rows.map((r) => (memCap > 0 ? Math.min(100, (r.mem_used / memCap) * 100) : r.mem_used)) }, ...(swapCap > 0 ? [{ label: "Swap", color: "#64748b", values: rows.map((r) => Math.min(100, (r.swap_used / swapCap) * 100)) }] : [])]} />
                <TrendChart title="网络吞吐速率" timestamps={tsList} hours={span.hours} formatValue={(v) => rate(v)} series={[{ label: "下行", color: "#06b6d4", fill: true, values: rows.map((r) => r.net_rx) }, { label: "上行", color: "#10b981", fill: true, values: rows.map((r) => r.net_tx) }]} />
                {pingPlot && <TrendChart title="探测延迟曲线" timestamps={pingPlot.ts} hours={span.hours} formatValue={(v) => `${Math.round(v)} ms`} series={pingPlot.series} />}
                {matTasks.length > 0 && (
                  <div className="rounded-xl border bg-muted/20 p-3.5">
                    <h4 className="mb-2.5 text-xs font-medium">服务拨测与三网延迟（近 {span.label}）</h4>
                    <Columns gap={2}>
                      {matTasks.map((t) => {
                        const c = matRow!.cells[String(t.id)]
                        const jit = c.jitter ?? t.last_jitter ?? null
                        const lossCls = c.loss >= 10 ? "text-over font-medium" : c.loss > 0 ? "text-near" : ""
                        return (
                          <Row key={t.id} split className="rounded-lg border bg-background/60 px-3 py-2 text-xs">
                            <Stack space={0.5} className="min-w-0">
                              <Row gap={1.5}><Badge variant="outline" className="px-1 py-0 text-[10px] font-normal uppercase">{t.kind}</Badge><span className="truncate font-medium">{t.name}</span></Row>
                              {(t.last_status !== null || t.cert_days !== null) && (
                                <Row className="tnum text-[11px] text-muted-foreground">
                                  {t.last_status !== null && <span>HTTP {t.last_status}</span>}
                                  {t.cert_days !== null && <span className={t.cert_days < 7 ? "text-over" : t.cert_days < 14 ? "text-near" : ""}><Lock className="mr-0.5 inline size-2.5" />{t.cert_days < 0 ? `过期 ${Math.abs(t.cert_days)}天` : `${t.cert_days}天`}</span>}
                                </Row>
                              )}
                            </Stack>
                            <div className="tnum shrink-0 text-right">
                              <div className="font-medium">{c.latest !== null && c.latest >= 0 ? `${Math.round(c.latest)} ms` : "超时"}{jit !== null && jit >= 0 && <span className="ml-1 text-[11px] font-normal text-muted-foreground">±{Math.round(jit)}ms</span>}</div>
                              <div className="text-[11px] text-muted-foreground">均 {c.avg !== null ? `${Math.round(c.avg)}ms` : "—"} · <span className={lossCls}>丢包 {c.loss.toFixed(1)}%</span></div>
                            </div>
                          </Row>
                        )
                      })}
                    </Columns>
                  </div>
                )}
              </Stack>
            </section>
          </Stack>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
