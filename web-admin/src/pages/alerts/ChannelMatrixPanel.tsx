import { useCallback, useEffect, useState } from "react"
import { Pencil, Plus, Route, Send, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, Field, OptionRow, TEXTAREA, TextField } from "@/components/common"
import { Badge, Button, Card, Choice, Columns, Input, Row, SelectItem, Stack, Switch } from "@/components/ui"
import { api, groupsOf, useStaticNodes, type NotifyChannel, type NotifyChannelKind, type NotifyChannelPayload } from "@/lib/api"
import { DialogFormShell } from "@/pages/fleet/fleetUi"

interface PlatformSpec {
  label: string; badgeCls: string; targetLbl: string; targetPh: string; targetHint: string
  secretKind: "none" | "line" | "multiline"; secretReq?: boolean; secretLbl?: string; secretPh?: string; secretHint?: string
}

const PLATFORMS: Record<NotifyChannelKind, PlatformSpec> = {
  telegram: { label: "Telegram", badgeCls: "border-sky-500/30 bg-sky-500/10 text-sky-700 dark:text-sky-300", targetLbl: "Chat ID", targetPh: "-1001234567890 或 @channel_name", targetHint: "个人/群组数字 ID（群组含负号）或公开频道 @用户名", secretKind: "line", secretReq: true, secretLbl: "Bot Token", secretPh: "123456789:ABCdefGHIjklMNO...", secretHint: "由 @BotFather 颁发的机器人凭证" },
  bark: { label: "Bark (iOS 推送)", badgeCls: "border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300", targetLbl: "Bark 推送地址", targetPh: "https://api.day.app/YOUR_DEVICE_KEY", targetHint: "填入包含设备 Key 的完整 Bark 服务 URL（支持自建 Bark Server）", secretKind: "line", secretLbl: "请求签名 / 令牌（可选）", secretPh: "留空直接推送", secretHint: "若自建网关要求 Bearer 认证可在此填写" },
  feishu: { label: "飞书机器人", badgeCls: "border-indigo-500/30 bg-indigo-500/10 text-indigo-700 dark:text-indigo-300", targetLbl: "飞书自定义机器人 Webhook", targetPh: "https://open.feishu.cn/open-apis/bot/v2/hook/...", targetHint: "飞书群设置 → 群机器人 → 自定义机器人 Webhook 地址", secretKind: "line", secretLbl: "签名校验密钥（可选）", secretPh: "开启签名校验时填入密钥", secretHint: "若机器人在飞书后台勾选了「签名校验」，请填写对应密钥" },
  dingtalk: { label: "钉钉机器人", badgeCls: "border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-300", targetLbl: "钉钉自定义机器人 Webhook", targetPh: "https://oapi.dingtalk.com/robot/send?access_token=...", targetHint: "钉钉群设置 → 智能群助手 → 自定义机器人 Webhook 地址", secretKind: "line", secretLbl: "加签密钥（可选）", secretPh: "SEC...", secretHint: "若安全设置勾选了「加签」，填入 SEC 开头的密钥自动计算 timestamp & sign" },
  wecom: { label: "企业微信机器人", badgeCls: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", targetLbl: "企微群机器人 Webhook", targetPh: "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=...", targetHint: "企业微信群聊 → 添加群机器人后获取的完整 Webhook 地址", secretKind: "none" },
  discord: { label: "Discord (Embed 卡片)", badgeCls: "border-violet-500/30 bg-violet-500/10 text-violet-700 dark:text-violet-300", targetLbl: "Discord Webhook URL", targetPh: "https://discord.com/api/webhooks/...", targetHint: "频道设置 → 整合 → Webhook，自动渲染彩色状态 Embed 卡片", secretKind: "none" },
  webhook: { label: "自定义 Webhook", badgeCls: "border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300", targetLbl: "HTTP POST 接收地址", targetPh: "https://example.com/api/probe-webhook", targetHint: "以 JSON 发送结构化事件载荷（title, message, node, event, site, time）", secretKind: "multiline", secretLbl: "自定义请求头（可选）", secretPh: "Authorization: Bearer xxx\nX-Custom-Source: rustprobe", secretHint: "一行一个 Header: Value" },
}

const EVENTS: readonly [string, string][] = [
  ["offline", "离线恢复"], ["traffic", "流量预警"], ["expiry", "账单到期"], ["load", "资源与丢包超限"], ["cert", "SSL 证书"],
  ["hardware", "容器与硬盘健康"], ["service", "服务守护"], ["oom", "内核 OOM"], ["ssh", "SSH 安全审计"], ["rbl", "IP 黑名单 (RBL)"],
  ["domain", "域名与 DNS"], ["push", "心跳看门狗"], ["homelab", "宿主机深采"], ["digest", "定期简报"], ["login", "面板登录"],
]
const EVENT_NAMES = new Map<string, string>(EVENTS)
export const splitCsvList = (raw: string): string[] => raw.split(",").map((s) => s.trim()).filter(Boolean)
const pillCls = (on: boolean) => `rounded-full border px-2.5 py-1 text-xs transition-colors ${on ? "border-primary bg-primary text-primary-foreground font-medium" : "border-border bg-background text-muted-foreground hover:text-foreground"}`

function ChannelEditorDialog({ initial, knownGroups, onClose, onSaved }: { initial: Partial<NotifyChannel>; knownGroups: string[]; onClose: () => void; onSaved: () => void }) {
  const editing = typeof initial.id === "number"
  const [name, setName] = useState(initial.name ?? ""), [kind, setKind] = useState<NotifyChannelKind>(initial.kind ?? "feishu")
  const [target, setTarget] = useState(initial.target ?? ""), [secret, setSecret] = useState(""), [dropSecret, setDropSecret] = useState(false)
  const [enabled, setEnabled] = useState(initial.enabled ?? true), [groups, setGroups] = useState<string[]>(() => splitCsvList(initial.groups ?? ""))
  const [extraGroup, setExtraGroup] = useState(""), [events, setEvents] = useState<string[]>(() => splitCsvList(initial.events ?? "")), [busy, setBusy] = useState(false)

  const spec = PLATFORMS[kind], groupPool = [...new Set([...knownGroups, ...groups])]
  const toggleGroup = (g: string) => setGroups((p) => (p.includes(g) ? p.filter((x) => x !== g) : [...p, g]))
  const addGroup = () => { const c = extraGroup.trim(); if (c) { setGroups((p) => (p.includes(c) ? p : [...p, c])); setExtraGroup("") } }
  const toggleEvent = (k: string) => setEvents((p) => { const n = p.includes(k) ? p.filter((x) => x !== k) : [...p, k]; return n.length === EVENTS.length ? [] : n })

  async function save(e: React.FormEvent) {
    e.preventDefault()
    if (!name.trim()) return void toast.error("请填写通知通道名称")
    if (!target.trim()) return void toast.error(`请填写 ${spec.targetLbl}`)
    if (spec.secretReq && !secret.trim() && (!editing || !initial.secret_set)) return void toast.error(`请填写 ${spec.secretLbl || "密钥"}`)
    const body: NotifyChannelPayload = {
      name: name.trim(), kind, target: target.trim(), groups: groups.join(","), events: events.length === EVENTS.length ? "" : events.join(","), enabled,
      ...(secret.trim() ? { secret: secret.trim() } : {}), ...(editing && dropSecret && !secret.trim() ? { clear_secret: true } : {}),
    }
    setBusy(true)
    try {
      await api(editing ? `/notify-channels/${initial.id}` : "/notify-channels", { method: editing ? "PUT" : "POST", body: JSON.stringify(body) })
      toast.success(editing ? `通道「${body.name}」已更新` : `通道「${body.name}」已创建`); onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  const secretPh = editing && initial.secret_set && !dropSecret ? "••••••••" : spec.secretPh
  return (
    <DialogFormShell title={editing ? "编辑通知通道" : "添加命名通知通道"} description="支持按节点分组与告警类别精准分流，例如将「亚太主力」的硬件/离线告警推至运维飞书群，账单提醒推至个人 Bark。"
      maxWidth="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-2xl" noValidate preventAutoFocus onClose={onClose} onSubmit={save} submitLabel={busy ? "保存中…" : "保存通道"} submitDisabled={busy}>
      <Columns>
        <TextField
          label="通道名称"
          hint="便于识别用途，例如：运维主力飞书群"
          autoFocus={!editing}
          maxLength={48}
          value={name}
          onValue={setName}
          placeholder="运维主力飞书群"
        />
        <Field label="推送平台">
          <Choice value={kind} onValueChange={(v) => { setKind(v as NotifyChannelKind); setDropSecret(false) }}>
            {(Object.keys(PLATFORMS) as NotifyChannelKind[]).map((k) => <SelectItem key={k} value={k}>{PLATFORMS[k].label}</SelectItem>)}
          </Choice>
        </Field>
      </Columns>
      <TextField
        label={spec.targetLbl}
        hint={spec.targetHint}
        spellCheck={false}
        value={target}
        onValue={setTarget}
        placeholder={spec.targetPh}
      />
      {spec.secretKind !== "none" && (
        <Field label={spec.secretLbl || "密钥"} hint={editing && initial.secret_set ? (dropSecret ? "保存后将清除已存密钥" : "已设置，留空保持不变") : spec.secretHint}
          action={editing && initial.secret_set && !spec.secretReq ? <button type="button" onClick={() => setDropSecret((v) => !v)} className="text-xs text-muted-foreground hover:text-foreground hover:underline">{dropSecret ? "取消清除" : "清除已存密钥"}</button> : undefined}>
          {spec.secretKind === "multiline"
            ? <textarea rows={2} className={TEXTAREA} placeholder={secretPh} value={secret} onChange={(e) => { setSecret(e.target.value); if (e.target.value) setDropSecret(false) }} />
            : <Input type="password" autoComplete="off" placeholder={secretPh} value={secret} onChange={(e) => { setSecret(e.target.value); if (e.target.value) setDropSecret(false) }} />}
        </Field>
      )}
      <Field label="绑定节点分组" hint={groups.length === 0 ? "当前匹配：全站所有节点（含未分组节点）" : `仅接收以下 ${groups.length} 个分组的节点告警`}>
        <Stack space={2} className="rounded-xl border bg-muted/20 p-3">
          <Row wrap align="stretch" gap={1.5}>
            <button type="button" onClick={() => setGroups([])} className={pillCls(groups.length === 0)}>全站所有节点</button>
            {groupPool.map((g) => <button key={g} type="button" onClick={() => toggleGroup(g)} className={pillCls(groups.includes(g))}>{g}</button>)}
          </Row>
          <Row className="pt-1">
            <Input maxLength={13} value={extraGroup} onChange={(e) => setExtraGroup(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); addGroup() } }} placeholder="输入新分组名按回车预绑定…" className="h-7 bg-background text-xs" />
            <Button type="button" size="xs" variant="outline" disabled={!extraGroup.trim()} onClick={addGroup}>添加分组</Button>
          </Row>
        </Stack>
      </Field>
      <Field label="订阅事件类别" hint={events.length === 0 ? `当前订阅：全部 ${EVENTS.length} 类告警、简报与安全事件` : `仅推送已选的 ${events.length} 类事件`}>
        <Row wrap align="stretch" gap={1.5} className="rounded-xl border bg-muted/20 p-3">
          <button type="button" onClick={() => setEvents([])} className={pillCls(events.length === 0)}>全部事件</button>
          {EVENTS.map(([k, lbl]) => <button key={k} type="button" onClick={() => toggleEvent(k)} className={pillCls(events.includes(k))}>{lbl}</button>)}
        </Row>
      </Field>
      <OptionRow title="启用此通道" hint="关闭后暂停向该通道投递消息，配置予以保留" toggle><Switch checked={enabled} onCheckedChange={setEnabled} /></OptionRow>
    </DialogFormShell>
  )
}

export function MultiChannelMatrix() {
  const { nodes } = useStaticNodes(), knownGroups = groupsOf(nodes)
  const [channels, setChannels] = useState<NotifyChannel[] | null>(null), [draft, setDraft] = useState<Partial<NotifyChannel> | null>(null)
  const [toDelete, setToDelete] = useState<NotifyChannel | null>(null), [testingId, setTestingId] = useState<number | null>(null), [busyId, setBusyId] = useState<number | null>(null)

  const refresh = useCallback(() => {
    api<{ channels: NotifyChannel[] }>("/notify-channels").then((r) => setChannels(Array.isArray(r.channels) ? r.channels : [])).catch((err: Error) => { toast.error(err.message); setChannels((p) => p ?? []) })
  }, [])
  useEffect(() => { refresh() }, [refresh])

  async function toggleChannel(ch: NotifyChannel, enabled: boolean) {
    setBusyId(ch.id)
    try {
      await api(`/notify-channels/${ch.id}`, { method: "PUT", body: JSON.stringify({ name: ch.name, kind: ch.kind, target: ch.target, groups: ch.groups, events: ch.events, enabled }) })
      setChannels((p) => p?.map((r) => (r.id === ch.id ? { ...r, enabled } : r)) ?? null)
    } catch (err) { toast.error((err as Error).message) } finally { setBusyId(null) }
  }
  async function sendProbe(ch: NotifyChannel) {
    setTestingId(ch.id)
    try { await api(`/notify-channels/${ch.id}/test`, { method: "POST", body: "{}" }); toast.success(`测试通知已发往「${ch.name}」`) }
    catch (err) { toast.error((err as Error).message) } finally { setTestingId(null) }
  }
  async function confirmDelete() {
    if (!toDelete) return
    setBusyId(toDelete.id)
    try { await api(`/notify-channels/${toDelete.id}`, { method: "DELETE" }); toast.success(`已删除通道「${toDelete.name}」`); setToDelete(null); refresh() }
    catch (err) { toast.error((err as Error).message) } finally { setBusyId(null) }
  }

  return (
    <Card variant="panel">
      <Row wrap split align="start" gap={3}>
        <div className="min-w-0 flex-1">
          <Row>
            <Route className="size-4 text-muted-foreground" /><h3 className="text-sm font-medium">多通道分组告警路由</h3>
            {channels && channels.length > 0 && <Badge variant="secondary" className="tnum font-normal">{channels.filter((c) => c.enabled).length} / {channels.length} 启用</Badge>}
          </Row>
          <p className="mt-1 text-xs leading-relaxed text-muted-foreground">支持同时配置多个独立命名的 Telegram、Bark、飞书、钉钉、企微、Discord 或 Webhook 通道，并按「节点分组 × 事件类型」智能路由。</p>
        </div>
        <Button size="sm" onClick={() => setDraft({ kind: "feishu", groups: "", events: "", enabled: true })}><Plus className="size-4" /> 添加通道</Button>
      </Row>

      {channels && channels.length > 0 ? (
        <Columns gap={3}>
          {channels.map((ch) => {
            const spec = PLATFORMS[ch.kind] ?? PLATFORMS.webhook, grps = splitCsvList(ch.groups), evLabels = splitCsvList(ch.events).map((k) => EVENT_NAMES.get(k) ?? k)
            return (
              <div key={ch.id} className={`flex flex-col justify-between gap-3 rounded-xl border p-4 transition-opacity ${ch.enabled ? "bg-muted/15" : "bg-muted/5 opacity-65"}`}>
                <Stack space={2.5}>
                  <Row split align="start">
                    <Stack space={1} className="min-w-0">
                      <Row wrap gap={1.5}><Badge variant="outline" className={`font-normal ${spec.badgeCls}`}>{spec.label}</Badge><span className="truncate text-sm font-medium">{ch.name}</span></Row>
                      <p className="tnum truncate font-mono text-[11px] text-muted-foreground" title={ch.target}>{ch.target}</p>
                    </Stack>
                    <Switch checked={ch.enabled} disabled={busyId === ch.id} aria-label={`启用 ${ch.name}`} onCheckedChange={(v) => toggleChannel(ch, v)} />
                  </Row>
                  <Row wrap align="stretch" gap={1} className="text-[11px]">
                    {grps.length ? grps.map((g) => <Badge key={g} variant="secondary" className="font-normal">分组: {g}</Badge>) : <Badge variant="secondary" className="font-normal">全站节点</Badge>}
                    {evLabels.length ? evLabels.map((lbl) => <Badge key={lbl} variant="outline" className="font-normal text-muted-foreground">{lbl}</Badge>) : <Badge variant="outline" className="font-normal text-muted-foreground">全部事件</Badge>}
                  </Row>
                </Stack>
                <Row gap={1} className="justify-end border-t pt-2.5">
                  <Button size="xs" variant="outline" disabled={testingId === ch.id} onClick={() => sendProbe(ch)}><Send className="size-3" /> {testingId === ch.id ? "发送中…" : "测试"}</Button>
                  <Button size="xs" variant="ghost" onClick={() => setDraft(ch)}><Pencil className="size-3" /> 编辑</Button>
                  <Button size="xs" variant="ghost" className="text-destructive hover:text-destructive" onClick={() => setToDelete(ch)}><Trash2 className="size-3" /> 删除</Button>
                </Row>
              </div>
            )
          })}
        </Columns>
      ) : channels ? <div className="rounded-xl border border-dashed py-7 text-center text-xs text-muted-foreground">暂未添加多命名路由通道。点击右上角「添加通道」可创建飞书、钉钉、Bark、Discord、企微或分组专属 TG 机器人。</div> : null}
      {draft && <ChannelEditorDialog initial={draft} knownGroups={knownGroups} onClose={() => setDraft(null)} onSaved={refresh} />}
      {toDelete && <ConfirmDialog title={`删除通知通道「${toDelete.name}」？`} description="删除后该通道将不再接收任何告警通知。" confirmLabel="确认删除" busy={busyId === toDelete.id} onClose={() => setToDelete(null)} onConfirm={confirmDelete} />}
    </Card>
  )
}
