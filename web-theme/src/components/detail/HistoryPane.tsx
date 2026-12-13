import { Cluster, Stack, Tiles, Toolbar } from "@/components/Layout"
import { memo } from "@/lib/memo"
import { useEffect, useMemo, useState } from "preact/hooks"
import { fetchNodeHistory, fetchPushMonitorHistory, type HistoryResponse, type PublicPushMonitor, type PushMonitorSample } from "@/lib/api"
import { E2EChart, ExtendedResourceCharts, LatencyChart, ResourceCharts } from "@/components/Charts"
import { IconActivity, IconChevronDown, IconChevronRight, IconRefresh } from "@/components/Glyphs"
import { cn } from "@/lib/cn"
import { percentile, windows } from "@/lib/chartMath"

export type DetailTab = "all" | "system" | "ping" | "e2e"
const fmtMs = (v: number | null) => (v !== null && Number.isFinite(v) ? `${Math.round(v)} ms` : "—")

const E2EKpiTile = ({ label, value, valueClass }: { label: string; value: string; valueClass?: string }) => (
  <div className="rounded-xl border border-border/70 bg-muted/25 px-3 py-2.5">
    <div className="text-[11px] text-muted-foreground">{label}</div>
    <div className={cn("mt-1 text-base font-bold", valueClass ?? "text-foreground")}>{value}</div>
  </div>
)

function E2EPanel({ monitors, hours, refreshSeq }: { monitors: PublicPushMonitor[]; hours: number; refreshSeq: number }) {
  const [selectedId, setSelectedId] = useState<number>(() => monitors[0]?.id ?? 0)
  const target = useMemo(() => monitors.find((m) => m.id === selectedId) ?? monitors[0] ?? null, [monitors, selectedId])
  const key = target ? `${target.id}:${hours}:${refreshSeq}` : ""
  const [reply, setReply] = useState<{ key: string; rows: PushMonitorSample[] | null }>({ key: "", rows: null })

  useEffect(() => {
    if (!target) return
    let live = true
    fetchPushMonitorHistory(target.id, hours).then((rows) => { if (live) setReply({ key, rows }) }).catch(() => { if (live) setReply({ key, rows: null }) })
    return () => { live = false }
  }, [key, target?.id, hours])

  const loading = reply.key !== key
  const samples = target ? (reply.key === key && reply.rows !== null ? reply.rows : Array.isArray(target.samples) ? target.samples : []) : []
  const summary = useMemo(() => {
    const okMs: number[] = []
    let fails = 0
    for (const s of samples) { if (!s.ok) fails++; else if (s.ping_ms !== null && Number.isFinite(s.ping_ms)) okMs.push(s.ping_ms) }
    const last = samples.at(-1)
    return {
      failRate: samples.length ? (fails / samples.length) * 100 : (target?.fail_rate_1h ?? 0),
      avg: okMs.length ? okMs.reduce((a, b) => a + b, 0) / okMs.length : (target?.avg_ms_1h ?? null),
      p99: okMs.length ? percentile(okMs, 0.99) : (target?.p99_ms_1h ?? null),
      min: okMs.length ? Math.min(...okMs) : null, max: okMs.length ? Math.max(...okMs) : null,
      latest: last ? (last.ok ? last.ping_ms : null) : (target?.last_ping_ms ?? null), count: samples.length,
    }
  }, [samples, target])

  if (!target) return null
  const pending = !target.stale && target.last_status === "pending" && !target.last_push_at
  const failed = target.last_status === "fail" || target.last_status === "down"
  const latestTone = pending ? "text-warn" : target.stale || failed ? "text-danger" : summary.latest === null || summary.latest < 200 ? "text-online" : "text-warn"
  const latestText = target.stale ? "已过期" : pending ? "等待上报" : failed ? "失败/超时" : summary.latest !== null ? `${Math.round(summary.latest)} ms` : "正常"
  const failTone = summary.failRate <= 0 ? "text-online" : summary.failRate < 5 ? "text-warn" : "text-danger"

  return (
    <Stack space={3.5} className="surface p-4">
      <Toolbar>
        <Cluster>
          <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-foreground"><IconActivity className="size-4 text-brand" />端到端服务响应监控 (E2E)</span>
          {target.chain && <span className="inline-flex items-center rounded-md border border-brand/25 bg-brand/[0.06] px-2 py-0.5 text-[11px] font-medium text-brand">{target.chain}</span>}
        </Cluster>
        {monitors.length > 1 && (
          <div className="inline-flex flex-wrap rounded-lg bg-muted p-0.5 text-xs">
            {monitors.map((pm) => (
              <button key={pm.id} type="button" onClick={() => setSelectedId(pm.id)}
                className={cn("rounded-md px-2.5 py-1 text-[11px] font-medium transition-colors", pm.id === target.id ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{pm.name}</button>
            ))}
          </div>
        )}
      </Toolbar>
      <Tiles gap={2.5} className="tnum sm:grid-cols-4">
        <E2EKpiTile label="最新响应" value={latestText} valueClass={latestTone} />
        <E2EKpiTile label="请求失败率" value={`${summary.failRate.toFixed(2)}%`} valueClass={failTone} />
        <E2EKpiTile label="平均响应" value={fmtMs(summary.avg)} />
        <E2EKpiTile label="P99 响应" value={fmtMs(summary.p99)} />
      </Tiles>
      <Cluster gap={0} className="tnum gap-x-2.5 gap-y-1 rounded-lg bg-muted/35 px-3 py-1.5 text-[11px] text-muted-foreground">
        <span>实际采样 {summary.count} 个</span><span>· 每 {target.interval_secs}s</span>
        <span>· 最小 {fmtMs(summary.min)} / 最大 {fmtMs(summary.max)}</span>
        {loading && <span className="text-brand">· 正在同步历史…</span>}
      </Cluster>
      <E2EChart samples={samples} hours={hours} name={target.name} />
    </Stack>
  )
}

export const NodeHistoryPane = memo(function NodeHistoryPane({ nodeId, historyDays, memTotal, swapTotal, diskTotal, nodePushMonitors, initialTab }: {
  nodeId: number; historyDays: number; memTotal: number; swapTotal: number; diskTotal: number; nodePushMonitors: PublicPushMonitor[]; initialTab?: DetailTab
}) {
  const ranges = useMemo(() => windows(Math.max(historyDays, 1)), [historyDays])
  const [hours, setHours] = useState(() => (ranges.some((r) => r.hours === 24) ? 24 : ranges[0].hours))
  const [tab, setTab] = useState<DetailTab>(() => initialTab === "e2e" && nodePushMonitors.length > 0 ? "e2e" : initialTab && initialTab !== "e2e" ? initialTab : "all")
  const [reloadTick, setReloadTick] = useState(0), [showExtended, setShowExtended] = useState(true)
  const [syncTs, setSyncTs] = useState<number | null>(null), [zoomRange, setZoomRange] = useState<[number, number] | null>(null), [connectGaps, setConnectGaps] = useState(false)

  useEffect(() => {
    if (initialTab === "e2e" && nodePushMonitors.length > 0) setTab("e2e")
    else if (initialTab && initialTab !== "e2e") setTab(initialTab)
  }, [initialTab, nodeId, nodePushMonitors.length])
  useEffect(() => { if (tab === "e2e" && !nodePushMonitors.length) setTab("all") }, [tab, nodePushMonitors.length])

  const seriesKind = tab === "system" ? "metrics" : tab === "ping" ? "ping" : "all"
  const reqKey = `${nodeId}/${hours}/${seriesKind}/${reloadTick}`
  const [resp, setResp] = useState<{ key: string; data: HistoryResponse | null; err: string }>({ key: "", data: null, err: "" })

  useEffect(() => {
    if (tab === "e2e") return
    let mounted = true
    const budget = Math.min(1440, Math.max(360, Math.round(globalThis.innerWidth * (globalThis.devicePixelRatio || 1))))
    fetchNodeHistory(nodeId, hours, seriesKind, budget, reloadTick > 0)
      .then((data) => { if (mounted) setResp({ key: reqKey, data, err: "" }) })
      .catch((e: Error) => { if (mounted) setResp({ key: reqKey, data: null, err: e.message }) })
    return () => { mounted = false }
  }, [reqKey, nodeId, hours, seriesKind, tab])

  const loading = tab !== "e2e" && resp.key !== reqKey, data = resp.key === reqKey ? resp.data : null, err = resp.key === reqKey ? resp.err : ""
  const tabItems: { key: DetailTab; label: string }[] = [
    { key: "all", label: "全景视图" }, { key: "system", label: "系统遥测 (4图联动)" }, { key: "ping", label: "三网延迟与丢包" },
    ...(nodePushMonitors.length ? [{ key: "e2e" as const, label: "端到端响应 (E2E)" }] : []),
  ]
  const refresh = () => setReloadTick((n) => n + 1)

  return (
    <section className="space-y-3.5 pt-1">
      <Toolbar gap={2.5} className="surface px-4 py-2.5">
        <div className="inline-flex flex-wrap rounded-lg bg-muted p-0.5 text-xs">
          {tabItems.map((item) => (
            <button key={item.key} type="button" onClick={() => setTab(item.key)}
              className={cn("rounded-md px-2.5 py-1 font-medium transition-colors", tab === item.key ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{item.label}</button>
          ))}
        </div>
        <Cluster gap={1.5}>
          <Cluster align="stretch" gap={0} className="rounded-lg bg-muted p-0.5 text-xs">
            {ranges.map((r) => (
              <button key={r.hours} type="button" onClick={() => setHours(r.hours)}
                className={cn("rounded-md px-2 py-1 text-[11px] font-medium transition-colors", hours === r.hours ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{r.label}</button>
            ))}
          </Cluster>
          <button type="button" onClick={refresh} title="刷新历史图表" className="inline-flex size-7 items-center justify-center rounded-lg border bg-card text-muted-foreground hover:text-foreground"><IconRefresh className={cn("size-3.5", loading && "animate-spin")} /></button>
        </Cluster>
      </Toolbar>

      {tab === "e2e" ? <E2EPanel monitors={nodePushMonitors} hours={hours} refreshSeq={reloadTick} />
        : loading ? <div className="grid gap-4 lg:grid-cols-2">{[0, 1, 2, 3].map((i) => <div key={i} className="surface h-52 animate-pulse bg-muted/40" />)}</div>
        : err ? <div className="surface py-12 text-center text-sm text-danger">读取历史监控数据失败：{err}<button type="button" onClick={refresh} className="ml-2 underline">重试</button></div>
        : data ? (
          <Stack>
            {tab === "all" && nodePushMonitors.length > 0 && <E2EPanel monitors={nodePushMonitors} hours={hours} refreshSeq={reloadTick} />}
            {tab !== "ping" && (data.metrics.length > 0 ? (
              <Stack space={3.5}>
                <ResourceCharts
                  points={data.metrics} hours={hours} memTotal={memTotal} diskTotal={diskTotal}
                  syncTs={syncTs} onSyncTsChange={setSyncTs} zoomRange={zoomRange} onZoomRangeChange={setZoomRange}
                  connectGaps={connectGaps} onConnectGapsChange={setConnectGaps}
                  renderExtended={(window) => (
                    <Stack space={3}>
                      <button type="button" onClick={() => setShowExtended((v) => !v)} className="inline-flex items-center gap-1.5 rounded-lg border bg-card px-3 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                        {showExtended ? <IconChevronDown className="size-3.5" /> : <IconChevronRight className="size-3.5" />}<span>扩展遥测历史 (TCP/UDP 连接 · 进程数 · Swap / 温度)</span>
                      </button>
                      {showExtended && <ExtendedResourceCharts window={window} swapTotal={swapTotal} />}
                    </Stack>
                  )}
                />
              </Stack>
            ) : <div className="surface py-12 text-center text-sm text-muted-foreground">该时间窗口暂无系统资源采样记录</div>)}
            {tab !== "system" && <LatencyChart ping={data.ping} probes={data.probes} loss={data.loss} probeMeta={data.probe_meta} hours={hours} onRefresh={refresh} />}
          </Stack>
        ) : null}
    </section>
  )
})
