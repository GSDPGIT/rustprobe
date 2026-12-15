import { Flow, Stack } from "@/components/ui/layout"
import { Badge, Button } from "@/components/ui"
import { tableView } from "@/components/ui/DataGrid"
import { useState } from "react"
import { useCollection } from "@/lib/useCollection"
import { RefreshCw, RotateCcw, Trash2 } from "lucide-react"
import { ConfirmDialog, Segments } from "@/components/FieldKit"
import { api, type AlertLogItem, listReader } from "@/lib/controlClient"
import { savedNotice, useDialogSave, usePendingAction } from "@/lib/useDialogSave"
import { StatusPill } from "@/pages/fleet/fleetUi"

const audit = tableView({
  time: ["时间", "w-40", "tnum text-xs whitespace-nowrap text-muted-foreground"],
  status: ["状态 / HTTP", "w-28", "whitespace-nowrap"],
  channel: ["目标通道", "w-40", "text-xs whitespace-normal"],
  event: ["事件 / 节点", "w-36", "text-xs whitespace-normal"],
  message: ["通知摘要与错误详情", undefined, "max-w-md whitespace-normal text-xs"],
}, ["操作", "w-24 text-right", "text-right whitespace-nowrap"])

const DELIVERED = new Set(["ok", "sent", "success"])

const readLogs = listReader<AlertLogItem>("/notify-logs", "logs")

export function AlertLogsPanel() {
  const { rows, refresh, replace: setRows } = useCollection(readLogs)
  const [scope, setScope] = useState<"all" | "failed" | "ok">("all")
  const [loading, setLoading] = useState(false)
  const [retryingId, retry] = usePendingAction<number | null>(null)
  const [confirmPurge, setConfirmPurge] = useState(false)
  const [purging, purge] = useDialogSave()

  const all = rows ?? [], okCount = all.filter((i) => DELIVERED.has(i.status)).length
  const visible = all.filter((i) => scope === "all" || (scope === "ok" ? DELIVERED.has(i.status) : !DELIVERED.has(i.status)))

  const retryEntry = (id: number) => retry(id, async () => {
    await api(`/notify-logs/${id}/retry`, { method: "POST", body: "{}" })
    savedNotice("已重新投递该告警通知", refresh)
  })
  const purgeLogs = () => purge(async () => {
    await api("/notify-logs", { method: "DELETE" })
    savedNotice("已清空告警投递日志")
    setConfirmPurge(false)
    setRows([])
  })

  return (
    <Stack>
      <Flow wrap split>
        <Segments label="按投递结果筛选" value={scope} onPick={setScope} options={[{ key: "all", label: `全部 (${all.length})` }, { key: "failed", label: `失败 (${all.length - okCount})` }, { key: "ok", label: `成功 (${okCount})` }]} />
        <Flow>
          <Button size="sm" variant="outline" disabled={loading} onClick={() => { setLoading(true); void refresh().finally(() => setLoading(false)) }}><RefreshCw className={`size-3.5 ${loading ? "animate-spin" : ""}`} /> 刷新</Button>
          <Button size="sm" variant="outline" disabled={!all.length} onClick={() => setConfirmPurge(true)}><Trash2 className="size-3.5 text-destructive" /> 清空日志</Button>
        </Flow>
      </Flow>
      <audit.Table actions empty={!visible.length && (all.length ? "当前筛选条件下没有日志" : "暂无告警投递记录")}>
        {visible.map((entry) => {
          const ok = DELIVERED.has(entry.status)
          return audit.row(entry.id, {
            time: new Date(entry.created_at * 1000).toLocaleString("zh-CN"),
            status: <Flow gap={1.5}><StatusPill tone={ok ? "ok" : "crit"}>{ok ? "成功" : "失败"}</StatusPill>{entry.http_code !== null && entry.http_code > 0 && <span className="tnum text-xs text-muted-foreground">{entry.http_code}</span>}</Flow>,
            channel: <><div className="font-medium">{entry.channel_name || "默认渠道"}</div>{entry.channel_kind && <div className="text-[11px] uppercase text-muted-foreground">{entry.channel_kind}</div>}</>,
            event: <><Badge variant="secondary" className="px-1.5 py-0 text-[10px] font-normal">{entry.event}</Badge>{entry.node_name && <div className="mt-0.5 truncate text-muted-foreground">{entry.node_name}</div>}</>,
            message: <>
              <div className="font-medium">{entry.title}</div>
              {entry.message && <div className="line-clamp-2 text-[11px] text-muted-foreground">{entry.message}</div>}
              {entry.error_msg && <div className="mt-1 rounded bg-destructive/10 px-2 py-1 font-mono text-[11px] text-destructive">{entry.error_msg}</div>}
            </>,
          }, <Button size="xs" variant={ok ? "ghost" : "outline"} disabled={retryingId === entry.id} onClick={() => retryEntry(entry.id)}><RotateCcw className={`size-3 ${retryingId === entry.id ? "animate-spin" : ""}`} />{retryingId === entry.id ? "重试中" : "重试投递"}</Button>)
        })}
      </audit.Table>
      {confirmPurge && <ConfirmDialog title="清空全部告警投递审计日志？" description="历史投递记录将被清空，不影响已配置的通知通道与告警规则。" confirmLabel="确认清空" busy={purging} onClose={() => setConfirmPurge(false)} onConfirm={purgeLogs} />}
    </Stack>
  )
}
