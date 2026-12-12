import { type FormEvent, useCallback, useEffect, useState } from "react"
import { BellRing, Clock, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, ConfirmDialog, Field, OptionRow, TEXTAREA, TextField } from "@/components/common"
import { NodePicker } from "@/components/pickers"
import { Badge, Button, Choice, Columns, Row, SelectItem, Stack, Switch } from "@/components/ui"
import { deleteStatusSubscriber, listStatusSubscribers, saveIncident, saveStatusPage, type IncidentItem, type IncidentSeverity, type IncidentStatus, type Node, type StatusPageItem, type StatusSubscriber } from "@/lib/api"
import { EmptyBox, FormModal, formatTs, type StatusTone } from "@/pages/shared/PagePrimitives"

const GLOBAL_KEY = "__all__", SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/, RESERVED = new Set(["api", "admin"])

export const SEVERITY_INFO: Record<IncidentSeverity, { label: string; tone: StatusTone }> = {
  info: { label: "常规通知", tone: "info" }, warning: { label: "部分降级", tone: "warn" },
  maintenance: { label: "计划维护", tone: "cyan" }, critical: { label: "严重中断", tone: "err" },
}
export const STATUS_INFO: Record<IncidentStatus, { label: string; tone: StatusTone }> = {
  investigating: { label: "排查中", tone: "err" }, identified: { label: "已定位", tone: "warn" },
  monitoring: { label: "观察中", tone: "info" }, scheduled: { label: "计划维护", tone: "cyan" }, resolved: { label: "已恢复", tone: "ok" },
}
export const extractPageNodeIds = (item: Partial<StatusPageItem>): number[] =>
  Array.isArray(item.node_ids) ? item.node_ids : Array.isArray(item.nodes) ? item.nodes : []

export function StatusPageModal({ initial, nodes, onClose, onSaved }: { initial: Partial<StatusPageItem>; nodes: Node[]; onClose: () => void; onSaved: () => void }) {
  const editing = typeof initial.id === "number"
  const [slug, setSlug] = useState(initial.slug ?? ""), [title, setTitle] = useState(initial.title ?? ""), [subtitle, setSubtitle] = useState(initial.subtitle ?? "")
  const [logoUrl, setLogoUrl] = useState(initial.logo_url ?? ""), [domain, setDomain] = useState(initial.custom_domain ?? "")
  const [pickedSet, setPickedSet] = useState<Set<number>>(() => new Set(extractPageNodeIds(initial)))
  const [showHardware, setShowHardware] = useState(initial.show_hardware ?? false), [showMatrix, setShowMatrix] = useState(initial.show_matrix ?? true)
  const [saving, setSaving] = useState(false)
  const selectedIds = [...pickedSet]

  const toggleNodes = (batch: Node[], on: boolean) => setPickedSet((prev) => {
    const next = new Set(prev)
    for (const n of batch) { if (on) next.add(n.id); else next.delete(n.id) }
    return next
  })

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    const cleanSlug = slug.trim().toLowerCase()
    if (!SLUG_RE.test(cleanSlug)) return void toast.error("路径标识 (slug) 需以小写字母或数字开头，仅含小写字母、数字和连字符")
    if (RESERVED.has(cleanSlug)) return void toast.error("路径标识 (slug) 不能使用保留字 api 或 admin")
    if (!title.trim()) return void toast.error("请填写状态页标题")
    const payload = {
      slug: cleanSlug, title: title.trim(), subtitle: subtitle.trim(), logo_url: logoUrl.trim(),
      custom_domain: domain.trim().toLowerCase().replace(/^https?:\/\//i, "").replace(/\/.*$/, ""),
      node_ids: selectedIds, show_hardware: showHardware, show_matrix: showMatrix,
    }
    setSaving(true)
    try {
      await saveStatusPage(initial, payload)
      toast.success(editing ? `分身状态页「${payload.title}」已保存` : `分身状态页 /s/${cleanSlug} 已创建`)
      onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setSaving(false) }
  }

  return (
    <FormModal title={editing ? "编辑分身状态页" : "新建分身状态页"} description={<>为不同客户群、业务线或公开状态展示创建独立访问路径 <code>/s/&lt;slug&gt;</code> 与专属 RSS 订阅源。</>}
      submitLabel="保存状态页" saving={saving} maxWidth="sm:max-w-2xl" scrollable onClose={onClose} onSubmit={handleSubmit}>
      <Columns>
        <TextField
          label="路径标识 (slug)"
          hint={`公开访问地址：/s/${slug.trim().toLowerCase() || "example"}`}
          autoFocus={!editing}
          maxLength={48}
          spellCheck={false}
          className="font-mono text-xs lowercase"
          value={slug}
          onValue={(value) => setSlug(value.toLowerCase())}
          placeholder="vip-asia"
        />
        <TextField label="状态页标题" maxLength={64} value={title} onValue={setTitle} placeholder="亚太专线服务状态" />
        <TextField label="副标题说明（可选）" maxLength={120} value={subtitle} onValue={setSubtitle} placeholder="7×24 小时实时可用率与核心链路监控" />
        <TextField
          label="自定义 Logo URL（可选）"
          maxLength={256}
          spellCheck={false}
          value={logoUrl}
          onValue={setLogoUrl}
          placeholder="https://example.com/logo.svg"
        />
        <TextField
          label="自定义绑定域名 CNAME（可选）"
          hint="将该域名 CNAME 解析至 Hub 并配置反代后，根路径直接渲染此分身状态页"
          fieldClassName="sm:col-span-2"
          maxLength={190}
          spellCheck={false}
          className="font-mono text-xs lowercase"
          value={domain}
          onValue={setDomain}
          placeholder="status.example.com"
        />
      </Columns>
      <section className="space-y-2.5">
        <Row split align="baseline"><span className="text-sm font-medium">包含的节点</span><span className="tnum text-xs text-muted-foreground">已选 {selectedIds.length} / {nodes.length} 台</span></Row>
        <NodePicker nodes={nodes} chosen={pickedSet} onPick={toggleNodes} />
        <p className="text-xs text-muted-foreground">只有已开启公开显示的节点会出现在状态页。隐藏节点会保留关联。</p>
      </section>
      <Columns gap={3}>
        <OptionRow title="隐藏账单与硬件配置（纯客户视图）" hint="开启后在接口层彻底剥离价格、到期日、CPU 型号、系统内核、磁盘分区与容器明细" toggle><Switch checked={!showHardware} onCheckedChange={(hide) => setShowHardware(!hide)} /></OptionRow>
        <OptionRow title="展示三网与服务拨测矩阵" hint="在该分身状态页展示关联节点的延迟与丢包矩阵" toggle><Switch checked={showMatrix} onCheckedChange={setShowMatrix} /></OptionRow>
      </Columns>
    </FormModal>
  )
}

export function IncidentModal({ initial, pages, onClose, onSaved }: { initial: Partial<IncidentItem>; pages: StatusPageItem[]; onClose: () => void; onSaved: () => void }) {
  const editing = typeof initial.id === "number"
  const [scope, setScope] = useState(initial.page_slug || GLOBAL_KEY), [title, setTitle] = useState(initial.title ?? "")
  const [severity, setSeverity] = useState<IncidentSeverity>(initial.severity ?? "warning")
  const [status, setStatus] = useState<IncidentStatus>((initial.status as string | undefined) === "maintenance" ? "scheduled" : initial.status ?? "investigating")
  const [body, setBody] = useState(initial.body ?? ""), [saving, setSaving] = useState(false)

  const insertStamp = () => {
    const dt = new Date(), p = (n: number) => String(n).padStart(2, "0")
    const stamp = `[${p(dt.getMonth() + 1)}-${p(dt.getDate())} ${p(dt.getHours())}:${p(dt.getMinutes())}] `
    setBody((prev) => (prev.trim() ? `${prev.trimEnd()}\n${stamp}` : stamp))
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    if (!title.trim()) return void toast.error("请填写故障或维护公告标题")
    const payload = { page_slug: scope === GLOBAL_KEY ? "" : scope, title: title.trim(), severity, status, body: body.trim() }
    setSaving(true)
    try {
      await saveIncident(initial, payload)
      toast.success(editing ? "公告时间轴已更新" : "公告已发布"); onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setSaving(false) }
  }

  return (
    <FormModal title={editing ? "更新故障与维护公告" : "发布故障与维护公告"} description="公告将实时同步到对应的公开状态页横幅与时间轴，并写入状态页的 RSS 2.0 订阅源。"
      submitLabel={editing ? "保存进展" : "立即发布"} saving={saving} maxWidth="sm:max-w-xl" scrollable onClose={onClose} onSubmit={handleSubmit}>
      <TextField
        label="标题"
        autoFocus={!editing}
        maxLength={100}
        value={title}
        onValue={setTitle}
        placeholder="例如：香港核心机房上游国际海缆计划割接"
      />
      <Columns columns={3}>
        <Field label="展示范围">
          <Choice value={scope} onValueChange={setScope}>
            <SelectItem value={GLOBAL_KEY}>全局所有页面</SelectItem>
            {pages.map((p) => <SelectItem key={p.slug} value={p.slug}>/s/{p.slug} ({p.title})</SelectItem>)}
          </Choice>
        </Field>
        <Field label="影响等级">
          <Choice value={severity} onValueChange={(v) => setSeverity(v as IncidentSeverity)}>
            {(Object.keys(SEVERITY_INFO) as IncidentSeverity[]).map((k) => <SelectItem key={k} value={k}>{SEVERITY_INFO[k].label}</SelectItem>)}
          </Choice>
        </Field>
        <Field label="当前进展状态">
          <Choice value={status} onValueChange={(v) => setStatus(v as IncidentStatus)}>
            {(Object.keys(STATUS_INFO) as IncidentStatus[]).map((k) => <SelectItem key={k} value={k}>{STATUS_INFO[k].label}</SelectItem>)}
          </Choice>
        </Field>
      </Columns>
      <Field label="时间轴进展记录" hint="建议每行一条带时间点的处理记录，清晰呈现排查与恢复过程"
        action={<button type="button" onClick={insertStamp} className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground"><Clock className="size-3" /> 插入当前时间</button>}>
        <textarea rows={5} className={`${TEXTAREA} text-xs`} placeholder="[12-01 21:00] 监控发现部分跨境链路延迟升高，正在切换备用路由…" value={body} onChange={(e) => setBody(e.target.value)} />
      </Field>
    </FormModal>
  )
}

export function StatusSubscribersFold() {
  const [items, setItems] = useState<StatusSubscriber[]>([]), [pending, setPending] = useState<StatusSubscriber | null>(null), [removing, setRemoving] = useState(false)
  const refresh = useCallback(() => { listStatusSubscribers().then(setItems).catch(() => {}) }, [])
  useEffect(() => { refresh() }, [refresh])

  async function doRemove() {
    if (!pending) return
    setRemoving(true)
    try { await deleteStatusSubscriber(pending.id); toast.success("已移除该访客故障订阅"); setPending(null); refresh() }
    catch (err) { toast.error((err as Error).message) } finally { setRemoving(false) }
  }

  return (
    <AdvancedFold title="访客故障订阅列表" summary="查看并管理公开状态页访客登记的故障与维护公告 Webhook 订阅（目标地址在库内加密存储并脱敏展示）"
      badge={<Badge variant={items.length > 0 ? "secondary" : "outline"} className="tnum font-normal">{items.length} 个活跃订阅</Badge>} onOpen={refresh}>
      {items.length > 0 ? (
        <div className="divide-y rounded-xl border bg-muted/15 px-3.5">
          {items.map((sub) => (
            <Row key={sub.id} wrap split gap={3} className="py-2.5 text-xs">
              <Stack space={0.5} className="min-w-0">
                <Row wrap>
                  <BellRing className="size-3.5 shrink-0 text-muted-foreground" />
                  <Badge variant="secondary" className="font-mono text-[10px] font-normal">{sub.page_slug ? `/s/${sub.page_slug}` : "全局状态页"}</Badge>
                  <Badge variant="outline" className="px-1.5 py-0 text-[10px] font-normal uppercase">{sub.kind}</Badge>
                  <code className="truncate font-mono text-foreground">{sub.target_mask}</code>
                </Row>
                <div className="tnum text-muted-foreground">订阅于 {formatTs(sub.created_at)}</div>
              </Stack>
              <Button size="icon" variant="ghost" title="移除此订阅" aria-label="移除此订阅" onClick={() => setPending(sub)}><Trash2 className="size-3.5 text-destructive" /></Button>
            </Row>
          ))}
        </div>
      ) : <EmptyBox>暂无访客登记 Webhook 故障订阅。访客可在分身状态页自助订阅故障进展通知。</EmptyBox>}
      {pending && <ConfirmDialog title="移除该访客故障订阅？" description={`移除后发布或更新故障公告时将不再向 ${pending.target_mask} 推送通知。`} confirmLabel="确认移除" busy={removing} onClose={() => setPending(null)} onConfirm={doRemove} />}
    </AdvancedFold>
  )
}
