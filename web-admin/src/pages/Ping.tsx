import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react"
import { HeartPulse, Pencil, Plus, RefreshCw, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, Segments } from "@/components/common"
import { DragHandle, useDragOrder } from "@/components/drag"
import {
  Badge,
  Button,
  Card,
  Columns,
  Row,
  Skeleton,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui"
import { api, fetchLatencyMatrix, summarizeLatencyHealth, type LatencyMatrixResponse, type Node, type PingTask, type UserRole } from "@/lib/api"
import { DomainWatchesFold } from "./probes/DomainWatchesPanel"
import { CertDaysBadge, JitterBadge, PingByNode, PingForm, StatusBadge } from "./probes/ProbeDialogs"
import { PushMonitorsFold } from "./probes/PushMonitorsPanel"

const LazyPathProbes = lazy(() => import("@/pages/PathProbes").then((m) => ({ default: m.PathProbes })))

const scoreTone = (s: number, solid = false) =>
  s >= 85 ? (solid ? "bg-emerald-500" : "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300")
    : s >= 65 ? (solid ? "bg-sky-500" : "bg-sky-500/15 text-sky-700 dark:text-sky-300")
    : s >= 45 ? (solid ? "bg-amber-500" : "bg-amber-500/15 text-amber-700 dark:text-amber-300")
    : (solid ? "bg-destructive" : "bg-destructive/15 text-destructive")

export function Ping({ nodes, site = "", role = "admin", initialTab = "probe", onTabChange }: { nodes: Node[]; site?: string; role?: UserRole; initialTab?: "probe" | "path"; onTabChange?: (next: "probe" | "path") => void }) {
  const isAdmin = role === "admin"
  const [tabSel, setTabSel] = useState<{ src: "probe" | "path"; val: "probe" | "path" } | null>(null)
  const tab: "probe" | "path" = !isAdmin ? "probe" : tabSel?.src === initialTab ? tabSel.val : initialTab

  const [tasks, setTasks] = useState<PingTask[] | null>(null)
  const [matrix, setMatrix] = useState<LatencyMatrixResponse | null>(null)
  const [spinning, setSpinning] = useState(false)
  const [editing, setEditing] = useState<Partial<PingTask> | null>(null)
  const [removing, setRemoving] = useState<PingTask | null>(null)
  const [delBusy, setDelBusy] = useState(false)
  const [mode, setMode] = useState<"task" | "node">("task")
  const revRef = useRef(0)

  const pickTab = (next: "probe" | "path") => { setTabSel({ src: initialTab, val: next }); onTabChange?.(next) }

  const reload = useCallback(() => {
    const rev = ++revRef.current
    void fetchLatencyMatrix(24)
      .then((result) => {
        if (rev === revRef.current) setMatrix(result)
      })
      .catch((err: Error) => {
        if (rev !== revRef.current) return
        setMatrix(null)
        toast.error(`延迟排行加载失败：${err.message}`)
      })
    return api<{ tasks: PingTask[] }>("/ping-tasks")
      .then((r) => rev === revRef.current && setTasks(r.tasks))
      .catch((e: Error) => { if (rev === revRef.current) { toast.error(e.message); setTasks((p) => p ?? []) } })
      .finally(() => { if (rev === revRef.current) setSpinning(false) })
  }, [])

  useEffect(() => { void reload(); const r = revRef; return () => { r.current++ } }, [nodes.length, reload])

  const health = useMemo(() => summarizeLatencyHealth(nodes, matrix), [nodes, matrix])
  const drag = useDragOrder(tasks ?? [], "ping-tasks", reload)

  const doDelete = async () => {
    if (!removing) return
    setDelBusy(true)
    try { await api(`/ping-tasks/${removing.id}`, { method: "DELETE" }); toast.success("监控已删除"); setRemoving(null); void reload() }
    catch (e) { toast.error((e as Error).message) } finally { setDelBusy(false) }
  }

  if (!isAdmin && !tasks) return null

  return (
    <Stack>
      {isAdmin && (
        <Row wrap split>
          <Segments label="探测模块" value={tab} onPick={pickTab} options={[{ key: "probe", label: "主动拨测" }, { key: "path", label: "链路测速" }]} />
        </Row>
      )}
      {isAdmin && tab === "path" ? (
        <Suspense fallback={<Skeleton className="h-48 w-full" aria-label="加载链路测速" />}><LazyPathProbes /></Suspense>
      ) : tasks ? (
        <>
          {tasks.length > 0 && health.items.length > 0 && health.fleetAvgScore !== null && (
            <Card className="gap-3 p-4">
              <Row wrap split>
                <Row>
                  <HeartPulse className="size-4 text-primary" />
                  <h3 className="text-sm font-medium">24h 线路健康评分与劣化预警</h3>
                  <Badge variant="secondary" className={`tnum font-semibold ${scoreTone(health.fleetAvgScore)}`}>全网均分 {health.fleetAvgScore}</Badge>
                </Row>
                <Row wrap gap={1} title="各节点 24h 健康热力条（点击切换按节点查看）">
                  {health.items.map(({ node, health: h }) => (
                    <button key={node.id} type="button" onClick={() => setMode("node")} title={`${node.name} · 健康分 ${h.score}/100${h.avgMs !== null ? ` · 均延迟 ${Math.round(h.avgMs)}ms` : " · 全超时"} · 抖动 ±${Math.round(h.avgJitter)}ms · 丢包 ${h.avgLoss.toFixed(1)}%`} className={`h-4 w-2.5 rounded-[3px] transition-transform hover:scale-125 ${scoreTone(h.score, true)}`} aria-label={`${node.name} 健康分 ${h.score}`} />
                  ))}
                </Row>
              </Row>
              {(health.lowestScore.length > 0 || health.topJitter.length > 0 || health.topLoss.length > 0) && (
                <Columns columns={3} gap={2} className="border-t pt-2.5 text-xs">
                  <Stack space={1}>
                    <div className="text-[11px] font-medium text-muted-foreground">健康分最低 Top 3</div>
                    {health.lowestScore.length ? <Row wrap align="stretch" gap={1.5}>{health.lowestScore.map(({ node, health: h }) => <Badge key={`low-${node.id}`} variant="secondary" className="tnum font-normal">{node.name} · {h.score}分</Badge>)}</Row> : <span className="text-[11px] text-emerald-600 dark:text-emerald-400">全部节点表现良好 (≥85)</span>}
                  </Stack>
                  <Stack space={1}>
                    <div className="text-[11px] font-medium text-muted-foreground">抖动最大 Top 3</div>
                    {health.topJitter.length ? <Row wrap align="stretch" gap={1.5}>{health.topJitter.map(({ node, health: h }) => <Badge key={`jit-${node.id}`} variant="secondary" className="tnum bg-amber-500/12 font-normal text-amber-700 dark:text-amber-300">{node.name} · ±{Math.round(h.avgJitter)}ms</Badge>)}</Row> : <span className="text-[11px] text-muted-foreground">暂无明显抖动 (&lt;5ms)</span>}
                  </Stack>
                  <Stack space={1}>
                    <div className="text-[11px] font-medium text-muted-foreground">丢包偏高 Top 3</div>
                    {health.topLoss.length ? <Row wrap align="stretch" gap={1.5}>{health.topLoss.map(({ node, health: h }) => <Badge key={`loss-${node.id}`} variant="secondary" className="tnum bg-destructive/12 font-normal text-destructive">{node.name} · {h.avgLoss.toFixed(1)}%</Badge>)}</Row> : <span className="text-[11px] text-muted-foreground">暂无异常丢包 (&lt;0.5%)</span>}
                  </Stack>
                </Columns>
              )}
            </Card>
          )}
          <Row wrap split>
            <Segments label="视图" value={mode} onPick={setMode} options={[{ key: "task", label: "按探测任务" }, { key: "node", label: "按节点分配" }]} />
            <Row>
              <Button variant="outline" size="icon" disabled={spinning} onClick={() => { setSpinning(true); void reload() }} title="刷新状态与证书天数" aria-label="刷新状态与证书天数"><RefreshCw className={`size-4 ${spinning ? "animate-spin" : ""}`} /></Button>
              {isAdmin && <Button onClick={() => setEditing({ name: "", target: "", interval: 60, kind: "tcp", expect_code: 0, expect_keyword: "", nodes: nodes.map((n) => n.id), auto_join: true, card_pin: false, chain: "" })}><Plus /> 添加监控</Button>}
            </Row>
          </Row>
          {mode === "node" ? <PingByNode nodes={nodes} tasks={tasks} isAdmin={isAdmin} reload={() => void reload()} /> : (
            <Card variant="table">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead className="w-[19%]">名称</TableHead><TableHead className="w-[29%]">协议 / 目标</TableHead><TableHead className="w-[22%]">状态 / 抖动 / 证书</TableHead><TableHead className="w-[9%]">间隔</TableHead><TableHead className="w-[13%]">运行节点</TableHead>
                    {isAdmin && <TableHead className="text-right">操作</TableHead>}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {drag.order.map((t) => {
                    const http = t.kind === "http"
                    const icmp = t.kind === "icmp"
                    const rules = [http && (t.expect_code ?? 0) > 0 ? `期望 ${t.expect_code}` : "", http && t.expect_keyword ? `含「${t.expect_keyword}」` : ""].filter(Boolean)
                    return (
                      <TableRow key={t.id} {...(isAdmin ? drag.row(t.id) : {})}>
                        <TableCell className="font-medium whitespace-normal">
                          <Row wrap gap={1.5}>
                            {isAdmin && <DragHandle {...drag.handle(t.id)} name={t.name} />}
                            <span className="text-balance break-keep">{t.name}</span>
                            {t.card_pin && <Badge variant="outline" className="border-amber-500/35 bg-amber-500/10 px-1.5 py-0 text-[11px] font-normal text-amber-700 dark:text-amber-300">置顶卡片</Badge>}
                          </Row>
                          {t.chain && <div className={`mt-0.5 truncate text-xs font-normal text-muted-foreground ${isAdmin ? "pl-6" : ""}`} title={t.chain}>{t.chain}</div>}
                        </TableCell>
                        <TableCell className="whitespace-normal">
                          <Row wrap gap={1.5}>
                            <Badge variant={http ? "secondary" : "outline"} className={`px-1.5 py-0 text-[11px] font-medium uppercase ${icmp ? "border-cyan-500/35 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300" : ""}`}>{http ? "HTTP" : icmp ? "ICMP" : "TCP"}</Badge>
                            <span className="tnum text-sm break-all">{t.target}</span>
                          </Row>
                          {rules.length > 0 && <div className="tnum mt-0.5 text-xs text-muted-foreground">{rules.join(" · ")}</div>}
                        </TableCell>
                        <TableCell>
                          {t.last_status != null || t.last_cert_days != null || t.last_jitter != null ? (
                            <Row wrap gap={1.5}>
                              {http && t.last_status != null && <StatusBadge code={t.last_status} expectCode={t.expect_code} />}
                              {http && t.last_cert_days != null && <CertDaysBadge days={t.last_cert_days} />}
                              {t.last_jitter != null && <JitterBadge ms={t.last_jitter} />}
                            </Row>
                          ) : <span className="text-xs text-muted-foreground">{http ? "等待上报" : icmp ? "ICMP 真 Ping" : "TCP 握手测速"}</span>}
                        </TableCell>
                        <TableCell className="tnum text-sm">{t.interval}s</TableCell>
                        <TableCell className="tnum text-sm whitespace-nowrap text-muted-foreground">
                          {t.nodes.length > 0 && t.nodes.length === nodes.length ? "全部" : `${t.nodes.length} 个`}
                          {t.auto_join && <Badge variant="outline" className="ml-1.5 font-normal">自动加入</Badge>}
                        </TableCell>
                        {isAdmin && (
                          <TableCell className="text-right whitespace-nowrap">
                            <Button variant="ghost" size="icon" onClick={() => setEditing(t)} title="编辑监控" aria-label="编辑监控"><Pencil /></Button>
                            <Button variant="ghost" size="icon" onClick={() => setRemoving(t)} title="删除监控" aria-label="删除监控"><Trash2 className="text-destructive" /></Button>
                          </TableCell>
                        )}
                      </TableRow>
                    )
                  })}
                  {tasks.length === 0 && (
                    <TableRow><TableCell colSpan={isAdmin ? 6 : 5} className="py-10 text-center text-sm text-muted-foreground">还没有服务拨测任务。支持各节点独立发起 TCP 端口握手或 HTTP / HTTPS 状态码、关键词与 SSL 证书到期监控。</TableCell></TableRow>
                  )}
                </TableBody>
              </Table>
            </Card>
          )}
          {isAdmin && <DomainWatchesFold isAdmin />}
          <PushMonitorsFold site={site} nodes={nodes} isAdmin={isAdmin} />
          {isAdmin && editing && <PingForm task={editing} nodes={nodes} onClose={() => setEditing(null)} onSaved={() => void reload()} />}
          {isAdmin && removing && <ConfirmDialog title={`删除监控「${removing.name}」？`} description="该监控及其历史延迟与证书记录一并删除，不可恢复。" confirmLabel="删除监控" busy={delBusy} onClose={() => setRemoving(null)} onConfirm={doDelete} />}
        </>
      ) : null}
    </Stack>
  )
}
