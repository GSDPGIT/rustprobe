import { latestPushReading, pushFailureLabel } from "@/lib/pushHistory"
import { useTimeRange } from "@/components/TimeRange"
import { useSeries, useMemo, useState } from "@/lib/lifetime"
import { Box, EmptyPanel, Skeleton, Action, Flow, Stack, Tiles, flow, sectionStack, stack } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import { fetchNodeHistory, fetchPushCheckHistory, type PublicPushCheck } from "@/lib/fleetClient"
import { E2EChart, ExtendedResourceCharts, LatencyChart, ResourceCharts } from "@/components/TelemetryPlots"
import { IconActivity, IconChevronDown, IconChevronRight, IconRefresh } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { summarizePushSamples, windows } from "@/lib/plotScales"

type TabChoice<K> = { key: K; label: string }
function tabs<K extends number | string>(choices: TabChoice<K>[], active: K, pick: (next: K) => void, small = false) {
  return flow({ inline: true, wrap: true, align: "stretch", gap: 0, className: "rounded-lg bg-muted p-0.5 text-xs" },
    choices.map(({ key, label }) => (
      <Action key={key} onClick={() => pick(key)} className={cn("rounded-md px-2.5 py-1 font-medium transition-colors",
        small && "text-[11px]", active === key ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{label}</Action>
    )),
  )
}

export type DetailTab = "all" | "system" | "ping" | "e2e"
export type DetailSelection = { tab: DetailTab; checkId: number | null }

export function selectPushTarget<T extends { id: number }>(checks: readonly T[], selectedId: number | null): T | null {
  return checks.find(check => check.id === selectedId) ?? checks[0] ?? null
}

const fmtMs = (v: number | null) => (v !== null && Number.isFinite(v) ? `${Math.round(v)} ms` : "—")

const E2EKpiTile = ({ label, value, valueClass }: { label: string; value: string; valueClass?: string }) => (
  <Box className="rounded-xl border border-border/70 bg-muted/25 px-3 py-2.5">
    <div className="text-[11px] text-muted-foreground">{label}</div>
    <div className={cn("mt-1 text-base font-bold", valueClass ?? "text-foreground")}>{value}</div>
  </Box>
)

function E2EPanel({ checks, hours, refreshSeq, checkId, onCheckChange }: { checks: PublicPushCheck[]; hours: number; refreshSeq: number; checkId: number | null; onCheckChange: (id: number) => void }) {
  const [defaultId] = useState(() => checks[0]?.id ?? null)
  const target = useMemo(() => selectPushTarget(checks, checkId ?? defaultId), [checks, checkId, defaultId])
  const key = target ? `${target.id}:${hours}:${refreshSeq}` : ""
  const { data: history, loading, err } = useSeries(key, () => fetchPushCheckHistory(target!.id, hours), !!target)
  const summary = useMemo(() => summarizePushSamples(history?.samples ?? null, target, history?.stats), [history, target])
  const { samples, failRate } = summary

  if (!target) return null
  const latest = latestPushReading(target, history?.check)
  const latestTone = latest.tone === "fail" ? "text-danger" : latest.tone === "warn" ? "text-warn" : "text-online"
  const actualHours = history?.hours ?? hours
  const reduced = samples.length < summary.count
  const approximate = reduced && history?.stats?.failures === undefined
  const failTone = failRate === null ? "text-muted-foreground" : failRate <= 0 ? "text-online" : failRate < 5 ? "text-warn" : "text-danger"

  return stack({ space: 3.5, className: "surface p-4" },
    <Flow wrap split>
      <Flow wrap>
        <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-foreground"><IconActivity className="size-4 text-brand" />端到端服务响应监控 (E2E)</span>
        {target.chain && <span className="inline-flex items-center rounded-md border border-brand/25 bg-brand/[0.06] px-2 py-0.5 text-[11px] font-medium text-brand">{target.chain}</span>}
      </Flow>
      {checks.length > 1 && tabs(checks.map(c => ({ key: c.id, label: c.name })), target.id, onCheckChange, true)}
    </Flow>,
    <Tiles gap={2.5} className="tnum sm:grid-cols-4">
      <E2EKpiTile label="最新响应" value={latest.text} valueClass={latestTone} />
      <E2EKpiTile label="请求失败率" value={(approximate ? "≈" : "") + pushFailureLabel(failRate)} valueClass={failTone} />
      <E2EKpiTile label="平均响应" value={fmtMs(summary.avg)} />
      <E2EKpiTile label="P99 响应" value={fmtMs(summary.p99)} />
    </Tiles>,
    history && <Flow wrap gap={0} className="tnum gap-x-2.5 gap-y-1 rounded-lg bg-muted/35 px-3 py-1.5 text-[11px] text-muted-foreground">
      {actualHours !== hours && <span className="text-warn">本链路仅返回最近 {actualHours} 小时</span>}
      <span className={history.stats?.truncated ? "text-warn" : undefined}>{history.stats?.truncated ? "仅统计最近" : "实际采样"} {summary.count} 个</span>
      {history.stats?.failures != null && <span>· 失败 {history.stats.failures} 次</span>}
      {reduced && <span>· 图表{history.chartCount != null && history.chartCount < summary.count
        ? `仅覆盖最近 ${history.chartCount} 次采样，` : ""}简化为 {samples.length} 个点</span>}
      {target.interval_secs != null && <span>· 每 {target.interval_secs}s</span>}
      <span>· 最小 {fmtMs(summary.min)} / 最大 {fmtMs(summary.max)}</span>
    </Flow>,
    loading ? <EmptyPanel size="small">正在同步端到端历史…</EmptyPanel>
      : err ? <EmptyPanel size="small" error>读取端到端历史失败：{err}</EmptyPanel>
      : <E2EChart samples={samples} hours={actualHours} name={target.name} />,
  )
}

export const NodeHistoryPane = memo(function NodeHistoryPane({ nodeId, historyDays, memTotal, swapTotal, diskTotal, nodePushChecks, selection, onSelectionChange }: {
  nodeId: number; historyDays: number; memTotal: number; swapTotal: number; diskTotal: number; nodePushChecks: PublicPushCheck[]; selection: DetailSelection; onSelectionChange: (next: DetailSelection) => void
}) {
  const ranges = useMemo(() => windows(Math.max(historyDays, 1)), [historyDays])
  const { hours, picker: timeChoices } = useTimeRange(ranges)
  const tab = selection.tab === "e2e" && !nodePushChecks.length ? "all" : selection.tab
  const setTab = (next: DetailTab) => onSelectionChange({ ...selection, tab: next })
  const [reloadTick, setReloadTick] = useState(0), [showExtended, setShowExtended] = useState(true)
  const [syncTs, setSyncTs] = useState<number | null>(null), [zoomRange, setZoomRange] = useState<[number, number] | null>(null), [connectGaps, setConnectGaps] = useState(false)

  const seriesKind = tab === "system" ? "metrics" : tab === "ping" ? "ping" : "all"
  const reqKey = `${nodeId}/${hours}/${seriesKind}/${reloadTick}`
  const { data, err, loading } = useSeries(reqKey, () => {
    const budget = Math.min(1440, Math.max(360, Math.round(globalThis.innerWidth * (globalThis.devicePixelRatio || 1))))
    return fetchNodeHistory(nodeId, hours, seriesKind, budget, reloadTick > 0)
  }, tab !== "e2e")
  const tabItems: TabChoice<DetailTab>[] = [
    { key: "all", label: "全景视图" }, { key: "system", label: "系统遥测 (4图联动)" }, { key: "ping", label: "三网延迟与丢包" },
    ...(nodePushChecks.length ? [{ key: "e2e" as const, label: "端到端响应 (E2E)" }] : []),
  ]
  const refresh = () => setReloadTick((n) => n + 1)

  const e2e = nodePushChecks.length > 0 && <E2EPanel key={nodeId} checks={nodePushChecks} hours={hours} refreshSeq={reloadTick} checkId={selection.checkId} onCheckChange={checkId => onSelectionChange({ ...selection, checkId })} />
  return sectionStack({ space: 3.5, className: "pt-1" },
    <Flow wrap split gap={2.5} className="surface px-4 py-2.5">
      {tabs(tabItems, tab, setTab)}
      <Flow wrap gap={1.5}>
        <Flow wrap align="stretch" gap={0} className="rounded-lg bg-muted p-0.5 text-xs">
          {timeChoices("full")}
        </Flow>
        <Action layout="iconSm" onClick={refresh} title="刷新历史图表" className="rounded-lg border bg-card text-muted-foreground hover:text-foreground"><IconRefresh className={cn("size-3.5", loading && "animate-spin")} /></Action>
      </Flow>
    </Flow>,
    tab === "e2e" ? e2e
      : loading ? <div className="grid gap-4 lg:grid-cols-2">{[0, 1, 2, 3].map((i) => <Skeleton key={i} height="h-52" />)}</div>
      : err ? <EmptyPanel size="small" error>读取历史监控数据失败：{err}<Action onClick={refresh} className="ml-2 underline">重试</Action></EmptyPanel>
      : data ? (
        <Stack>
          {tab === "all" && e2e}
          {data.unavailable && <EmptyPanel size="small" error>
            {data.unavailable === "metrics" ? "系统资源采样无效" : "探测采样无效"}
            <Action onClick={refresh} className="ml-2 underline">重试</Action>
          </EmptyPanel>}
          {tab !== "ping" && data.unavailable !== "metrics" && (data.metrics.length > 0 ? (
            <Stack space={3.5}>
              <ResourceCharts
                points={data.metrics} hours={hours} memTotal={memTotal} diskTotal={diskTotal}
                syncTs={syncTs} onSyncTsChange={setSyncTs} zoomRange={zoomRange} onZoomRangeChange={setZoomRange}
                connectGaps={connectGaps} onConnectGapsChange={setConnectGaps}
                renderExtended={(window) => (
                  <Stack space={3}>
                    <Action layout="label" onClick={() => setShowExtended((v) => !v)} className="border bg-card px-3 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                      {showExtended ? <IconChevronDown className="size-3.5" /> : <IconChevronRight className="size-3.5" />}<span>扩展遥测历史 (TCP/UDP 连接 · 进程数 · Swap / 温度)</span>
                    </Action>
                    {showExtended && <ExtendedResourceCharts window={window} swapTotal={swapTotal} />}
                  </Stack>
                )}
              />
            </Stack>
          ) : <EmptyPanel size="small">该时间窗口暂无系统资源采样记录</EmptyPanel>)}
          {tab !== "system" && data.unavailable !== "ping" && <LatencyChart ping={data.ping} probes={data.probes} loss={data.loss} unavailableProbes={data.unavailableProbes} probeMeta={data.probe_meta} hours={hours} onRefresh={refresh} />}
        </Stack>) : null,
  )
})
