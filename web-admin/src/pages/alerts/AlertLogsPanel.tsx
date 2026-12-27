import { savedNotice, useCollection, useDialogSave, usePendingAction, useState } from "@/lib/editor"
import { Badge, Button, Flow, stack } from "@/components/ui"
import { tableView } from "@/components/ui/DataGrid"
import { RefreshCw, RotateCcw, Trash2 } from "lucide-react"
import { ConfirmDialog, Segments } from "@/components/FieldKit"
import { readAlertLogs, retryAlertLog, clearAlertLogs, type LogEntry } from "@/lib/controlClient"
import { StatusPill } from "@/pages/fleet/fleetUi"

const audit = tableView({
  time: ["时间", "w-40", "tnum text-xs whitespace-nowrap text-muted-foreground"],
  status: ["状态 / HTTP", "w-28", "whitespace-nowrap"],
  channel: ["目标通道", "w-40", "text-xs whitespace-normal"],
  event: ["事件 / 节点", "w-36", "text-xs whitespace-normal"],
  message: ["通知摘要与错误详情", undefined, "max-w-md whitespace-normal text-xs"],
}, ["操作", "w-24 text-right", "text-right whitespace-nowrap"])

const DELIVERED = new Set(["ok", "sent", "success"])

export function AlertLogsPanel() {
  const { rows, refresh, replace: setRows } = useCollection(readAlertLogs)
  const [scope, setScope] = useState<"all" | "failed" | "ok">("all")
  const [loading, reload] = useDialogSave()
  const [retryingId, retry] = usePendingAction<number | null>(null)
  const [confirmPurge, setConfirmPurge] = useState<{ id: number; oldest: number; revision: string; count: number } | null>(null)
  const [purging, purge] = useDialogSave()

  const all = rows ?? []
  const visible: LogEntry[] = scope === "all" ? all : []
  let okCount = 0
  for (const row of all) {
    const ok = DELIVERED.has(row.status)
    if (ok) okCount++
    if (scope !== "all" && ok === (scope === "ok")) visible.push(row)
  }

  const retryEntry = (entry: LogEntry) => retry(entry.id, async () => {
    await retryAlertLog(entry)
    savedNotice("已重新投递该告警通知")
  }, { onSettled: refresh })
  const purgeLogs = () => purge(async () => {
    if (!confirmPurge) return
    await clearAlertLogs(confirmPurge)
    setRows(rows => rows?.filter(entry => entry.revision !== confirmPurge.revision || entry.id > confirmPurge.id || entry.id < confirmPurge.oldest) ?? null)
    savedNotice("已清理确认范围内的告警投递日志")
  }, { onSettled: () => { setConfirmPurge(null); void refresh() } })

  return stack({},
    <Flow wrap split>
      <Segments label="按投递结果筛选" value={scope} onPick={setScope} options={[{ key: "all", label: `全部 (${all.length})` }, { key: "failed", label: `失败 (${all.length - okCount})` }, { key: "ok", label: `成功 (${okCount})` }]} />
      <Flow>
        <Button size="sm" variant="outline" disabled={loading} onClick={() => reload(refresh)}><RefreshCw className={`size-3.5 ${loading ? "animate-spin" : ""}`} /> 刷新</Button>
        <Button size="sm" variant="outline" disabled={!all.length || loading || purging || retryingId !== null} onClick={() => setConfirmPurge({ id: all[0].id, oldest: all[all.length - 1].id, revision: all[0].revision, count: all.length })}><Trash2 className="size-3.5 text-destructive" /> 清空日志</Button>
      </Flow>
    </Flow>,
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
        }, entry.route_recorded !== true
          ? <span className="text-xs text-muted-foreground" title="无法核实原接收方，旧日志仅供查看">仅供查看</span>
          : <Button size="xs" variant={ok ? "ghost" : "outline"} disabled={retryingId !== null || !!confirmPurge} onClick={() => retryEntry(entry)}><RotateCcw className={`size-3 ${retryingId === entry.id ? "animate-spin" : ""}`} />{retryingId === entry.id ? "重试中" : "重试投递"}</Button>)
      })}
    </audit.Table>,
    confirmPurge && <ConfirmDialog title="清空已加载的告警投递日志？" description={`将删除全部筛选分类中已加载的 ${confirmPurge.count} 条历史记录。此后新增的投递记录会保留。`} confirmLabel="确认清空" busy={purging} onClose={() => setConfirmPurge(null)} onConfirm={purgeLogs} />,
  )
}
