import { useCallback, useEffect, useState } from "react"
import { RefreshCw, RotateCcw, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, Segments } from "@/components/common"
import {
  Badge,
  Button,
  Card,
  Row,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui"
import { api, type AlertLogItem } from "@/lib/api"
import { StatusPill } from "@/pages/fleet/fleetUi"

const DELIVERED = new Set(["ok", "sent", "success"])

export function AlertLogsPanel() {
  const [rows, setRows] = useState<AlertLogItem[] | null>(null), [scope, setScope] = useState<"all" | "failed" | "ok">("all")
  const [loading, setLoading] = useState(false), [retryingId, setRetryingId] = useState<number | null>(null)
  const [confirmPurge, setConfirmPurge] = useState(false), [purging, setPurging] = useState(false)

  const refresh = useCallback(() => api<{ logs?: AlertLogItem[] } | AlertLogItem[]>("/notify-logs")
    .then((res) => setRows(Array.isArray(res) ? res : (res.logs ?? [])))
    .catch((err: Error) => { toast.error(err.message); setRows((p) => p ?? []) })
    .finally(() => setLoading(false)), [])
  useEffect(() => { void refresh() }, [refresh])

  const all = rows ?? [], okCount = all.filter((i) => DELIVERED.has(i.status)).length
  const visible = all.filter((i) => scope === "all" || (scope === "ok" ? DELIVERED.has(i.status) : !DELIVERED.has(i.status)))

  async function retryEntry(id: number) {
    setRetryingId(id)
    try { await api(`/notify-logs/${id}/retry`, { method: "POST", body: "{}" }); toast.success("已重新投递该告警通知"); void refresh() }
    catch (err) { toast.error((err as Error).message) } finally { setRetryingId(null) }
  }
  async function purgeLogs() {
    setPurging(true)
    try { await api("/notify-logs", { method: "DELETE" }); toast.success("已清空告警投递日志"); setConfirmPurge(false); setRows([]) }
    catch (err) { toast.error((err as Error).message) } finally { setPurging(false) }
  }

  return (
    <Stack>
      <Row wrap split>
        <Segments label="按投递结果筛选" value={scope} onPick={setScope} options={[{ key: "all", label: `全部 (${all.length})` }, { key: "failed", label: `失败 (${all.length - okCount})` }, { key: "ok", label: `成功 (${okCount})` }]} />
        <Row>
          <Button size="sm" variant="outline" disabled={loading} onClick={() => { setLoading(true); void refresh() }}><RefreshCw className={`size-3.5 ${loading ? "animate-spin" : ""}`} /> 刷新</Button>
          <Button size="sm" variant="outline" disabled={!all.length} onClick={() => setConfirmPurge(true)}><Trash2 className="size-3.5 text-destructive" /> 清空日志</Button>
        </Row>
      </Row>
      <Card variant="table">
        <Table>
          <TableHeader><TableRow><TableHead className="w-40">时间</TableHead><TableHead className="w-28">状态 / HTTP</TableHead><TableHead className="w-40">目标通道</TableHead><TableHead className="w-36">事件 / 节点</TableHead><TableHead>通知摘要与错误详情</TableHead><TableHead className="w-24 text-right">操作</TableHead></TableRow></TableHeader>
          <TableBody>
            {visible.map((entry) => {
              const ok = DELIVERED.has(entry.status)
              return (
                <TableRow key={entry.id}>
                  <TableCell className="tnum text-xs whitespace-nowrap text-muted-foreground">{new Date(entry.created_at * 1000).toLocaleString("zh-CN")}</TableCell>
                  <TableCell className="whitespace-nowrap"><Row gap={1.5}><StatusPill tone={ok ? "ok" : "crit"}>{ok ? "成功" : "失败"}</StatusPill>{entry.http_code !== null && entry.http_code > 0 && <span className="tnum text-xs text-muted-foreground">{entry.http_code}</span>}</Row></TableCell>
                  <TableCell className="text-xs whitespace-normal"><div className="font-medium">{entry.channel_name || "默认渠道"}</div>{entry.channel_kind && <div className="text-[11px] uppercase text-muted-foreground">{entry.channel_kind}</div>}</TableCell>
                  <TableCell className="text-xs whitespace-normal"><Badge variant="secondary" className="px-1.5 py-0 text-[10px] font-normal">{entry.event}</Badge>{entry.node_name && <div className="mt-0.5 truncate text-muted-foreground">{entry.node_name}</div>}</TableCell>
                  <TableCell className="max-w-md whitespace-normal text-xs">
                    <div className="font-medium">{entry.title}</div>
                    {entry.message && <div className="line-clamp-2 text-[11px] text-muted-foreground">{entry.message}</div>}
                    {entry.error_msg && <div className="mt-1 rounded bg-destructive/10 px-2 py-1 font-mono text-[11px] text-destructive">{entry.error_msg}</div>}
                  </TableCell>
                  <TableCell className="text-right whitespace-nowrap">
                    <Button size="xs" variant={ok ? "ghost" : "outline"} disabled={retryingId === entry.id} onClick={() => retryEntry(entry.id)}><RotateCcw className={`size-3 ${retryingId === entry.id ? "animate-spin" : ""}`} />{retryingId === entry.id ? "重试中" : "重试投递"}</Button>
                  </TableCell>
                </TableRow>
              )
            })}
            {!visible.length && <TableRow><TableCell colSpan={6} className="py-10 text-center text-sm text-muted-foreground">{all.length ? "当前筛选条件下没有日志" : "暂无告警投递记录"}</TableCell></TableRow>}
          </TableBody>
        </Table>
      </Card>
      {confirmPurge && <ConfirmDialog title="清空全部告警投递审计日志？" description="历史投递记录将被清空，不影响已配置的通知通道与告警规则。" confirmLabel="确认清空" busy={purging} onClose={() => setConfirmPurge(false)} onConfirm={purgeLogs} />}
    </Stack>
  )
}
