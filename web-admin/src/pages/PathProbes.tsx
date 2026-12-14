import { useEffect, useRef, useState } from "react"
import { ArrowDown, ArrowUp, Download, Network, Play, RefreshCw, X } from "lucide-react"
import {
  Button,
  Card,
  Choice,
  Cluster,
  Row,
  SelectItem,
  Skeleton,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Toolbar,
} from "@/components/ui"
import { ApiError, listPathProbeNodes, runPathProbe, type PathProbeNode } from "@/lib/controlClient"
import {
  addPathNode, executePathProbePlan, formatProbeRtt, formatProbeSpeed, MAX_PATH_NODES, measurementError, movePathNode,
  nodeLabel, pathProbePlan, targetLabel, type PathProbeAction, type PathProbeOutcome, type PathProbeStep,
} from "@/lib/path-probes"

type Run = { target: string; action: PathProbeAction; plan: PathProbeStep[]; outcomes: PathProbeOutcome[] }
type ResultKind = "download" | "latency"

function describeOutcome(step: PathProbeStep, outcome: PathProbeOutcome) {
  if (step.unsupported) return { text: step.unsupported, failed: false }
  if (outcome.kind === "failed") return { text: outcome.message, failed: true }
  if (outcome.kind !== "result") {
    const labels = { queued: "等待前一条链路", running: "测速中…", stopped: "已跳过" } as const
    return { text: labels[outcome.kind], failed: false }
  }
  const err = measurementError(outcome.measurement.error)
  if (err) return { text: err, failed: true }
  const ok = step.request.mode === "download" ? formatProbeSpeed(outcome.measurement) !== "—" : formatProbeRtt(outcome.measurement.end_to_end_us) !== "—"
  return ok ? { text: "已完成", failed: false } : { text: "未取得完整测量值", failed: true }
}

function ProbeResults({ run, busy }: { run: Run; busy: boolean }) {
  const dl = run.action === "download", id = dl ? "path-download-results" : "path-latency-results"
  return (
    <Card className="gap-3 px-4 sm:px-6" aria-labelledby={id}>
      <header className="space-y-1">
        <h2 id={id} className="font-semibold">{dl ? "下载结果" : "延迟结果"}</h2>
        <p className="text-sm text-muted-foreground">{dl && run.target === "cloudflare" ? "Cloudflare 下载（speed.cloudflare.com）" : targetLabel(run.target)}</p>
      </header>
      <div role="status" className="sr-only">{busy ? `已结束 ${run.outcomes.filter((o) => o.kind === "result" || o.kind === "failed").length} 条链路测试` : "链路测速结束"}</div>
      <Table>
        <TableHeader><TableRow><TableHead scope="col">链路</TableHead>{dl ? <><TableHead scope="col">下载速率</TableHead><TableHead scope="col">样本 / 耗时</TableHead></> : <><TableHead scope="col">整条链路 RTT</TableHead><TableHead scope="col">出口 ICMP RTT</TableHead></>}<TableHead scope="col">状态</TableHead></TableRow></TableHeader>
        <TableBody>
          {run.plan.map((step, i) => {
            const out = run.outcomes[i], m = out.kind === "result" ? out.measurement : null, st = describeOutcome(step, out)
            const sample = m?.bytes != null && m.elapsed_us != null ? `${(m.bytes / 1024 / 1024).toFixed(2)} MiB / ${(m.elapsed_us / 1_000_000).toFixed(2)} s` : "—"
            return (
              <TableRow key={step.path.length}>
                <TableCell className="min-w-36 font-medium whitespace-normal break-words" title={step.path.map((n) => n.alias).join(" → ")}>{step.path.map(nodeLabel).join(" → ")}</TableCell>
                {dl ? <><TableCell className="tnum font-medium">{m ? formatProbeSpeed(m) : "—"}</TableCell><TableCell className="tnum text-muted-foreground">{sample}</TableCell></>
                  : <><TableCell className="tnum font-medium">{formatProbeRtt(m?.end_to_end_us ?? null)}</TableCell><TableCell className="tnum">{formatProbeRtt(m?.exit_rtt_us ?? null)}</TableCell></>}
                <TableCell className={`min-w-32 whitespace-normal ${st.failed ? "text-destructive" : "text-muted-foreground"}`}>{st.text}</TableCell>
              </TableRow>
            )
          })}
        </TableBody>
      </Table>
    </Card>
  )
}

export function PathProbes() {
  const [nodes, setNodes] = useState<PathProbeNode[]>([]), [routeIds, setRouteIds] = useState<number[]>([]), [targetId, setTargetId] = useState("")
  const [refresh, setRefresh] = useState(0), [loading, setLoading] = useState(true), [loadError, setLoadError] = useState("")
  const [runningKind, setRunningKind] = useState<ResultKind | null>(null), [results, setResults] = useState<Partial<Record<ResultKind, Run>>>({})
  const inFlight = useRef<AbortController | null>(null), busy = runningKind !== null

  useEffect(() => {
    const ctrl = new AbortController()
    listPathProbeNodes(ctrl.signal).then((ready) => {
      if (ctrl.signal.aborted) return
      const valid = new Set(ready.map((n) => n.id))
      setNodes(ready); setRouteIds((c) => c.filter((id) => valid.has(id))); setLoadError("")
    }).catch((err: unknown) => {
      if (!ctrl.signal.aborted) setLoadError(err instanceof ApiError && err.status === 404 ? "当前 Hub 版本尚未提供链路测速" : err instanceof Error ? err.message : "无法读取测速节点")
    }).finally(() => { if (!ctrl.signal.aborted) setLoading(false) })
    return () => ctrl.abort()
  }, [refresh])
  useEffect(() => () => inFlight.current?.abort(), [])

  const nodesById = new Map(nodes.map((n) => [n.id, n]))
  const route = routeIds.map((id) => nodesById.get(id)).filter((n): n is PathProbeNode => n !== undefined)
  const targets = new Set(route.flatMap((n) => n.targets.map(({ id }) => id)))
  const target = targets.has(targetId) ? targetId : route.at(-1)?.targets[0]?.id ?? targets.values().next().value ?? ""
  const selectable = nodes.filter((n) => !routeIds.includes(n.id))
  const latencyPlan = pathProbePlan(route, target, "latency"), comparePlan = pathProbePlan(route, target, "compare"), downloadPlan = pathProbePlan(route, target, "download")
  const canRun = (plan: PathProbeStep[]) => !busy && !loading && !loadError && plan.some((s) => !s.unsupported)

  async function launch(action: PathProbeAction, plan: PathProbeStep[]) {
    if (inFlight.current || !canRun(plan)) return
    const ctrl = new AbortController(); inFlight.current = ctrl
    const kind: ResultKind = action === "download" ? "download" : "latency"
    setResults((c) => ({ ...c, [kind]: { target, action, plan, outcomes: plan.map(() => ({ kind: "queued" })) } }))
    setRunningKind(kind)
    try {
      await executePathProbePlan(plan, runPathProbe, ctrl.signal, (idx, outcome) => {
        setResults((c) => { const cur = c[kind]; return cur ? { ...c, [kind]: { ...cur, outcomes: cur.outcomes.map((v, p) => (p === idx ? outcome : v)) } } : c })
      })
    } finally { inFlight.current = null; if (!ctrl.signal.aborted) setRunningKind(null) }
  }

  const locked = busy || loading || !!loadError
  return (
    <Stack space={5}>
      <Toolbar align="start" gap={3}>
        <header className="space-y-1.5"><h1 className="text-xl font-semibold tracking-tight">链路测速</h1><p className="text-sm text-muted-foreground">按顺序选择 1–4 个在线测速节点，由最后一个节点访问测试目标。</p></header>
        <Button type="button" variant="outline" size="sm" disabled={busy || loading} onClick={() => { setLoading(true); setRefresh((n) => n + 1) }}><RefreshCw /> 刷新节点</Button>
      </Toolbar>

      {loading ? <Skeleton className="h-48" aria-label="加载测速节点" /> : loadError ? <p role="alert" className="rounded-xl border px-4 py-5 text-sm text-destructive">{loadError}</p>
        : !nodes.length ? <Card className="gap-2 px-4 sm:px-6"><h2 className="font-medium">没有可用测速节点</h2><p className="text-sm text-muted-foreground">请确认 Agent 在线，并在节点本机配置测速别名和相邻节点。</p></Card> : (
          <Card className="gap-5 px-4 sm:px-6">
            <div className="grid gap-6 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,0.85fr)]">
              <fieldset disabled={locked} className="min-w-0 space-y-3">
                <legend className="mb-2 text-sm font-semibold">节点顺序</legend>
                <p className="text-xs leading-relaxed text-muted-foreground">每一跳优先尝试节点本机配置的内网连接。内网不可达时，再按候选顺序尝试公网或 TCP 转发；认证失败后不会改走备用地址。</p>
                {route.length > 0 && (
                  <ol className="space-y-2">
                    {route.map((node, i) => (
                      <li key={node.id} className="flex min-w-0 items-center gap-2 rounded-lg border px-2 py-1.5 sm:gap-3 sm:px-3">
                        <span className="tnum w-5 shrink-0 text-center text-xs text-muted-foreground" aria-hidden="true">{i + 1}</span>
                        <span className="min-w-0 flex-1 break-words text-sm font-medium">{nodeLabel(node)}{node.alias && node.name !== node.alias && <span className="ml-2 text-xs font-normal text-muted-foreground">{node.alias}</span>}</span>
                        <Row gap={0} className="shrink-0">
                          <Button type="button" size="icon" className="size-8" variant="ghost" disabled={locked || i === 0} aria-label={`上移 ${nodeLabel(node)}`} onClick={() => setRouteIds((c) => movePathNode(c, i, -1))}><ArrowUp /></Button>
                          <Button type="button" size="icon" className="size-8" variant="ghost" disabled={locked || i === route.length - 1} aria-label={`下移 ${nodeLabel(node)}`} onClick={() => setRouteIds((c) => movePathNode(c, i, 1))}><ArrowDown /></Button>
                          <Button type="button" size="icon" className="size-8" variant="ghost" disabled={locked} aria-label={`移除 ${nodeLabel(node)}`} onClick={() => setRouteIds((c) => c.filter((id) => id !== node.id))}><X /></Button>
                        </Row>
                      </li>
                    ))}
                  </ol>
                )}
                {route.length < MAX_PATH_NODES && selectable.length > 0 && (
                  <Choice
                    align="start"
                    label="按别名添加节点"
                    placeholder="按别名添加节点"
                    value="" disabled={locked}
                    onValueChange={(v) => { const id = Number(v); if (nodesById.has(id)) setRouteIds((c) => addPathNode(c, id)) }}
                  >
                    {selectable.map((n) => <SelectItem key={n.id} value={String(n.id)} textValue={n.alias || n.name}>{nodeLabel(n)}{n.alias && n.name !== n.alias ? ` · ${n.alias}` : ""}</SelectItem>)}
                  </Choice>
                )}
              </fieldset>
              <fieldset disabled={locked} className="min-w-0 space-y-2.5">
                <legend className="mb-2 text-sm font-semibold">测试目标</legend>
                <Choice
                  align="start"
                  label="测试目标"
                  placeholder={route.length ? "所选节点暂无可用目标" : "先添加测速节点"}
                  value={target} disabled={locked || !targets.size}
                  onValueChange={setTargetId}
                >
                  {[...targets].map((id) => <SelectItem key={id} value={id}>{targetLabel(id)}</SelectItem>)}
                </Choice>
                <p className="text-xs leading-relaxed text-muted-foreground">DNS 预设向公开解析器的任播 IP 发 ICMP。自定义目标由各节点本机配置。</p>
                {target && (latencyPlan[0]?.unsupported || downloadPlan[0]?.unsupported) && <p className="text-xs leading-relaxed text-muted-foreground">{latencyPlan[0]?.unsupported ?? downloadPlan[0]?.unsupported}。</p>}
              </fieldset>
            </div>
            <Stack space={3} className="border-t pt-4">
              <Cluster align="stretch">
                <Button type="button" disabled={!canRun(latencyPlan)} onClick={() => void launch("latency", latencyPlan)}><Play /> 测试所选链路</Button>
                <Button type="button" variant="outline" disabled={route.length < 3 || !canRun(comparePlan)} onClick={() => void launch("compare", comparePlan)}><Network /> 逐段对比</Button>
                <Button type="button" variant="outline" disabled={!canRun(downloadPlan)} onClick={() => void launch("download", downloadPlan)}><Download /> 测试下载</Button>
              </Cluster>
              <p className="text-xs leading-relaxed text-muted-foreground">选 3–4 个节点可逐段对比。从前两个节点开始，每次加一个节点，按顺序单独测试。每次下载样本最多 2 MiB，下载测速间隔至少 30 秒。</p>
            </Stack>
          </Card>
        )}

      {results.latency && <ProbeResults run={results.latency} busy={runningKind === "latency"} />}
      {results.download && <ProbeResults run={results.download} busy={runningKind === "download"} />}
      <dl className="grid gap-x-5 gap-y-3 px-1 text-xs leading-relaxed text-muted-foreground sm:grid-cols-3">
        <div><dt className="font-medium text-foreground">整条链路 RTT</dt><dd>实测请求沿所选节点往返的时间，包括节点间新建连接、认证和出口探测。</dd></div>
        <div><dt className="font-medium text-foreground">出口 ICMP RTT</dt><dd>最后一个节点实测到目标的 ICMP 往返时间。</dd></div>
        <div><dt className="font-medium text-foreground">下载速率</dt><dd>从首节点收到链路返回的下载响应头开始，按收到的样本大小与耗时计算。</dd></div>
      </dl>
    </Stack>
  )
}
