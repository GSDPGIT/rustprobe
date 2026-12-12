import { useMemo, useState } from "react"
import { CalendarClock, ChevronRight, FileText, Send } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, Field, OptionRow, Segments, TEXTAREA, TextField } from "@/components/common"
import { NodePicker } from "@/components/pickers"
import { Badge, Button, Card, Columns, Input, Row, Stack, Switch } from "@/components/ui"
import { api, batchNodes, groupsOf, useStaticNodes, type Node } from "@/lib/api"
import { NOTIFY_BASE_RULES, NOTIFY_RESOURCE_RULES, normalizeNotifyPatch, useSettings } from "@/lib/settings"
import { AlertLogsPanel } from "./alerts/AlertLogsPanel"
import { MultiChannelMatrix, splitCsvList } from "./alerts/ChannelMatrixPanel"
import { WebPushFold } from "./alerts/WebPushPanel"

const VARS_HINT = "{{title}} {{message}} {{node}} {{event}} {{site}} {{time}}"
const SAMPLE_VARS = { title: "🔴 香港 · 甲商家 离线", message: "最后上报 09-15 20:13 +08:00", node: "香港 · 甲商家", event: "offline", time: "09-15 20:16 +08:00" }

const THRESHOLD_SPECS = [
  ["notify_cpu", "CPU 持续高负载阈值（%）", "0–100，持续超限触发告警，填 0 关闭（推荐 90）", 100, "0"],
  ["notify_mem", "内存高占用阈值（%）", "0–100，已用内存达到该比例时告警，填 0 关闭（推荐 90）", 100, "0"],
  ["notify_disk", "总盘 / 单分区满载阈值（%）", "0–100，总磁盘或任一挂载分区超限告警，填 0 关闭（推荐 90）", 100, "0"],
  ["notify_loss", "探测丢包率阈值（%）", "0–100，TCP / ICMP / HTTP 拨测丢包率超限告警，填 0 关闭", 100, "0"],
  ["notify_loss_mins", "丢包持续防抖（分钟）", "0–30，填 0 默认 90 秒 / 3 次连续确认，填 2–15 分钟可有效过滤短时波动", 30, "0"],
  ["notify_metric_mins", "CPU / 内存 / 磁盘防抖（分钟）", "0–30，填 0 默认 90 秒 / 3 次连续确认，避免瞬时飙高误报", 30, "0"],
  ["notify_cert", "HTTPS 证书到期预警（天）", "0–365，SSL 证书剩余天数不足时提醒，默认 14，填 0 关闭", 365, "14"],
] as const

const MAIN_TOGGLES = [
  ["notify_service", "关键服务异常提醒 (notify_service)", "节点配置的 watch_targets（systemd / 进程 / 端口 / Windows 服务）探活失败或恢复时告警", true],
  ["notify_oom", "内核 OOM Kill 提醒 (notify_oom)", "检测到 Linux 内核或 cgroup 触发 OOM Killer 强杀进程时立即推送告警", true],
  ["notify_container", "Docker / Podman 容器异常退出告警", "节点上原本运行中的容器变为 exited / dead 异常状态时告警", false],
  ["notify_smart", "硬盘 S.M.A.R.T. 寿命临界预警", "物理硬盘健康状态变为 warn / crit 或磨损度临界时立即告警", true],
] as const

const EXTRA_TOGGLES = [
  ["notify_ssh", "SSH 安全审计告警 (notify_ssh)", "检测到外部异常 Root 登录或高频 SSH 暴力破解风险时推送通知"],
  ["notify_rbl", "IP 黑名单命中告警 (notify_rbl)", "节点公网 IP 新增命中主流 DNSBL / RBL 黑名单时告警"],
  ["notify_domain", "域名到期 / DNS 防劫持 / 证书链告警 (notify_domain)", "RDAP 注册临期、中间证书链缺失或权威 DNS 解析偏离期望 IP 时告警"],
  ["notify_push", "被动心跳看门狗失联告警 (notify_push)", "Push Monitor / Cron 打卡任务超出期望周期与宽限缓冲仍未上报时告警"],
  ["notify_homelab", "Homelab 宿主机告警 (notify_homelab)", "ZFS 存储池降级 (DEGRADED/FAULTED) 或 UPS 切换电池供电 (OB/LB) 时立即告警"],
] as const

function PreviewBox({ tpl, site, isJson = false }: { tpl: string; site: string; isJson?: boolean }) {
  if (!tpl.trim()) return <p className="text-xs text-muted-foreground">留空保存即恢复默认模板</p>
  const map: Record<string, string> = { ...SAMPLE_VARS, site }
  let out = tpl.replace(/\{\{(?:(\w+)\}\})?/g, (raw, k?: string) => (!k || !Object.hasOwn(map, k) ? raw : isJson ? JSON.stringify(map[k]).slice(1, -1) : map[k]))
  if (isJson) {
    try { out = JSON.stringify(JSON.parse(out), null, 2) }
    catch { return <p className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">代入后不是合法 JSON，保存会被拒绝。占位符要写在引号里，例如 "text": "{"{{title}}"}"</p> }
  }
  return (
    <Stack space={1}>
      <div className="text-xs text-muted-foreground">预览（以一条离线通知为例）</div>
      <pre className="overflow-x-auto rounded-md bg-muted/50 px-3 py-2 font-mono text-xs whitespace-pre-wrap break-all">{out}</pre>
    </Stack>
  )
}

const LegacyFold = ({ title, active, children }: { title: string; active: boolean; children: React.ReactNode }) => (
  <Card className="p-5">
    <details className="group">
      <summary className="flex cursor-pointer list-none items-center justify-between gap-3 rounded-md outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 [&::-webkit-details-marker]:hidden">
        <span className="flex items-center gap-2 text-sm font-medium"><ChevronRight className="size-4 text-muted-foreground transition-transform group-open:rotate-90" />{title}</span>
        <Badge variant={active ? "secondary" : "outline"}>{active ? "已配置" : "未配置"}</Badge>
      </summary>
      <Stack className="mt-4">{children}</Stack>
    </details>
  </Card>
)

function NodeNotifyMatrix() {
  const { nodes, refresh } = useStaticNodes()
  const [edits, setEdits] = useState<Map<number, boolean>>(() => new Map())
  const [saving, setSaving] = useState(false)

  const flagOf = (n: Node) => edits.get(n.id) ?? Boolean(n.notify)
  const onIds = nodes.filter((n) => flagOf(n) && !n.notify).map((n) => n.id)
  const offIds = nodes.filter((n) => !flagOf(n) && n.notify).map((n) => n.id)
  const dirty = onIds.length + offIds.length > 0
  if (edits.size && !dirty && !saving) setEdits(new Map())

  const commit = async () => {
    setSaving(true)
    try {
      if (onIds.length) await batchNodes({ ids: onIds, action: "set_notify", notify: true })
      if (offIds.length) await batchNodes({ ids: offIds, action: "set_notify", notify: false })
      toast.success("节点告警开关已保存")
    } catch (e) { toast.error((e as Error).message) } finally { refresh(); setSaving(false) }
  }

  const diffNotes = [onIds.length && `打开 ${onIds.length} 台`, offIds.length && `关闭 ${offIds.length} 台`].filter(Boolean)

  return (
    <Card variant="panel">
      <div>
        <h3 className="text-sm font-medium">启用告警的节点</h3>
        <p className="tnum mt-1 text-xs text-muted-foreground">
          离线通知、系统资源超限、容器异常退出与硬盘健康告警按节点启用（处于维护静默期的节点自动抑制告警）。已开启 {nodes.filter((n) => n.notify).length} / {nodes.length} 台
          {diffNotes.length > 0 && <span className="text-foreground">，待保存：{diffNotes.join("、")}</span>}
        </p>
      </div>
      <NodePicker nodes={nodes} chosen={new Set(nodes.filter(flagOf).map((n) => n.id))} disabled={saving} onPick={(list, on) => setEdits((prev) => { const next = new Map(prev); list.forEach((n) => next.set(n.id, on)); return next })} />
      <div className="flex justify-end gap-2">
        <Button size="sm" variant="ghost" disabled={!dirty || saving} onClick={() => setEdits(new Map())}>撤销</Button>
        <Button size="sm" disabled={!dirty || saving} onClick={commit}>保存节点开关</Button>
      </div>
    </Card>
  )
}

export function Notify() {
  const { s, set, save } = useSettings()
  const { nodes } = useStaticNodes()
  const allGroups = useMemo(() => groupsOf(nodes), [nodes])
  const [view, setView] = useState<"config" | "logs">("config")
  const [testing, setTesting] = useState(false)
  const [digestTesting, setDigestTesting] = useState(false)
  if (!s) return null

  const get = (k: string, def = "") => String(s[k] ?? def)
  const secretPatch = (...ks: string[]) => Object.fromEntries(ks.filter((k) => typeof s[k] === "string" && s[k] !== "").map((k) => [k, get(k)]))
  const secretHint = (k: string) => (s[`${k}_set`] ? "已设置，留空不变" : "未设置")
  const digestSched = (["off", "daily", "weekly"].includes(get("digest_schedule")) ? get("digest_schedule") : "off") as "off" | "daily" | "weekly"
  const pickedGroups = splitCsvList(get("notify_groups"))

  const runTest = async (url: string, setFlag: (b: boolean) => void, onOk: (res: unknown) => void, body?: string) => {
    setFlag(true)
    try { onOk(await api(url, { method: "POST", body })) } catch (e) { toast.error((e as Error).message) } finally { setFlag(false) }
  }

  const saveDigest = () => {
    const raw = get("digest_hour", "9").trim()
    const hr = raw === "" ? 9 : Number(raw)
    if (!Number.isInteger(hr) || hr < 0 || hr > 23) return void toast.error("推送整点时刻需填写 0–23 之间的整数")
    save({ digest_schedule: digestSched, digest_hour: String(hr) }, "舰队管家简报配置已保存")
  }

  const saveBase = () => {
    const res = normalizeNotifyPatch(NOTIFY_BASE_RULES, (k) => get(k))
    if (!res.ok) return void toast.error(res.error)
    save({ ...res.patch, notify_login: s.notify_login === "off" ? "off" : "on" }, "基础提醒规则已保存")
  }

  const saveMetrics = () => {
    const res = normalizeNotifyPatch(NOTIFY_RESOURCE_RULES, (k) => (s[k] === undefined ? NOTIFY_RESOURCE_RULES.find((r) => r.key === k)!.fallback : get(k)))
    if (!res.ok) return void toast.error(res.error)
    const flags = Object.fromEntries([
      ...MAIN_TOGGLES.map(([k, , , onByDef]) => [k, onByDef ? (s[k] === "off" ? "off" : "on") : (s[k] === "on" ? "on" : "off")]),
      ...EXTRA_TOGGLES.map(([k]) => [k, s[k] === "off" ? "off" : "on"]),
    ])
    save({ ...res.patch, notify_groups: [...new Set(pickedGroups)].join(","), ...flags }, "负载、服务守护与安全/宿主机规则已保存")
  }

  return (
    <Stack>
      <Row wrap split>
        <Segments label="通知中心视图" value={view} onPick={setView} options={[{ key: "config", label: "通知路由与告警规则" }, { key: "logs", label: <span className="inline-flex items-center gap-1"><FileText className="size-3.5" /> 告警投递审计日志</span> }]} />
      </Row>
      {view === "logs" ? <AlertLogsPanel /> : (
        <>
          <MultiChannelMatrix />
          <WebPushFold />
          <Card variant="panel">
            <Row wrap split align="start" gap={3}>
              <div>
                <Row><CalendarClock className="size-4 text-muted-foreground" /><h3 className="text-sm font-medium">每日 / 每周舰队管家简报</h3></Row>
                <p className="mt-1 text-xs leading-relaxed text-muted-foreground">按站点时区定时汇总全站节点在线率、本期总流量消耗、即将到期账单与月度成本折算，投递至订阅了「定期简报」事件的通知通道。</p>
              </div>
              <Button size="sm" variant="secondary" disabled={digestTesting} onClick={() => void runTest("/notify/digest-test", setDigestTesting, () => toast.success("测试简报已触发投递，可在「投递审计日志」查看详情"), "{}")}>
                <Send className="size-3.5" /> {digestTesting ? "生成发送中…" : "立即发送测试简报"}
              </Button>
            </Row>
            <div className="grid items-end gap-4 sm:grid-cols-[auto_10rem_1fr]">
              <Field label="简报推送频率"><Segments label="简报推送频率" value={digestSched} onPick={(v) => set("digest_schedule", v)} options={[{ key: "off", label: "关闭" }, { key: "daily", label: "每日简报" }, { key: "weekly", label: "每周一简报" }]} /></Field>
              <TextField
                label="推送整点（0–23 时）"
                type="number"
                min={0}
                max={23}
                className="tnum"
                value={get("digest_hour", "9")}
                onValue={(value) => set("digest_hour", value)}
                placeholder="9"
              />
              <div><Button size="sm" onClick={saveDigest}>保存简报配置</Button></div>
            </div>
          </Card>

          <NodeNotifyMatrix />

          <Card variant="panel">
            <div>
              <h3 className="text-sm font-medium">节点离线、流量与账单提醒</h3>
              <p className="mt-1 text-xs text-muted-foreground">控制节点掉线宽限时间、月度流量配额预警以及账单续期汇总提醒，填 <code>0</code> 关闭对应提醒。</p>
            </div>
            <Columns columns={3}>
              <TextField
                label="离线宽限期（分钟）"
                hint="断开超过这么久才算离线，1–30"
                type="number"
                min={1}
                max={30}
                className="tnum"
                value={get("notify_grace")}
                onValue={(value) => set("notify_grace", value)}
              />
              <TextField
                label="流量提醒（%）"
                hint="本期用量达到该比例和 100% 时各提醒一次，填 0 关闭"
                type="number"
                min={0}
                max={100}
                className="tnum"
                value={get("notify_traffic")}
                onValue={(value) => set("notify_traffic", value)}
              />
              <TextField
                label="到期提醒（天）"
                hint="每天 9 点汇总这么多天内到期的节点，自动续期时也提醒，填 0 关闭"
                type="number"
                min={0}
                max={365}
                className="tnum"
                value={get("notify_expiry")}
                onValue={(value) => set("notify_expiry", value)}
              />
            </Columns>
            <Row className="text-sm">
              <Switch aria-labelledby="notify-login-label" checked={s.notify_login !== "off"} onCheckedChange={(v) => set("notify_login", v ? "on" : "off")} />
              <span id="notify-login-label">登录管理后台时发送安全提醒</span>
            </Row>
            <div><Button size="sm" onClick={saveBase}>保存基础提醒</Button></div>
          </Card>

          <Card variant="panel">
            <div>
              <h3 className="text-sm font-medium">系统负载、网络质量与容器 / 硬盘健康告警</h3>
              <p className="mt-1 text-xs leading-relaxed text-muted-foreground">数值项填 <code>0</code> 关闭。当资源占用、探测丢包持续超阈值，或容器意外退出、物理盘 S.M.A.R.T. 寿命告警时推送通知。</p>
            </div>
            <Columns className="lg:grid-cols-3">
              {THRESHOLD_SPECS.map(([key, label, hint, max, def]) => (
                <TextField
                  key={key}
                  label={label}
                  hint={hint}
                  type="number"
                  min={0}
                  max={max}
                  className="tnum"
                  value={get(key, def)}
                  onValue={(value) => set(key, value)}
                  placeholder={def}
                />
              ))}
            </Columns>
            <Field label="全局告警生效节点分组（留空表示全部节点分组）" hint="逗号分隔分组名；仅属于所选分组的节点会触发离线、流量、丢包与负载告警（点击下方胶囊快速切换）">
              <Stack space={2}>
                <Input value={get("notify_groups")} onChange={(e) => set("notify_groups", e.target.value)} placeholder="留空 = 全部节点分组，如 主力线路,香港节点" />
                {allGroups.length > 0 && (
                  <Row wrap align="stretch" gap={1.5}>
                    {allGroups.map((g) => {
                      const on = pickedGroups.some((x) => x.toLowerCase() === g.toLowerCase())
                      return (
                        <button key={g} type="button" onClick={() => set("notify_groups", (on ? pickedGroups.filter((x) => x.toLowerCase() !== g.toLowerCase()) : [...pickedGroups, g]).join(","))} className={`rounded-full border px-2.5 py-0.5 text-[11px] transition-colors ${on ? "border-primary/40 bg-primary/12 font-medium text-primary" : "border-border bg-muted/40 text-muted-foreground hover:text-foreground"}`}>
                          {on ? "✓ " : "+ "}{g}
                        </button>
                      )
                    })}
                    {get("notify_groups").trim() !== "" && <button type="button" onClick={() => set("notify_groups", "")} className="rounded-full px-2 py-0.5 text-[11px] text-muted-foreground underline hover:text-foreground">清空（全部分组）</button>}
                  </Row>
                )}
              </Stack>
            </Field>
            <Columns gap={3} className="pt-1">
              {MAIN_TOGGLES.map(([key, title, hint, defOn]) => (
                <OptionRow key={key} title={title} hint={hint} toggle><Switch checked={defOn ? s[key] !== "off" : s[key] === "on"} onCheckedChange={(v) => set(key, v ? "on" : "off")} /></OptionRow>
              ))}
            </Columns>
            <AdvancedFold variant="inline" title="安全审计、域名看门狗与宿主机深采事件开关" summary="控制 SSH 爆破/Root 登录、IP 黑名单 (RBL)、域名证书链、心跳看门狗与 PVE/ZFS/UPS 异常提醒">
              <Columns gap={3}>
                {EXTRA_TOGGLES.map(([key, title, hint]) => (
                  <OptionRow key={key} title={title} hint={hint} toggle><Switch checked={s[key] !== "off"} onCheckedChange={(v) => set(key, v ? "on" : "off")} /></OptionRow>
                ))}
              </Columns>
            </AdvancedFold>
            <div><Button size="sm" onClick={saveMetrics}>保存负载与硬件规则</Button></div>
          </Card>

          <Stack space={3} className="pt-2">
            <Row wrap split className="px-1">
              <span className="text-xs font-medium text-muted-foreground">全局默认兼容渠道（支持自定义消息模板，接收全站全类别事件）</span>
              <Button size="xs" variant="outline" disabled={testing} onClick={() => void runTest("/notify/test", setTesting, (r) => toast.success(`全站测试通知已发送：${(r as { sent: string[] }).sent.join("、")}`))}>
                <Send className="size-3" /> {testing ? "发送中…" : "测试全部生效渠道"}
              </Button>
            </Row>
            <LegacyFold title="默认 Telegram（模板自定义）" active={Boolean(s.notify_telegram_token_set) && get("notify_telegram_chat") !== ""}>
              <Columns>
                <TextField
                  label="Bot Token"
                  hint={secretHint("notify_telegram_token")}
                  type="password"
                  autoComplete="off"
                  placeholder={s.notify_telegram_token_set ? "••••••••" : "123456:ABC-DEF…"}
                  value={get("notify_telegram_token")}
                  onValue={(value) => set("notify_telegram_token", value)}
                />
                <TextField
                  label="Chat ID"
                  hint="数字 ID，群组是负数；公开频道可填 @频道名"
                  value={get("notify_telegram_chat")}
                  onValue={(value) => set("notify_telegram_chat", value)}
                  placeholder="-1001234567890"
                />
              </Columns>
              <Field label="消息模板" hint={`纯文本。占位符 ${VARS_HINT}`}><textarea rows={3} className={TEXTAREA} value={get("notify_telegram_text")} onChange={(e) => set("notify_telegram_text", e.target.value)} /></Field>
              <PreviewBox tpl={get("notify_telegram_text")} site={get("site_name") || "RustProbe"} />
              <div className="flex gap-2">
                <Button size="sm" onClick={() => save({ notify_telegram_chat: get("notify_telegram_chat"), notify_telegram_text: get("notify_telegram_text"), ...secretPatch("notify_telegram_token") })}>保存默认 Telegram</Button>
                {s.notify_telegram_token_set && <Button size="sm" variant="ghost" onClick={() => save({ notify_telegram_token: "", notify_telegram_chat: "" }, "已清除默认 Telegram")}>清除</Button>}
              </div>
            </LegacyFold>
            <LegacyFold title="默认 Webhook（JSON 模板自定义）" active={Boolean(s.notify_webhook_url_set)}>
              <TextField
                label="URL"
                hint={secretHint("notify_webhook_url")}
                type="password"
                autoComplete="off"
                placeholder={s.notify_webhook_url_set ? "••••••••" : "https://…"}
                value={get("notify_webhook_url")}
                onValue={(value) => set("notify_webhook_url", value)}
              />
              <Field label="请求头" hint={`可选，一行一个。${s.notify_webhook_headers_set ? "已设置，留空不变" : ""}`}><textarea rows={2} className={TEXTAREA} placeholder={s.notify_webhook_headers_set ? "••••••••" : "Authorization: Bearer xxx"} value={get("notify_webhook_headers")} onChange={(e) => set("notify_webhook_headers", e.target.value)} /></Field>
              <Field label="请求体" hint={`以 POST 发送，Content-Type 为 application/json。占位符 ${VARS_HINT}，须写在引号内`}><textarea rows={4} className={TEXTAREA} value={get("notify_webhook_body")} onChange={(e) => set("notify_webhook_body", e.target.value)} /></Field>
              <PreviewBox tpl={get("notify_webhook_body")} site={get("site_name") || "RustProbe"} isJson />
              <div className="flex gap-2">
                <Button size="sm" onClick={() => save({ notify_webhook_body: get("notify_webhook_body"), ...secretPatch("notify_webhook_url", "notify_webhook_headers") })}>保存默认 Webhook</Button>
                {s.notify_webhook_headers_set && <Button size="sm" variant="ghost" onClick={() => save({ notify_webhook_headers: "" }, "已清除请求头")}>清除请求头</Button>}
                {s.notify_webhook_url_set && <Button size="sm" variant="ghost" onClick={() => save({ notify_webhook_url: "", notify_webhook_headers: "" }, "已清除默认 Webhook")}>清除</Button>}
              </div>
            </LegacyFold>
          </Stack>
        </>
      )}
    </Stack>
  )
}
