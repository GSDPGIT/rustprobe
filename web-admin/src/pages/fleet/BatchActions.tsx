import { useEffect, useState } from "react"
import { toast } from "sonner"
import { Field, Segments, TextField } from "@/components/common"
import { Badge, Button, Choice, Columns, Row, SelectItem, Stack } from "@/components/ui"
import { api, batchNodes, type Node, type PingTask } from "@/lib/api"
import { GroupInput } from "@/pages/fleet/FleetDialogs"
import { DialogFormShell } from "@/pages/fleet/fleetUi"

const CYCLES: readonly [string, string][] = [
  ["monthly", "月付 (monthly)"], ["quarterly", "季付 (quarterly)"], ["semiannual", "半年付 (semiannual)"],
  ["yearly", "年付 (yearly)"], ["biennial", "两年付 (biennial)"], ["triennial", "三年付 (triennial)"], ["once", "一次性买断 (once)"],
]

export function BatchGroupModal({ ids, nodes, onClose, onDone }: { ids: number[]; nodes: Node[]; onClose: () => void; onDone: () => void }) {
  const [group, setGroup] = useState(""), [busy, setBusy] = useState(false)
  const clean = group.trim()
  async function submit(e: React.FormEvent) {
    e.preventDefault(); setBusy(true)
    try {
      await batchNodes({ ids, action: "set_group", group: clean })
      toast.success(clean ? `已将 ${ids.length} 台节点设为分组「${clean}」` : `已将 ${ids.length} 台节点移出分组`); onDone()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }
  return (
    <DialogFormShell title="批量修改分组" description={`已选中 ${ids.length} 台节点，留空保存表示移出分组。`} onClose={onClose} onSubmit={submit} submitDisabled={busy} submitLabel={clean ? `设为「${clean}」` : "移出分组"}>
      <Field label="目标分组" hint="公开页可见，最多 13 字"><GroupInput nodes={nodes} value={group} onChange={setGroup} /></Field>
    </DialogFormShell>
  )
}

export function BatchBillingModal({ ids, onClose, onDone }: { ids: number[]; onClose: () => void; onDone: () => void }) {
  const [cycle, setCycle] = useState("monthly"), [currency, setCurrency] = useState("CNY"), [busy, setBusy] = useState(false)
  async function submit(e: React.FormEvent) {
    e.preventDefault()
    const iso = currency.trim().toUpperCase()
    if (!/^[A-Z]{3}$/.test(iso)) return void toast.error("请填写 3 个字母的 ISO 货币代码，如 CNY、USD、HKD")
    setBusy(true)
    try { await batchNodes({ ids, action: "set_billing", billing_cycle: cycle, currency: iso }); toast.success(`已批量更新 ${ids.length} 台节点的计费周期与币种`); onDone() }
    catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }
  return (
    <DialogFormShell title="批量修改计费周期与币种" description={`统一设置已选中的 ${ids.length} 台节点的计费周期与结算货币。`} onClose={onClose} onSubmit={submit} submitDisabled={busy} submitLabel={`应用到 ${ids.length} 台`}>
      <Columns>
        <Field label="计费周期">
          <Choice value={cycle} onValueChange={setCycle}>
            {CYCLES.map(([val, lbl]) => <SelectItem key={val} value={val}>{lbl}</SelectItem>)}
          </Choice>
        </Field>
        <TextField
          label="结算币种"
          hint="如 CNY、USD、EUR、HKD、JPY"
          maxLength={3}
          spellCheck={false}
          className="uppercase"
          value={currency}
          onValue={setCurrency}
          placeholder="CNY"
        />
      </Columns>
    </DialogFormShell>
  )
}

export function BatchPingBindModal({ ids, onClose, onDone }: { ids: number[]; onClose: () => void; onDone: () => void }) {
  const [tasks, setTasks] = useState<PingTask[] | null>(null), [picked, setPicked] = useState<Set<number>>(new Set())
  const [mode, setMode] = useState<"bind_ping_tasks" | "unbind_ping_tasks">("bind_ping_tasks"), [busy, setBusy] = useState(false)

  useEffect(() => {
    let alive = true
    api<{ tasks?: PingTask[] } | PingTask[]>("/ping-tasks")
      .then((res) => { if (alive) setTasks(Array.isArray(res) ? res : (res.tasks ?? [])) })
      .catch((err: Error) => { if (alive) { toast.error(err.message); setTasks([]) } })
    return () => { alive = false }
  }, [])

  const toggle = (id: number) => setPicked((prev) => { const next = new Set(prev); if (next.has(id)) next.delete(id); else next.add(id); return next })

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    const taskIds = [...picked]
    if (!taskIds.length) return void toast.error("请至少勾选一个探测任务")
    setBusy(true)
    try {
      const res = await batchNodes({ ids, action: mode, task_ids: taskIds })
      toast.success(mode === "bind_ping_tasks" ? `已为 ${ids.length} 台节点批量绑定 ${taskIds.length} 项探测任务（新增 ${res.affected ?? 0} 条绑定）` : `已为 ${ids.length} 台节点批量解除 ${taskIds.length} 项探测任务（移除 ${res.affected ?? 0} 条绑定）`)
      onDone()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <DialogFormShell title="批量绑定 / 解绑探测任务" description={`为已选中的 ${ids.length} 台节点一键追加或解除三网 TCP / ICMP / HTTP 监控项，下发后实时生效。`}
      maxWidth="sm:max-w-lg" locked={busy} onClose={onClose} onSubmit={submit} submitDisabled={busy || picked.size === 0}
      submitLabel={busy ? "处理中…" : mode === "bind_ping_tasks" ? `绑定 ${picked.size} 项到 ${ids.length} 台` : `解绑 ${picked.size} 项（${ids.length} 台）`}>
      <Row wrap split>
        <Segments label="绑定模式" value={mode} onPick={setMode} options={[{ key: "bind_ping_tasks", label: "批量追加绑定" }, { key: "unbind_ping_tasks", label: "批量解除绑定" }]} />
        {tasks && tasks.length > 0 && (
          <Row gap={1.5} className="text-xs">
            <Button type="button" size="xs" variant="ghost" onClick={() => setPicked(new Set(tasks.map((t) => t.id)))}>全选</Button>
            <Button type="button" size="xs" variant="ghost" onClick={() => setPicked(new Set())}>清空</Button>
          </Row>
        )}
      </Row>
      <Stack space={1.5} className="max-h-64 overflow-y-auto rounded-lg border p-2">
        {tasks === null ? <p className="py-6 text-center text-xs text-muted-foreground">正在加载探测任务列表…</p>
          : !tasks.length ? <p className="py-6 text-center text-xs text-muted-foreground">暂无可用探测任务，请先在「网络拨测」中添加</p>
          : tasks.map((t) => {
            const on = picked.has(t.id)
            return (
              <label key={t.id} className={`flex cursor-pointer items-center justify-between gap-2 rounded-md border px-2.5 py-2 text-xs transition-colors ${on ? "border-primary/40 bg-primary/8" : "border-transparent hover:bg-muted/50"}`}>
                <span className="flex min-w-0 items-center gap-2">
                  <input type="checkbox" checked={on} onChange={() => toggle(t.id)} className="size-3.5 accent-primary" />
                  <span className="truncate font-medium text-foreground">{t.name}</span>
                  <Badge variant="outline" className="px-1 py-0 text-[10px] font-normal uppercase">{t.kind}</Badge>
                </span>
                <span className="tnum shrink-0 font-mono text-[11px] text-muted-foreground">{t.target}</span>
              </label>
            )
          })}
      </Stack>
    </DialogFormShell>
  )
}
