import { useCallback, useEffect, useMemo, useState } from "react"
import { Copy, HeartPulse, Pencil, Plus, RefreshCw, Sparkles, Terminal, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, Command, ConfirmDialog, copy, Field, OptionRow, Segments, TextField } from "@/components/common"
import { CountryBadge } from "@/components/Flag"
import { Badge, Button, Choice, Input, Row, SelectItem, Stack, Switch } from "@/components/ui"
import { createPushMonitor, deletePushMonitor, listPushMonitors, pushMonitorCurl, pushMonitorE2EScript, updatePushMonitor, type Node, type PushMonitor } from "@/lib/api"
import { DialogFormShell, StatusPill } from "@/pages/fleet/fleetUi"
import { HTTP_PROBE_PRESETS } from "./ProbeDialogs"

type PlaceKind = "standard" | "card" | "active" | "exit"

function parsePlace(rawGroup?: string): { mode: PlaceKind; exitTag: string } {
  const raw = (rawGroup || "").trim(), low = raw.toLowerCase()
  if (low === "card" || low === "active") return { mode: low, exitTag: "" }
  if (low.startsWith("exit:")) return { mode: "exit", exitTag: raw.slice(5).trim() }
  return { mode: "standard", exitTag: "" }
}

const formatPlace = (mode: PlaceKind, tag: string) =>
  mode === "card" || mode === "active" ? mode : mode === "exit" && tag.trim() ? `exit:${tag.trim()}` : ""

function placeBadge(groupName?: string, nodeId?: number | null): { label: string; cls: string } {
  const { mode, exitTag } = parsePlace(groupName)
  if (mode === "card") return { label: "仅卡片展示", cls: "border-violet-500/35 bg-violet-500/10 text-violet-700 dark:text-violet-300" }
  if (mode === "active") return { label: "顶栏动态主出口", cls: "border-amber-500/35 bg-amber-500/10 text-amber-700 dark:text-amber-300" }
  if (mode === "exit") return { label: exitTag ? `顶栏备用 (${exitTag})` : "顶栏备用出口", cls: "border-cyan-500/35 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300" }
  return { label: nodeId != null ? "顶栏 + 卡片" : "仅顶栏展示", cls: "border-sky-500/35 bg-sky-500/10 text-sky-700 dark:text-sky-300" }
}

function SnippetPanel({ origin, monitor, defaultMode = "curl" }: { origin: string; monitor: PushMonitor; defaultMode?: "curl" | "e2e" }) {
  const [tab, setTab] = useState<"curl" | "e2e">(defaultMode), [probeUrl, setProbeUrl] = useState("https://www.google.com/generate_204")
  const tokenOrUrl = monitor.token?.trim() || monitor.push_url?.trim() || monitor.url?.trim() || ""
  const snippet = tab === "curl" ? pushMonitorCurl(origin, monitor) : pushMonitorE2EScript(origin, tokenOrUrl, probeUrl)
  return (
    <Stack space={2.5} className="rounded-lg border bg-background/80 p-3 text-xs">
      <Row wrap split>
        <Segments label="上报脚本模式" value={tab} onPick={setTab} options={[{ key: "curl", label: "一行 curl 心跳" }, { key: "e2e", label: "家庭→中转→落地 E2E 探测脚本" }]} />
        <Button size="xs" variant="outline" onClick={() => copy(snippet, tab === "curl" ? "已复制打卡 curl 命令" : "已复制 E2E 探测脚本")}><Copy className="size-3" /> {tab === "curl" ? "一键复制 curl" : "一键复制 E2E 脚本"}</Button>
      </Row>
      {tab === "e2e" && (
        <Stack space={2}>
          <Row wrap>
            <span className="shrink-0 text-muted-foreground">探测目标 URL：</span>
            <Input value={probeUrl} onChange={(e) => setProbeUrl(e.target.value)} spellCheck={false} className="h-7 min-w-48 flex-1 font-mono text-xs" placeholder="https://cp.cloudflare.com/generate_204" />
          </Row>
          <Row wrap gap={1.5}>
            <span className="text-[11px] text-muted-foreground">常用预设：</span>
            {HTTP_PROBE_PRESETS.map((p) => (
              <button key={p.url} type="button" onClick={() => setProbeUrl(p.url)}
                className={`rounded-md border px-2 py-0.5 text-[11px] transition-colors ${probeUrl.trim() === p.url ? "border-primary bg-primary/10 font-medium text-primary" : "border-border bg-muted/35 text-muted-foreground hover:bg-muted hover:text-foreground"}`}>{p.label}</button>
            ))}
          </Row>
        </Stack>
      )}
      <Command className="max-h-64 bg-muted/35 font-mono">{snippet}</Command>
    </Stack>
  )
}

function PushMonitorFormDialog({ initial, nodes, onClose, onSaved }: { initial: Partial<PushMonitor>; nodes: Node[]; onClose: () => void; onSaved: (created?: PushMonitor) => void }) {
  const editing = typeof initial.id === "number", initPlace = parsePlace(initial.group_name)
  const [name, setName] = useState(initial.name ?? ""), [intervalStr, setIntervalStr] = useState(String(initial.interval_secs ?? 60))
  const [graceStr, setGraceStr] = useState(String(initial.grace_secs ?? 60)), [thresholdStr, setThresholdStr] = useState(String(initial.alert_after ?? 3))
  const [visiblePublic, setVisiblePublic] = useState(editing ? Boolean(initial.public) : true)
  const [placement, setPlacement] = useState<PlaceKind>(initPlace.mode), [exitTag, setExitTag] = useState(initPlace.exitTag)
  const [boundNodeId, setBoundNodeId] = useState<number | null>(initial.node_id ?? null), [chain, setChain] = useState(initial.chain ?? ""), [busy, setBusy] = useState(false)

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    const cleanName = name.trim(), iv = Number(intervalStr), gr = Number(graceStr), th = Number(thresholdStr)
    if (!cleanName) return void toast.error("请填写看门狗任务名称")
    if (!Number.isInteger(iv) || iv < 15 || iv > 604800) return void toast.error("期望打卡周期需填 15–604800 秒之间的整数")
    if (!Number.isInteger(gr) || gr < 5 || gr > 86400) return void toast.error("超时宽限期需填 5–86400 秒之间的整数")
    if (!Number.isInteger(th) || th < 1 || th > 20) return void toast.error("连续失败告警阈值需填 1–20 之间的整数")
    if (placement === "card" && boundNodeId === null) return void toast.error("「仅节点卡片展示」模式必须选择一个关联节点")
    if (placement === "exit" && !exitTag.trim()) return void toast.error("「顶栏备用出口」模式请填写出口匹配标签（如 PO0-HK 或 DMIT-MALIBU）")

    const groupName = formatPlace(placement, exitTag), cleanChain = chain.trim()
    const payload = { name: cleanName, group_name: groupName, interval_secs: iv, grace_secs: gr, public: visiblePublic, node_id: boundNodeId, chain: cleanChain, alert_after: th }
    setBusy(true)
    try {
      if (editing) {
        await updatePushMonitor(initial.id!, { ...payload, ...(initial.notify !== undefined ? { notify: initial.notify } : {}) })
        toast.success(`心跳监控「${cleanName}」已更新`); onClose(); onSaved()
      } else {
        const created = await createPushMonitor(payload)
        toast.success(`被动心跳「${cleanName}」已创建`); onClose()
        onSaved({ ...payload, ...created, name: created.name || cleanName, group_name: created.group_name ?? groupName, last_push_at: created.last_push_at ?? 0, last_status: created.last_status ?? "pending" })
      }
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <DialogFormShell title={editing ? "编辑被动心跳 / 端到端链路监控" : "新建被动心跳 / 端到端链路监控"} description="生成专属 Webhook 打卡地址，适合 Cron 定时任务、内网服务存活或家庭→中转→落地端到端链路延迟上报。"
      maxWidth="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg" noValidate preventAutoFocus onClose={onClose} onSubmit={submit} submitLabel={busy ? "保存中…" : editing ? "保存修改" : "创建并生成打卡地址"} submitDisabled={busy}>
      <TextField
        label="任务名称"
        autoFocus={!editing}
        maxLength={64}
        value={name}
        onValue={setName}
        placeholder="例如：家中→品川→落地 E2E 或 每日数据库备份 Cron"
      />
      <div className="grid grid-cols-2 gap-4">
        <TextField
          label="期望周期（秒）"
          hint="如 60 = 每分钟，300 = 每 5 分钟"
          type="number"
          min={15}
          max={604800}
          className="tnum"
          value={intervalStr}
          onValue={setIntervalStr}
        />
        <TextField
          label="宽限缓冲（秒）"
          hint="超出周期+缓冲判为失联"
          type="number"
          min={5}
          max={86400}
          className="tnum"
          value={graceStr}
          onValue={setGraceStr}
        />
      </div>
      <TextField
        label="连续失败告警阈值（次）"
        hint="连续失败达到指定次数才触发告警，恢复后通知 1 次，避免瞬时抖动误报（范围 1–20，默认 3）"
        type="number"
        min={1}
        max={20}
        className="tnum"
        value={thresholdStr}
        onValue={setThresholdStr}
      />
      <OptionRow title="公开展示到首页" hint="开启后按下方「展示位置」呈现在首页顶部「关键链路监控」栏或对应节点卡片" toggle><Switch checked={visiblePublic} onCheckedChange={setVisiblePublic} /></OptionRow>
      <Field label="首页展示位置与模式" hint="自由控制显示在顶部关键链路栏、仅显示在某张节点卡片，或开启顶栏活跃出口自动去重">
        <Choice label="展示位置与模式" value={placement} onValueChange={(v) => setPlacement(v as PlaceKind)}>
          <SelectItem value="standard">常驻顶部关键链路栏（若绑定节点则卡片同步显示）</SelectItem>
          <SelectItem value="card">仅显示在关联节点卡片（不占顶部栏位置 · 推荐）</SelectItem>
          <SelectItem value="active">顶部动态主出口（配合 ?title= 括号内标签自动去重备用出口）</SelectItem>
          <SelectItem value="exit">顶部备用出口（主出口切到同标签时自动隐身）</SelectItem>
        </Choice>
      </Field>
      {placement === "exit" && <TextField
        label="备用出口匹配标签"
        hint="需与动态主出口标题括号内文字一致，例如 PO0-HK、KFC-JP、PO0-US、DMIT-MALIBU"
        maxLength={48}
        value={exitTag}
        onValue={setExitTag}
        placeholder="例如：PO0-HK 或 DMIT-MALIBU"
      />}
      <Field label="关联节点（可选）" hint="绑定到特定节点后，微柱与 E2E 详情曲线将呈现在该节点卡片上">
        <Choice
          label="关联节点"
          value={boundNodeId === null ? "none" : String(boundNodeId)}
          onValueChange={(v) => setBoundNodeId(v === "none" ? null : Number(v))}
        >
          <SelectItem value="none">不关联节点（仅顶部全局状态灯）</SelectItem>
          {nodes.map((n) => <SelectItem key={n.id} value={String(n.id)}><span className="flex items-center gap-1.5">{n.country && <CountryBadge code={n.country} compact />}<span>{n.name}</span></span></SelectItem>)}
        </Choice>
      </Field>
      <TextField
        label="多跳链路路径（可选）"
        maxLength={200}
        value={chain}
        onValue={setChain}
        placeholder="家中 Debian → 品川 HTTPS → WireGuard → 落地服务"
      />
    </DialogFormShell>
  )
}

export function PushMonitorsFold({ site, nodes, isAdmin }: { site: string; nodes: Node[]; isAdmin: boolean }) {
  const origin = (site || location.origin).replace(/\/$/, "")
  const [rows, setRows] = useState<PushMonitor[]>([]), [draft, setDraft] = useState<Partial<PushMonitor> | null>(null)
  const [freshIssued, setFreshIssued] = useState<PushMonitor | null>(null), [issuedCache, setIssuedCache] = useState<Record<number, PushMonitor>>({})
  const [openSnippetId, setOpenSnippetId] = useState<number | null>(null), [toDelete, setToDelete] = useState<PushMonitor | null>(null), [deleteBusy, setDeleteBusy] = useState(false)
  const nodeMap = useMemo(() => new Map(nodes.map((n) => [n.id, n])), [nodes])
  const refresh = useCallback(() => { listPushMonitors().then(setRows).catch(() => {}) }, [])
  useEffect(() => { refresh() }, [refresh])

  async function confirmDelete() {
    if (!toDelete) return
    setDeleteBusy(true)
    try {
      await deletePushMonitor(toDelete.id); toast.success(`已删除心跳看门狗「${toDelete.name}」`)
      if (freshIssued?.id === toDelete.id) setFreshIssued(null)
      if (openSnippetId === toDelete.id) setOpenSnippetId(null)
      setToDelete(null); refresh()
    } catch (err) { toast.error((err as Error).message) } finally { setDeleteBusy(false) }
  }

  const downTotal = rows.filter((m) => m.last_status === "down" || m.last_status === "fail").length
  return (
    <AdvancedFold title="被动心跳看门狗 · 端到端链路监控 (Push Monitor / E2E)" summary="反向心跳探活与家庭→中转→落地 E2E 链路拨测：脚本定时上报延迟与状态，支持公开状态灯、节点 60 格 E2E 细柱与连续失败防抖告警" onOpen={refresh}
      badge={<Row gap={1.5}>{downTotal > 0 && <StatusPill tone="crit" className="tnum text-xs">{downTotal} 项失联</StatusPill>}<Badge variant={rows.length > 0 ? "secondary" : "outline"} className="tnum font-normal">{rows.length} 个看门狗</Badge></Row>}>
      <div className="rounded-xl border border-sky-500/25 bg-sky-500/[0.04] p-3.5 text-xs leading-relaxed">
        <Row gap={1.5} className="mb-2 font-semibold text-foreground"><Sparkles className="size-3.5 text-sky-600 dark:text-sky-400" /><span>配置指南：如何自助添加「顶部关键链路监控」与「节点卡片专属监控」</span></Row>
        <div className="grid gap-2.5 md:grid-cols-2">
          <Stack space={1} className="rounded-lg border bg-background/70 p-2.5">
            <div className="font-medium text-foreground">① 添加首页顶部「关键链路监控」</div>
            <p className="text-muted-foreground">点击右上角「新建心跳看门狗」→ 开启<strong>公开展示到首页</strong> → 展示位置选<strong>常驻顶部关键链路栏</strong>（不绑节点）。复制生成的 Webhook 地址，在软路由/本机用 Cron 每分钟执行：</p>
            <code className="block overflow-x-auto rounded bg-muted px-2 py-1 font-mono text-[11px] text-foreground">curl -fsS &quot;{origin}/api/push/&lt;TOKEN&gt;?status=ok&amp;ping=85&amp;msg=OK&quot;</code>
            <p className="text-[11px] text-muted-foreground">进阶去重：将第 1 条设为<strong>顶部动态主出口</strong>并在请求附加 <code>&amp;title=家庭→当前出口(PO0-HK)</code>，其余出口设为<strong>顶部备用出口</strong>并填相同标签 <code>PO0-HK</code>，切换出口时顶栏自动去重不重复显示。</p>
          </Stack>
          <Stack space={1} className="rounded-lg border bg-background/70 p-2.5">
            <div className="font-medium text-foreground">② 添加「节点卡片专属监控」（不占顶部栏）</div>
            <p className="text-muted-foreground">新建看门狗 → 开启<strong>公开展示到首页</strong> → 展示位置选<strong>仅显示在关联节点卡片</strong> → 在「关联节点」选择目标 VPS（如 <code>PO0-HK</code>）。</p>
            <p className="text-muted-foreground"><strong>免脚本节点互测玩法（如中转机 → 落地机）</strong>：建好卡片监控后记住左侧编号（如 <code>#12</code>），回到上方「新建探测任务」选择 ICMP/TCP、目标填落地机 IP、勾选来源中转机、在「链路路径」填 <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">push:12</code>，主控端会自动把实测延迟同步到目标卡片且不污染三网矩阵。</p>
          </Stack>
        </div>
      </div>

      <Row wrap split>
        <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><HeartPulse className="size-3.5 shrink-0" /><span>上报参数：<code>?status=ok|fail&amp;ping=85&amp;msg=摘要&amp;title=动态标题&amp;node=节点名|none</code></span></span>
        <Row>
          <Button size="xs" variant="outline" onClick={refresh}><RefreshCw className="size-3" /> 刷新打卡状态</Button>
          {isAdmin && <Button size="sm" onClick={() => setDraft({ name: "", interval_secs: 60, grace_secs: 60, alert_after: 3, public: false, node_id: null, chain: "" })}><Plus className="size-4" /> 新建心跳看门狗</Button>}
        </Row>
      </Row>

      {freshIssued && (
        <Stack space={2.5} className="rounded-xl border border-emerald-500/35 bg-emerald-500/5 p-3.5 text-xs">
          <div className="font-medium text-emerald-700 dark:text-emerald-300">「{freshIssued.name}」专属上报凭证已生成，可直接复制一行 curl 或端到端探测脚本：</div>
          <SnippetPanel origin={origin} monitor={freshIssued} />
        </Stack>
      )}

      {rows.length > 0 ? (
        <div className="divide-y rounded-xl border bg-muted/15 px-3.5">
          {rows.map((raw) => {
            const cached = issuedCache[raw.id], item: PushMonitor = { ...cached, ...raw, token: raw.token || cached?.token, push_url: raw.push_url || cached?.push_url }
            const ok = item.last_status === "ok" || item.last_status === "up", down = item.last_status === "down" || item.last_status === "fail"
            const linked = item.node_id != null ? nodeMap.get(item.node_id) : undefined, open = openSnippetId === item.id
            const placeTag = item.public ? placeBadge(item.group_name, item.node_id) : null
            return (
              <Stack key={item.id} space={2.5} className="py-3 text-xs">
                <Row wrap split gap={3}>
                  <Stack space={1} className="min-w-0 flex-1">
                    <Row wrap gap={1.5}>
                      <span className="tnum rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground">#{item.id}</span>
                      <span className="text-sm font-medium">{item.name}</span>
                      <StatusPill tone={ok ? "ok" : down ? "crit" : "neutral"} className="px-2 py-0.5 text-xs">{ok ? "正常在线" : down ? "超时/失败" : "等待首次打卡"}</StatusPill>
                      {placeTag && <Badge variant="outline" className={`font-normal ${placeTag.cls}`}>{placeTag.label}</Badge>}
                      {item.node_id != null && <Badge variant="secondary" className="font-normal">已绑节点: {linked ? linked.name : `#${item.node_id}`}</Badge>}
                      <Badge variant="outline" className="tnum font-normal text-muted-foreground">失败阈值 {typeof item.alert_after === "number" && item.alert_after > 0 ? item.alert_after : 3} 次</Badge>
                      {typeof item.fail_streak === "number" && item.fail_streak > 0 && <StatusPill tone="warn" className="tnum px-2 py-0.5 text-xs">连败 {item.fail_streak} 次</StatusPill>}
                      <span className="tnum text-muted-foreground">周期 {item.interval_secs}s（宽限 +{item.grace_secs}s）</span>
                    </Row>
                    {item.chain && <div className="truncate text-xs text-muted-foreground" title={item.chain}>链路: {item.chain}</div>}
                    <Row wrap className="tnum text-muted-foreground">
                      <span>{item.last_push_at > 0 ? `最近打卡 ${new Date(item.last_push_at * 1000).toLocaleString("zh-CN")}` : "尚未收到打卡请求"}</span>
                      {typeof item.last_ping_ms === "number" && <span>· 耗时 {item.last_ping_ms} ms</span>}
                      {item.last_msg && <span>· 备注: {item.last_msg}</span>}
                    </Row>
                  </Stack>
                  {isAdmin && (
                    <Row gap={1} className="shrink-0">
                      {Boolean(item.token || item.push_url || item.url) && <Button size="xs" variant="outline" onClick={() => copy(pushMonitorCurl(origin, item), "已复制打卡 curl 命令")}><Copy className="size-3" /> 复制 curl</Button>}
                      <Button size="xs" variant={open ? "secondary" : "outline"} onClick={() => setOpenSnippetId(open ? null : item.id)}><Terminal className="size-3" /> {open ? "收起脚本" : "E2E 脚本"}</Button>
                      <Button size="icon" variant="ghost" title="编辑看门狗" aria-label="编辑看门狗" onClick={() => setDraft(item)}><Pencil className="size-3.5" /></Button>
                      <Button size="icon" variant="ghost" title="删除看门狗" aria-label="删除看门狗" onClick={() => setToDelete(item)}><Trash2 className="size-3.5 text-destructive" /></Button>
                    </Row>
                  )}
                </Row>
                {isAdmin && open && <SnippetPanel origin={origin} monitor={item} defaultMode="e2e" />}
              </Stack>
            )
          })}
        </div>
      ) : <div className="rounded-xl border border-dashed py-6 text-center text-xs text-muted-foreground">暂未创建被动心跳看门狗。点击「新建心跳看门狗」可获取一行式 curl 打卡命令与家庭→中转→落地 E2E 探测脚本。</div>}

      {isAdmin && draft && <PushMonitorFormDialog initial={draft} nodes={nodes} onClose={() => setDraft(null)} onSaved={(created) => { if (created) { setFreshIssued(created); if (typeof created.id === "number") setIssuedCache((p) => ({ ...p, [created.id]: created })) } refresh() }} />}
      {isAdmin && toDelete && <ConfirmDialog title={`删除心跳看门狗「${toDelete.name}」？`} description="删除后对应的 /api/push/<token> 地址将立即失效。" confirmLabel="确认删除" busy={deleteBusy} onClose={() => setToDelete(null)} onConfirm={confirmDelete} />}
    </AdvancedFold>
  )
}
