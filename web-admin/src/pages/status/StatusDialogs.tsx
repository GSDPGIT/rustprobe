import { type RowEditor, useCollection, useConfirmDelete, useDraft, useFormSave, useSelection, useState, useTextField } from "@/lib/editor"
import { Badge, Button, Columns, Flow, SettingsList, SettingsSection, Stack } from "@/components/ui"
import { SelectItem } from "@/components/ui/ChoiceMenu"
import { BellRing, Clock, Trash2 } from "lucide-react"
import { ChoiceField, LiteralField, CatalogField, foldSection, ConfirmDialog, MultilineField, OptionRow, TEXTAREA, editorDialog, TextField } from "@/components/FieldKit"
import { NodePicker } from "@/components/ScopePickers"
import { deleteStatusSubscriber, listStatusSubscribers, saveIncident, saveStatusPage, type IncidentItem, type IncidentSeverity, type IncidentStatus, type Node, type StatusPageItem, type StatusSubscriber } from "@/lib/controlClient"
import { EmptyBox, formatTs, type StatusTone } from "@/pages/shared/PagePrimitives"

const GLOBAL_KEY = "__all__", SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/, RESERVED = new Set(["api", "admin"])

function validLogoUrl(raw: string): boolean {
  const s = raw.trim()
  if (!s) return true
  if (/[\s"'()\\<>\x00-\x1f\x7f]/.test(s)) return false
  if (s.startsWith("/")) return !s.startsWith("//")
  try {
    const parsed = new URL(s)
    return parsed.protocol === "https:" && Boolean(parsed.hostname)
  } catch {
    return false
  }
}

export const SEVERITY_INFO: Record<IncidentSeverity, { label: string; tone: StatusTone }> = {
  info: { label: "常规通知", tone: "info" }, warning: { label: "部分降级", tone: "warn" },
  maintenance: { label: "计划维护", tone: "cyan" }, critical: { label: "严重中断", tone: "err" },
}
export const STATUS_INFO: Record<IncidentStatus, { label: string; tone: StatusTone }> = {
  investigating: { label: "排查中", tone: "err" }, identified: { label: "已定位", tone: "warn" },
  watching: { label: "观察中", tone: "info" }, scheduled: { label: "计划维护", tone: "cyan" }, resolved: { label: "已恢复", tone: "ok" },
}
export const extractPageNodeIds = (item: Partial<StatusPageItem>): number[] =>
  Array.isArray(item.node_ids) ? item.node_ids : Array.isArray(item.nodes) ? item.nodes : []

export function StatusPageModal({ initial, editing, nodes, onClose, onSaved }: RowEditor<StatusPageItem> & { nodes: Node[] }) {
  const [slug, setSlug] = useState(initial.slug ?? "")
  const cleanSlug = slug.trim().toLowerCase()
  const title = useTextField("状态页标题", initial.title, 64)
  const subtitle = useTextField("副标题说明（可选）", initial.subtitle, 120)
  const logoUrl = useTextField("自定义 Logo URL（可选）", initial.logo_url, 256)
  const domain = useTextField("自定义绑定域名 CNAME（可选）", initial.custom_domain, 190)
  const { chosen, toggle } = useSelection(() => extractPageNodeIds(initial))
  const [showHardware, setShowHardware] = useState(initial.show_hardware ?? false), [showMatrix, setShowMatrix] = useState(initial.show_matrix ?? true)

  const formSave = useFormSave(onClose, commit => {
    if (!SLUG_RE.test(cleanSlug)) return "路径标识 (slug) 需以小写字母或数字开头，仅含小写字母、数字和连字符"
    if (RESERVED.has(cleanSlug)) return "路径标识 (slug) 不能使用保留字 api 或 admin"
    if (!title.text) return "请填写状态页标题"
    if (!validLogoUrl(logoUrl.text)) return "Logo URL 仅允许有效 https:// 地址或同源 / 相对路径"
    const payload = {
      slug: cleanSlug, title: title.text, subtitle: subtitle.text, logo_url: logoUrl.text,
      custom_domain: domain.text.toLowerCase().replace(/^https?:\/\//i, "").replace(/\/.*$/, ""),
      node_ids: [...chosen], show_hardware: showHardware, show_matrix: showMatrix,
    }
    const message = editing ? `分身状态页「${payload.title}」已保存` : `分身状态页 /s/${cleanSlug} 已创建`
    return commit(() => saveStatusPage(initial, payload), message, onSaved)
  })

  return editorDialog({
    title: editing ? "编辑分身状态页" : "新建分身状态页",
    description: <>为不同客户群、业务线或公开状态展示创建独立访问路径 <code>/s/&lt;slug&gt;</code> 与专属 RSS 订阅源。</>,
    submitLabel: "保存状态页", manual: true, descriptionClass: "", savingLabel: "保存中…", width: "2xl",
    scroll: true, onClose, save: formSave,
  }, <>
      <Columns>
        <LiteralField
          label="路径标识 (slug)"
          hint={editing && initial.slug !== cleanSlug
            ? "更改路径后，已有公告将迁移到新路径，原路径的订阅将失效。"
            : `公开访问地址：/s/${cleanSlug || "example"}`}
          autoFocus={!editing}
          maxLength={48}
          styleKey="lower"
          value={slug}
          onValue={(value) => setSlug(value.toLowerCase())}
          placeholder="vip-asia"
        />
        <TextField {...title.input} placeholder="亚太专线服务状态" />
        <TextField {...subtitle.input} placeholder="7×24 小时实时可用率与核心链路监控" />
        <LiteralField {...logoUrl.input}
          placeholder="https://example.com/logo.svg"
        />
        <LiteralField {...domain.input}
          hint="将该域名 CNAME 解析至 Hub 并配置反代后，根路径直接渲染此分身状态页"
          fieldClassName="sm:col-span-2"
          styleKey="lower"
          placeholder="status.example.com"
        />
      </Columns>
      <SettingsSection space={2.5}>
        <Flow split align="baseline"><span className="text-sm font-medium">包含的节点</span><span className="tnum text-xs text-muted-foreground">已选 {chosen.size} / {nodes.length} 台</span></Flow>
        <NodePicker nodes={nodes} chosen={chosen} onPick={toggle} />
        <p className="text-xs text-muted-foreground">只有已开启公开显示的节点会出现在状态页。隐藏节点会保留关联。</p>
      </SettingsSection>
      <Columns gap={3}>
        <OptionRow title="隐藏账单与硬件配置（纯客户视图）" hint="开启后在接口层彻底剥离价格、到期日、CPU 型号、系统内核、磁盘分区与容器明细" checked={!showHardware} onChange={(hide) => setShowHardware(!hide)} />
        <OptionRow title="展示三网与服务拨测矩阵" hint="在该分身状态页展示关联节点的延迟与丢包矩阵" checked={showMatrix} onChange={setShowMatrix} />
      </Columns>
    </>)
}

const scopeKey = (page: StatusPageItem) => `${page.id}:${page.slug}`

export function IncidentModal({ initial, editing, pages, onClose, onSaved }: RowEditor<IncidentItem> & { pages: StatusPageItem[] }) {
  const original = pages.find(page => page.slug === initial.page_slug)
  const { draft, set, replace, field } = useDraft(() => ({
    scope: initial.page_slug ? (original ? scopeKey(original) : "__missing__") : GLOBAL_KEY,
    title: initial.title ?? "",
    severity: initial.severity ?? "warning",
    status: (initial.status as string | undefined) === "maintenance" ? "scheduled" as const : initial.status ?? "investigating",
    body: initial.body ?? "",
  }))
  const { scope, status, severity, body } = draft
  const selected = pages.find(page => scopeKey(page) === scope)
  const unavailable = scope !== GLOBAL_KEY && !selected

  const insertStamp = () => {
    const dt = new Date(), p = (n: number) => String(n).padStart(2, "0")
    const stamp = `[${p(dt.getMonth() + 1)}-${p(dt.getDate())} ${p(dt.getHours())}:${p(dt.getMinutes())}] `
    replace(prev => ({ ...prev, body: prev.body.trim() ? `${prev.body.trimEnd()}\n${stamp}` : stamp }))
  }

  const formSave = useFormSave(onClose, commit => {
    const title = draft.title.trim()
    if (!title) return "请填写故障或维护公告标题"
    if (unavailable) return "原状态页已不可用，请重新选择展示范围后再发布"
    const payload = { page_slug: selected?.slug ?? "", page_id: selected?.id, title, severity, status, body: body.trim() }
    return commit(() => saveIncident(initial, payload), editing ? "公告时间轴已更新" : "公告已发布", onSaved)
  })

  return editorDialog({
    title: editing ? "更新故障与维护公告" : "发布故障与维护公告",
    description: "公告将实时同步到对应的公开状态页横幅与时间轴，并写入状态页的 RSS 2.0 订阅源。", submitLabel: editing ? "保存进展" : "立即发布",
    manual: true, descriptionClass: "", savingLabel: "保存中…", width: "xl", scroll: true, onClose,
    save: formSave,
  }, <>
      <TextField label="标题" maxLength={100} {...field("title")}
        autoFocus={!editing}
        placeholder="例如：香港核心机房上游国际海缆计划割接"
      />
      <Columns columns={3}>
        <ChoiceField label="展示范围" value={scope} onValueChange={value => set("scope", value)}>
          {unavailable && <SelectItem value={scope} disabled>原页面不可用，请重新选择</SelectItem>}
          <SelectItem value={GLOBAL_KEY}>全局所有页面</SelectItem>
          {pages.map((p) => <SelectItem key={p.id} value={scopeKey(p)}>/s/{p.slug} ({p.title})</SelectItem>)}
        </ChoiceField>
        <CatalogField label="影响等级" value={severity} catalog={SEVERITY_INFO} onPick={value => set("severity", value)} />
        <CatalogField label="当前进展状态" value={status} catalog={STATUS_INFO} onPick={value => set("status", value)} />
      </Columns>
      <MultilineField label="时间轴进展记录" hint="建议每行一条带时间点的处理记录，清晰呈现排查与恢复过程"
        action={<button type="button" onClick={insertStamp} className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground"><Clock className="size-3" /> 插入当前时间</button>} rows={5} className={`${TEXTAREA} text-xs`} placeholder="[12-01 21:00] 监控发现部分跨境链路延迟升高，正在切换备用路由…" value={body} onValue={(text) => set("body", text)} />
    </>)
}

export function StatusSubscribersFold() {
  const { items, rows, error, refresh } = useCollection(listStatusSubscribers, true)

  const [pending, setPending, deletion] = useConfirmDelete<StatusSubscriber>({
    remove: async (_, target) => {
      if (error || !items.some(item => item.id === target.id && item.revision === target.revision)) {
        throw Error("无法核对当前订阅，请取消并重新读取列表")
      }
      await deleteStatusSubscriber(target)
    },
    message: "已移除该访客故障订阅",
    reload: refresh,
  })

  return foldSection({
    title: "访客故障订阅列表", summary: "查看并管理公开状态页访客登记的故障与维护公告 Webhook 订阅（目标地址在库内加密存储并脱敏展示）",
    badge: <Badge variant={items.length > 0 ? "secondary" : "outline"} className="tnum font-normal">
      {error ? "读取失败" : rows === null ? "正在读取" : `${items.length} 个活跃订阅`}
    </Badge>,
    onOpen: refresh,
  }, <>
    {error && <Flow wrap split>
      <span role="alert">{items.length ? "刷新失败，以下为上次读取的订阅，暂不能移除。" : "订阅列表读取失败。"}</span>
      <Button size="xs" variant="outline" onClick={() => void refresh()}>重新读取</Button>
    </Flow>}
    {items.length > 0 ? (
      <SettingsList>
        {items.map((sub) => (
          <Flow wrap split key={sub.id} gap={3} className="py-2.5 text-xs">
            <Stack space={0.5} className="min-w-0">
              <Flow wrap>
                <BellRing className="size-3.5 shrink-0 text-muted-foreground" />
                <Badge variant="secondary" className="font-mono text-[10px] font-normal">{sub.page_slug ? `/s/${sub.page_slug}` : "全局状态页"}</Badge>
                <Badge variant="outline" className="px-1.5 py-0 text-[10px] font-normal uppercase">{sub.kind}</Badge>
                <code className="truncate font-mono text-foreground">{sub.target_mask}</code>
              </Flow>
              <div className="tnum text-muted-foreground">订阅 #{sub.id} · {formatTs(sub.created_at)}</div>
            </Stack>
            <Button size="icon" variant="ghost" disabled={!!error} title="移除此订阅" aria-label={`移除订阅 #${sub.id}`} onClick={() => setPending(sub)}><Trash2 className="size-3.5 text-destructive" /></Button>
          </Flow>
        ))}
      </SettingsList>
    ) : error ? null : rows === null ? <EmptyBox>正在读取订阅…</EmptyBox> :
      <EmptyBox>暂无访客登记 Webhook 故障订阅。访客可在分身状态页自助订阅故障进展通知。</EmptyBox>}
    {pending && <ConfirmDialog title={`移除访客订阅 #${pending.id}？`} description={`${pending.page_slug ? "/s/" + pending.page_slug : "全局状态页"} · ${formatTs(pending.created_at)} · ${pending.target_mask}。移除后，该订阅将不再收到故障公告。`} confirmLabel="确认移除" {...deletion} />}
  </>)
}
