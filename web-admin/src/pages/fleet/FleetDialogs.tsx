import { uninstallCommand, type CommandPlatform } from "@/lib/agentCommands"
import { Copy } from "lucide-react"
import { FlexItem, Flow, Columns, Stack, Tiles, SettingsSection, Tracks } from "@/components/ui/layout"
import { Modal } from "@/components/ui/ModalFrame"
import { Choice, SelectItem } from "@/components/ui/ChoiceMenu"
import { Label, Button, Input } from "@/components/ui"
import { useMemo, useState } from "react"
import type { BatchForm } from "./BatchActions"
import { copy, Command, ConfirmDialog, SegmentField, ChoiceField, fieldBody, OptionRow, Segments, editorDialog, EditorForm, TextField } from "@/components/FieldKit"
import { CountryPicker, nameText, NodePicker } from "@/components/ScopePickers"
import { SuggestInput, ZoneInput } from "@/components/CompletionField"
import { api, batchNodes, groupCounts, jsonInit, type Node } from "@/lib/controlClient"
import { useAssignment } from "@/lib/useAssignment"
import {
  COUNTER_FIELDS, editNode, prepareNode, renewalMonths, switchMeter, watchList,
} from "@/lib/nodeDraft"
import { useDraft, useFormSave, useTextField } from "@/lib/useDialogSave"
import { addMonths, displayNames, uptime, utcOffset } from "@/lib/displayUnits"
import { unresolvedOf, useSettings, zonesOf } from "@/lib/siteOptions"
import { MUTE_WINDOWS } from "./fleetUi"
import { NodeAdvancedSecurityAndDdns } from "./NodeAdvancedTab"

export { BatchBillingModal, BatchPingBindModal } from "./BatchActions"

export { ConfirmDialog }

export function RemoveNodes({ site, platform, onPlatformChange, batch, ...dialog }:
  React.ComponentProps<typeof ConfirmDialog> & {
    site: string | null; batch?: boolean; platform: CommandPlatform; onPlatformChange: (next: CommandPlatform) => void
  }) {
  const command = site === null ? "" : uninstallCommand(site, platform)
  const heading = batch ? "卸载各机器上的 agent" : "卸载 agent"
  return <ConfirmDialog {...dialog}>
    {command && (
      <Stack space={2}>
        <Flow wrap split>
          <Label className="text-sm font-medium">{heading}</Label>
          <Flow gap={1.5}>
            <Segments label="卸载平台" value={platform} onPick={onPlatformChange} options={[{ key: "unix", label: "Linux/BSD" }, { key: "windows", label: "Windows" }]} />
            <Button variant="ghost" size="sm" onClick={() => copy(command)}><Copy className="size-4" /> 复制</Button>
          </Flow>
        </Flow>
        <Command>{command}</Command>
        {!batch && <p className="text-xs text-muted-foreground">{platform === "windows" ? "在管理员 PowerShell 执行，停止并移除 Windows 服务与二进制文件。" : "在这台机器上以 root 执行，停止 agent，删除二进制、env 文件和服务文件。"}</p>}
      </Stack>
    )}
  </ConfirmDialog>
}

const splitField = "col-span-2 sm:col-span-1"
const baseUnits = [1024, 1000].map(mb => ({ key: String(mb), label: `1 GB = ${mb} MB` }))
const TRAFFIC_MODES: [string, string][] = [["sum", "上下行相加"], ["max", "取较大值"], ["up", "仅上行"], ["down", "仅下行"]]
const ISO_HINTS = ["中国 CN", "中国香港 HK", "中国台湾 TW", "日本 JP", "新加坡 SG", "韩国 KR", "美国 US", "德国 DE"]
const FX_HINTS = ["美元 USD", "人民币 CNY", "港币 HKD", "新台币 TWD", "欧元 EUR", "日元 JPY"]
const WATCH_EXAMPLES = ["systemd:nginx", "systemd:docker", "proc:xray", "port:80", "port:443", "win_svc:W3SVC"]

const tabLabels = { basic: "基本", guard: "守护与探测", traffic: "流量", billing: "计费" }
type TabKey = keyof typeof tabLabels
const TAB_ITEMS = (Object.keys(tabLabels) as TabKey[]).map(key => ({ key, label: tabLabels[key] }))
const TAB_BY_FIELD: Partial<Record<keyof Node, TabKey>> = {
  watch_targets: "guard", probe_extra: "guard", traffic_mode: "traffic", traffic_limit: "traffic", traffic_base: "traffic",
  traffic_reset_day: "traffic", traffic_reset_time: "traffic", billing_timezone: "traffic", price: "billing", currency: "billing", billing_cycle: "billing", expires_at: "billing",
}

const currencyName = displayNames("currency")
function currencyNote(iso: string) {
  const label = currencyName(iso)
  return label === iso ? "未知代码，照原样显示" : label ?? undefined
}

function useHubZoneMeta() {
  const { s, get } = useSettings(true)
  if (!s) return { label: "加载中", zones: [] as string[], unresolved: [] as string[] }
  const tz = get("timezone") || get("timezone_system")
  const off = utcOffset(Number(get("timezone_offset", "0")))
  return { label: tz ? `${tz}，${off}` : off, zones: zonesOf(s), unresolved: unresolvedOf(s) }
}

const ExampleLine = ({ list }: { list: string[] }) => <p>例如：{list.map((s, i) => <span key={s}>{i > 0 && "、"}<span className="whitespace-nowrap">{s}</span></span>)}</p>

function GroupField({ label, hint, nodes, value, onChange }: { label: string; hint: string; nodes: Pick<Node, "group">[]; value: string; onChange: (value: string) => void }) {
  const groups = useMemo(() => Array.from(groupCounts(nodes), ([value, count]) => ({
    value, note: `${count} 台`,
  })), [nodes])
  const control = !groups.length
    ? <Input maxLength={13} value={value} onChange={(e) => onChange(e.target.value)} placeholder="未分组" />
    : <SuggestInput options={() => groups} empty="未分组" label="分组" value={value} onChange={onChange} maxLength={13} fresh={(s) => `新分组「${s}」，保存后生效`} />
  return fieldBody({ label, hint }, control)
}

// A preselected batch and a picker use the same empty-group and save rules.
function useGroupEdit(ids: number[], done: () => void, focus?: (group: string) => void) {
  const [value, onChange] = useState("")
  const group = value.trim()
  const label = group ? `设为「${group}」` : "移出分组"
  const change = group ? `设为分组「${group}」` : label
  const [busy, submit] = useFormSave(done, commit => commit(
    () => batchNodes({ ids, action: "set_group", group }),
    focus ? `已把 ${ids.length} 台${label}` : `已将 ${ids.length} 台节点${change}`,
    () => focus?.(group),
  ))
  return { input: { value, onChange }, label, busy, submit }
}

export function BatchGroupModal({ ids, nodes, onClose, onDone }: BatchForm & { nodes: Node[] }) {
  const { input, label, busy, submit } = useGroupEdit(ids, onDone)
  return editorDialog({
    title: "批量修改分组", description: `已选中 ${ids.length} 台节点，留空保存表示移出分组。`, onClose, save: [busy, submit],
    submitLabel: label,
  },
    <GroupField label="目标分组" hint="公开页可见，最多 13 字" nodes={nodes} {...input} />
  )
}

export function GroupDialog({ nodes, onClose, onSaved }: { nodes: Node[]; onClose: () => void; onSaved: (id: number, group: string) => void }) {
  const { chosen, ids, toggle } = useAssignment(nodes, () => [])
  const { input, label, busy, submit } = useGroupEdit(ids, onClose, group => {
    const first = nodes.find(n => chosen.has(n.id) && n.group !== group)
    onSaved(first?.id ?? ids[0], group)
  })
  return editorDialog({
    title: "设置分组", description: "勾选节点，设为同一个分组。改名或解散：先筛选出这个分组、全选，再填新名字或清空。", width: "2xl", manual: true,
    onClose, save: [busy, submit], submitDisabled: !ids.length,
    submitContent: <><span className="truncate">{label}</span>{ids.length > 0 && <span className="tnum shrink-0">（{ids.length} 台）</span>}</>,
  }, <>
      <GroupField label="分组名" hint="公开页可见，最多 13 字；留空为移出分组" nodes={nodes} {...input} />
      <NodePicker nodes={nodes} chosen={chosen} onPick={toggle} />
    </>)
}

export function CreateNode({ onClose, onSaved }: { onClose: () => void; onSaved: (id: number) => void }) {
  const { text, input } = useTextField("名称", "", 64)
  const formSave = useFormSave(onClose, (commit) => text ? commit(
    () => api<{ id: number }>("/nodes", jsonInit("POST", { name: text })),
    "节点已添加",
    ({ id }) => onSaved(id),
  ) : "请填写节点名称")

  return editorDialog({
    title: "添加节点", onClose, save: formSave, submitLabel: "添加",
  },
    <TextField {...input} autoFocus placeholder="香港 · 甲商家" />
  )
}

export function NodeForm({ node, nodes, onClose, onSaved }: { node: Node; nodes: Node[]; onClose: () => void; onSaved: (group?: string) => void }) {
  const [tab, setTab] = useState<TabKey>("basic")
  const { draft: form, set: setField, field, input, replace: setForm } = useDraft(() => editNode(node))
  const { counters, watchStr, unitKind } = form
  const [bumpCount, setBumpCount] = useState(0)

  const hubZone = useHubZoneMeta()
  const badTz = Boolean(form.billing_timezone && form.billing_timezone === node.billing_timezone && hubZone.unresolved.includes(form.billing_timezone))

  const periodMo = renewalMonths(form)
  const canRenew = unitKind !== "once" && Number.isInteger(periodMo) && periodMo > 0 && Boolean(form.expires_at)
  const addWatch = (example: string) => {
    const list = watchList(watchStr)
    if (!list.includes(example)) setField("watchStr", [...list, example].join(", "))
  }
  const setCounter = (key: keyof typeof counters, value: string) =>
    setForm((prev) => ({ ...prev, counters: { ...prev.counters, [key]: value } }))
  const changeBase = (next: number) => setForm((current) => switchMeter(node, current, next))

  const [busy, submit] = useFormSave(onClose, (commit) => {
    const plan = prepareNode(node, form)
    if ("error" in plan) {
      setTab(plan.tab)
      return plan.error
    }

    const { patch, correction } = plan
    const fields = Object.keys(patch) as (keyof Node)[]
    let correcting = false
    const put = (suffix: string, body: object) => api(`/nodes/${node.id}${suffix}`, jsonInit("PUT", body))
    const write = async () => {
      if (fields.length) await put("", patch)
      correcting = Object.keys(correction).length > 0
      if (correcting) await put("/traffic", correction)
    }
    return commit(write, "节点设置已保存", () => onSaved(patch.group), () => {
      if (correcting) return setTab("traffic")
      const affected = new Set(fields.map((key) => TAB_BY_FIELD[key] ?? "basic"))
      if (!affected.has(tab)) setTab(TAB_ITEMS.find((item) => affected.has(item.key))?.key ?? tab)
    })
  })

  const muteLeft = Math.max(0, (form.mute_until ?? 0) - Math.floor(Date.now() / 1000))

  const views: Record<TabKey, () => React.ReactNode> = {
    basic: () => (
      <Stack>
        <Columns>
          <TextField label="名称" maxLength={64} {...field("name")} />
          <GroupField label="分组" hint="公开页可见，留空为未分组" nodes={nodes} value={form.group ?? ""} onChange={(v) => setField("group", v)} />
          <TextField label="公开备注" {...field("public_remark")} placeholder="公开页可见，最多 100 字" />
          <TextField label="私有备注" {...field("remark")} placeholder="仅管理员可见" />
        </Columns>
        <SettingsSection>
          <Tracks gap={4} className="sm:grid-cols-[1fr_1fr_11rem]">
            <TextField label="IPv4" {...field("ipv4_pin")} placeholder={`自动：${node.ipv4_auto || "无"}`} />
            <TextField label="IPv6" {...field("ipv6_pin")} placeholder={`自动：${node.ipv6_auto || "无"}`} />
            {fieldBody({
              label: "国旗 / 国家地区",
              className: "w-44 sm:w-auto",
              helpWidth: "max-w-72",
              help: <><p>用于手动指定首页卡片显示的国旗与归属地区；适合广播 IP、中转机或 GeoIP 识别不准的机器。留空则按 IP 自动识别。</p><ExampleLine list={ISO_HINTS} /></>,
            },
              <CountryPicker value={form.country_pin ?? ""} auto={node.country_auto} onChange={(v) => setField("country_pin", v)} />
            )}
          </Tracks>
          <p className="text-xs leading-relaxed text-muted-foreground">留空按 IP 自动识别；若服务器实际地区与 IP 识别不符，点开「国旗 / 国家地区」即可搜索中文或代码强制修改国旗。</p>
        </SettingsSection>
        <Columns gap={3}>
          <OptionRow title="公开显示" hint="关闭后只在管理后台可见" checked={form.public} onChange={(v) => setField("public", v)} />
          <OptionRow title="离线与负载告警" hint="掉线、高负载或硬件异常时推送通知" checked={Boolean(form.notify)} onChange={(v) => setField("notify", v)} />
        </Columns>
        <Stack space={2} className="rounded-lg border bg-muted/30 px-3 py-2.5 text-sm">
          <div>
            <div className="font-medium">计划维护静默窗口</div>
            <div className="tnum text-xs text-muted-foreground">{muteLeft > 0 ? `维护静默中（剩余 ${uptime(muteLeft)}），期间抑制所有告警` : "未开启维护窗口；变更系统或重启机器前可临时静默告警"}</div>
          </div>
          <Flow wrap align="stretch" gap={1.5} className="pt-1">
            {MUTE_WINDOWS.filter(({ hours }) => hours > 0 || muteLeft > 0).map(({ hours, label }) => (
              <Button key={hours} type="button" size="xs" variant={hours ? "outline" : "ghost"} onClick={() => setField("mute_until", hours ? Math.floor(Date.now() / 1000) + hours * 3600 : 0)}>{label}</Button>
            ))}
          </Flow>
        </Stack>
      </Stack>
    ),
    guard: () => (
      <Stack space={5}>
        {fieldBody({ label: "服务 / 进程 / 端口守护 (watch_targets)", hint: "逗号分隔多个守护目标。Agent 每 10 秒本地巡检一次，异常或恢复时自动触发关键服务告警。" },
          <>
            <Input {...input("watchStr")} spellCheck={false} className="font-mono text-xs" placeholder="systemd:nginx, proc:xray, port:443, win_svc:Spooler" />
            <Flow wrap gap={1.5} className="pt-1">
              <span className="text-[11px] text-muted-foreground">快捷添加示例：</span>
              {WATCH_EXAMPLES.map((ex) => (
                <button key={ex} type="button" onClick={() => addWatch(ex)} className="rounded border bg-muted/40 px-2 py-0.5 font-mono text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground">+ {ex}</button>
              ))}
            </Flow>
        </>
        )}
        <NodeAdvancedSecurityAndDdns node={node} probeExtra={form.probe_extra}
          onProbeChange={(bit, enabled) => setForm(prev => ({
            ...prev, probe_extra: enabled ? prev.probe_extra | bit : prev.probe_extra & ~bit,
          }))} onRblChanged={() => onSaved()} />
      </Stack>
    ),
    traffic: () => (
      <Stack space={6}>
        <Tiles gap={4}>
          <TextField label="每月额度 (GB)" type="number" {...field("limitStr")} placeholder="不限" />
          <ChoiceField label="计算方式" value={form.traffic_mode} onValueChange={(v) => setField("traffic_mode", v)}>
            {TRAFFIC_MODES.map(([v, l]) => <SelectItem key={v} value={v}>{l}</SelectItem>)}
          </ChoiceField>
          <SegmentField label="商家计量" hint="照商家后台的算法选，本页的 GB 与这台节点的流量显示都按它换算" className="col-span-2" options={baseUnits} value={form.traffic_base === 1000 ? "1000" : "1024"} onPick={(v) => changeBase(Number(v))} />
          {fieldBody({ label: "每月重置", hint: "按商家时区，可精确到秒；改后本月重算", className: splitField },
            <Flow>
              <Input type="number" min={1} max={31} aria-label="重置日" className="w-16 shrink-0" {...input("dayStr")} />
              <span className="shrink-0 text-sm text-muted-foreground">号</span>
              <Input type="time" step={1} aria-label="重置时刻" className="min-w-0 flex-1" {...input("timeStr")} />
            </Flow>
          )}
          {fieldBody({ label: "商家时区", hint: badTz ? undefined : `hub 现为 ${hubZone.label}`, className: splitField },
            <>
              <ZoneInput zones={hubZone.zones} empty="跟随 hub" value={form.billing_timezone ?? ""} onChange={(v) => setField("billing_timezone", v)} />
              {badTz && <p className="text-xs text-amber-600 dark:text-amber-400">hub 所在机器上找不到这个时区，现跟随 hub；装上 tzdata 即恢复</p>}
          </>
          )}
        </Tiles>
        <details className="rounded-lg border bg-muted/30 px-3 py-2.5">
          <summary className="cursor-pointer text-sm font-medium">流量校正</summary>
          <p className="mt-2 text-xs leading-relaxed text-muted-foreground">按 GB 填入需要校正的值，未修改的计数器继续正常累计。</p>
          <Tiles gap={4} className="mt-3">
            {COUNTER_FIELDS.map(([key, caption]) => (
              <TextField key={key} label={`${caption} (GB)`} type="number" step="0.001"
                value={counters[key]} onValue={value => setCounter(key, value)}
              />
            ))}
          </Tiles>
        </details>
      </Stack>
    ),
    billing: () => (
      <Tiles gap={4}>
        <TextField label="价格" type="number" min="0" step="0.01" {...field("priceStr")} placeholder="免费" />
        <TextField label="货币" hint={currencyNote(form.currency.toUpperCase())} helpWidth="max-w-72" help={<><p>填三个字母的货币代码，大小写都行。</p><ExampleLine list={FX_HINTS} /></>} maxLength={3} autoCapitalize="characters" spellCheck={false} className="uppercase" {...field("currency")} placeholder="USD" />
        {fieldBody({ label: "付款周期", className: splitField },
          <Flow align="stretch">
            {unitKind !== "once" && <Input type="number" min="1" step="1" aria-label="周期长度" className="w-16 shrink-0" {...input("unitQty")} />}
            <Choice triggerClass="min-w-0 flex-1" value={unitKind} onValueChange={(v) => setField("unitKind", v)}>
              <SelectItem value="months">月</SelectItem><SelectItem value="years">年</SelectItem><SelectItem value="once">一次性</SelectItem>
            </Choice>
          </Flow>
        )}
        {fieldBody({
          label: "到期时间",
          hint: "按商家时区跨日",
          className: splitField,
          action: canRenew && <Button type="button" variant="outline" size="xs" className="-my-1" title="提前续费后点这里，到期时间往后加一个付款周期，保存后生效" onClick={() => { setField("expires_at", addMonths(form.expires_at!, periodMo)); setBumpCount((n) => n + 1) }}>续期</Button>,
        },
          <div className="relative">
            <Input type="date" {...input("expires_at")} />
            {bumpCount > 0 && <span key={bumpCount} aria-hidden className="pointer-events-none absolute -top-4 left-1/2 -translate-x-1/2 text-sm font-semibold text-primary animate-[renewed_900ms_ease-out_forwards] motion-reduce:hidden">+1</span>}
          </div>
        )}
      </Tiles>
    ),
  }

  return (
    <Modal
      onClose={onClose}
      preventAutoFocus
      className="flex flex-col gap-0 overflow-hidden p-0 sm:h-[min(42rem,calc(100dvh-2rem))] sm:max-w-2xl"
      title={nameText(node.name)}
      titleClass="pr-6"
      tabs={<Flow align="stretch" gap={0} className="justify-center sm:justify-start"><Segments label="设置分页" options={TAB_ITEMS} value={tab} onPick={setTab} /></Flow>}
    >
      <EditorForm noValidate className="flex min-h-0 flex-1 flex-col" onSubmit={submit} inset
        onClose={onClose} primary={<Button type="submit" disabled={busy}>保存</Button>}>
        <FlexItem grow className="min-h-0 overflow-y-auto px-6 py-5 [scrollbar-gutter:stable]">
          {views[tab]()}
        </FlexItem>
      </EditorForm>
    </Modal>
  )
}
