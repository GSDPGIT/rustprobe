import { useState } from "react"
import { toast } from "sonner"
import { Field, OptionRow, Segments, TextField } from "@/components/common"
import { CountryPicker, nameText, NodePicker } from "@/components/pickers"
import { SuggestInput, ZoneInput } from "@/components/suggest"
import {
  Button,
  Choice,
  Columns,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Modal,
  Row,
  SelectItem,
  Stack,
  Switch,
} from "@/components/ui"
import { api, batchNodes, changes, gbOf, trafficCorrection, type Node } from "@/lib/api"
import { addMonths, clockSeconds, clockTime, cycleMonths, uptime, utcOffset } from "@/lib/format"
import { unresolvedOf, useSettings, zonesOf } from "@/lib/settings"
import { DialogFormShell, MUTE_WINDOWS } from "./fleetUi"
import { NodeAdvancedSecurityAndDdns } from "./NodeAdvancedTab"

const COUNTER_FIELDS = [["total_rx", "累计下行"], ["total_tx", "累计上行"], ["month_rx", "本月下行"], ["month_tx", "本月上行"]] as const
const TRAFFIC_MODES: [string, string][] = [["sum", "上下行相加"], ["max", "取较大值"], ["up", "仅上行"], ["down", "仅下行"]]
const ISO_HINTS = ["中国 CN", "中国香港 HK", "中国台湾 TW", "日本 JP", "新加坡 SG", "韩国 KR", "美国 US", "德国 DE"]
const FX_HINTS = ["美元 USD", "人民币 CNY", "港币 HKD", "新台币 TWD", "欧元 EUR", "日元 JPY"]
const WATCH_EXAMPLES = ["systemd:nginx", "systemd:docker", "proc:xray", "port:80", "port:443", "win_svc:W3SVC"]

type TabKey = "basic" | "guard" | "traffic" | "billing"
const TAB_ITEMS: { key: TabKey; label: string }[] = [{ key: "basic", label: "基本" }, { key: "guard", label: "守护与探测" }, { key: "traffic", label: "流量" }, { key: "billing", label: "计费" }]
const TAB_BY_FIELD: Partial<Record<keyof Node, TabKey>> = {
  watch_targets: "guard", probe_extra: "guard", traffic_mode: "traffic", traffic_limit: "traffic", traffic_base: "traffic",
  traffic_reset_day: "traffic", traffic_reset_time: "traffic", billing_timezone: "traffic", price: "billing", currency: "billing", billing_cycle: "billing", expires_at: "billing",
}

const fxDisplay = new Intl.DisplayNames(["zh-CN"], { type: "currency" })
const currencyNote = (iso: string) => { try { const s = fxDisplay.of(iso); return s === iso ? "未知代码，照原样显示" : s } catch { return undefined } }

function useDialogSave() {
  const [busy, setBusy] = useState(false)
  const save = async (action: () => Promise<void>, onError?: () => void) => {
    setBusy(true)
    try {
      await action()
    } catch (err) {
      onError?.()
      toast.error((err as Error).message)
    } finally {
      setBusy(false)
    }
  }
  return { busy, save }
}

function useHubZoneMeta() {
  const { s } = useSettings(true)
  if (!s) return { label: "加载中", zones: [] as string[], unresolved: [] as string[] }
  const tz = String(s.timezone || s.timezone_system || "")
  const off = utcOffset(Number(s.timezone_offset ?? 0))
  return { label: tz ? `${tz}，${off}` : off, zones: zonesOf(s), unresolved: unresolvedOf(s) }
}

const ExampleLine = ({ list }: { list: string[] }) => <p>例如：{list.map((s, i) => <span key={s}>{i > 0 && "、"}<span className="whitespace-nowrap">{s}</span></span>)}</p>

export function GroupInput({ nodes, value, onChange }: { nodes: Pick<Node, "group">[]; value: string; onChange: (value: string) => void }) {
  const counts = new Map<string, number>()
  for (const n of nodes) if (n.group) counts.set(n.group, (counts.get(n.group) ?? 0) + 1)
  return !counts.size
    ? <Input maxLength={13} value={value} onChange={(e) => onChange(e.target.value)} placeholder="未分组" />
    : <SuggestInput options={() => [...counts].map(([v, c]) => ({ value: v, note: `${c} 台` }))} empty="未分组" label="分组" value={value} onChange={onChange} maxLength={13} fresh={(s) => `新分组「${s}」，保存后生效`} />
}

export function GroupDialog({ nodes, onClose, onSaved }: { nodes: Node[]; onClose: () => void; onSaved: (id: number, group: string) => void }) {
  const [name, setName] = useState("")
  const [picked, setPicked] = useState<Set<number>>(() => new Set())
  const { busy, save } = useDialogSave()
  const clean = name.trim()
  const selected = nodes.filter((n) => picked.has(n.id))
  const ids = selected.map((n) => n.id)

  const submit = (e: React.FormEvent) => {
    e.preventDefault()
    return save(async () => {
      await batchNodes({ ids, action: "set_group", group: clean })
      toast.success(clean ? `已把 ${ids.length} 台设为「${clean}」` : `已把 ${ids.length} 台移出分组`)
      onClose()
      onSaved(selected.find((n) => n.group !== clean)?.id ?? ids[0], clean)
    })
  }

  return (
    <DialogFormShell title="设置分组" description="勾选节点，设为同一个分组。改名或解散：先筛选出这个分组、全选，再填新名字或清空。" maxWidth="sm:max-w-2xl" noValidate preventAutoFocus onClose={onClose} onSubmit={submit} submitDisabled={busy || !ids.length} submitContent={<><span className="truncate">{clean ? `设为「${clean}」` : "移出分组"}</span>{ids.length > 0 && <span className="tnum shrink-0">（{ids.length} 台）</span>}</>}>
      <Field label="分组名" hint="公开页可见，最多 13 字；留空为移出分组"><GroupInput nodes={nodes} value={name} onChange={setName} /></Field>
      <NodePicker nodes={nodes} chosen={picked} onPick={(list, on) => setPicked((prev) => { const next = new Set(prev); list.forEach((n) => (on ? next.add(n.id) : next.delete(n.id))); return next })} />
    </DialogFormShell>
  )
}

export function CreateNode({ onClose, onSaved }: { onClose: () => void; onSaved: (id: number) => void }) {
  const [name, setName] = useState("")
  const { busy, save } = useDialogSave()

  const submit = (e: React.FormEvent) => {
    e.preventDefault()
    const clean = name.trim()
    if (!clean) return void toast.error("请填写节点名称")
    return save(async () => {
      const r = await api<{ id: number }>("/nodes", { method: "POST", body: JSON.stringify({ name: clean }) })
      toast.success("节点已添加")
      onClose()
      onSaved(r.id)
    })
  }

  return (
    <DialogFormShell title="添加节点" onClose={onClose} onSubmit={submit} submitLabel="添加" submitDisabled={busy}>
      <TextField label="名称" autoFocus maxLength={64} value={name} onValue={setName} placeholder="香港 · 甲商家" />
    </DialogFormShell>
  )
}

const watchList = (raw: string) => raw.split(",").map((s) => s.trim()).filter(Boolean)

type CounterValues = Record<typeof COUNTER_FIELDS[number][0], string>

function counterSnapshot(node: Node, base: number): CounterValues {
  const unit = gbOf(base)
  return Object.fromEntries(
    COUNTER_FIELDS.map(([k]) => [k, String(Number((node[k] / unit).toFixed(3)))])
  ) as CounterValues
}

export function NodeForm({ node, nodes, onClose, onSaved }: { node: Node; nodes: Node[]; onClose: () => void; onSaved: (group?: string) => void }) {
  const [tab, setTab] = useState<TabKey>("basic")
  const baseWatch = Array.isArray(node.watch_targets) ? node.watch_targets.join(", ") : (node.watch_targets ?? "")
  const startMo = cycleMonths(node.billing_cycle)
  const [form, setForm] = useState(() => {
    const baseline = counterSnapshot(node, node.traffic_base)
    return {
      ...node, baseline, counters: baseline, watchStr: baseWatch,
      limitStr: String(node.traffic_limit / gbOf(node.traffic_base) || ""),
      dayStr: String(node.traffic_reset_day),
      timeStr: clockTime(node.traffic_reset_time ?? 0),
      priceStr: node.price > 0 ? String(node.price) : "",
      unitKind: startMo === 0 ? "once" : startMo % 12 ? "months" : "years",
      unitQty: String(startMo % 12 ? startMo : startMo / 12 || 1),
    }
  })
  const { baseline, counters, watchStr, limitStr, dayStr, timeStr, priceStr, unitKind, unitQty } = form
  const [probeExtra, setProbeExtra] = useState(node.probe_extra ?? 0)
  const [bumpCount, setBumpCount] = useState(0)
  const { busy, save } = useDialogSave()

  const unit = gbOf(form.traffic_base)
  const hubZone = useHubZoneMeta()
  const badTz = Boolean(form.billing_timezone && form.billing_timezone === node.billing_timezone && hubZone.unresolved.includes(form.billing_timezone))

  const periodMo = Number(unitQty) * (unitKind === "years" ? 12 : 1)
  const canRenew = unitKind !== "once" && Number.isInteger(periodMo) && periodMo > 0 && Boolean(form.expires_at)
  const setField = <K extends keyof typeof form>(k: K, v: typeof form[K]) => setForm((p) => ({ ...p, [k]: v }))
  const input = (key: "name" | "public_remark" | "remark" | "ipv4_pin" | "ipv6_pin" | "watchStr" |
    "limitStr" | "dayStr" | "timeStr" | "priceStr" | "currency" | "unitQty" | "expires_at") => ({
    value: form[key] ?? "",
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => setField(key, e.target.value),
  })
  const addWatch = (example: string) => {
    const list = watchList(watchStr)
    if (!list.includes(example)) setField("watchStr", [...list, example].join(", "))
  }
  const setCounter = (key: keyof CounterValues, value: string) =>
    setForm((prev) => ({ ...prev, counters: { ...prev.counters, [key]: value } }))
  const changeBase = (next: number) => {
    const baseline = counterSnapshot(node, next)
    // 只换算未编辑的计数器；保留手填文本，包括清空的输入。
    setForm((prev) => ({
      ...prev, traffic_base: next, baseline,
      counters: { ...baseline, ...changes(prev.baseline, prev.counters) },
    }))
  }
  const failTab = (t: TabKey, msg: string) => { setTab(t); toast.error(msg) }

  const submit = (e: React.FormEvent) => {
    e.preventDefault()
    const name = form.name.trim()
    if (!name) return failTab("basic", "请填写节点名称")
    const day = Number(dayStr)
    if (!Number.isInteger(day) || day < 1 || day > 31) return failTab("traffic", "每月重置日要填 1–31 之间的整数")

    const nextCycle = unitKind === "once" ? "once" : `${periodMo}m`
    const patch = changes(node, {
      name, public: form.public, remark: form.remark, public_remark: (form.public_remark ?? "").trim(),
      group: (form.group ?? "").trim(), traffic_mode: form.traffic_mode, traffic_limit: Math.round(Number(limitStr) * unit),
      traffic_base: form.traffic_base, traffic_reset_day: day, traffic_reset_time: clockSeconds(timeStr),
      billing_timezone: (form.billing_timezone ?? "").trim(), price: Math.max(0, Number(priceStr) || 0), currency: form.currency,
      billing_cycle: cycleMonths(nextCycle) === startMo ? node.billing_cycle : nextCycle, expires_at: form.expires_at || null,
      notify: Boolean(form.notify), mute_until: form.mute_until ?? 0, ipv4_pin: (form.ipv4_pin ?? "").trim(),
      ipv6_pin: (form.ipv6_pin ?? "").trim(), country_pin: (form.country_pin ?? "").trim().toUpperCase(),
    })
    const w = watchList(watchStr).join(",")
    if (w !== watchList(baseWatch).join(",")) patch.watch_targets = w
    if (probeExtra !== (node.probe_extra ?? 0)) patch.probe_extra = probeExtra

    const fix = trafficCorrection(baseline, counters, unit)
    if ([patch.traffic_limit, ...Object.values(fix)].some((v) => v !== undefined && (!Number.isSafeInteger(v) || v < 0))) {
      return failTab("traffic", "流量必须是有效的非负数，且不能超出精确计数范围")
    }

    let tabsHit: TabKey[] = []
    const put = (path: string, data: object) => api(`/nodes/${node.id}${path}`, { method: "PUT", body: JSON.stringify(data) })
    return save(async () => {
      const keys = Object.keys(patch) as (keyof Node)[]
      if (keys.length) {
        tabsHit = TAB_ITEMS.map((t) => t.key).filter((pg) => keys.some((k) => (TAB_BY_FIELD[k] ?? "basic") === pg))
        await put("", patch)
      }
      if (Object.keys(fix).length) {
        tabsHit = ["traffic"]
        await put("/traffic", fix)
      }
      toast.success("节点设置已保存")
      onClose()
      onSaved(patch.group)
    }, () => {
      if (tabsHit.length && !tabsHit.includes(tab)) setTab(tabsHit[0])
    })
  }

  const now = Math.floor(Date.now() / 1000)
  const muteLeft = (form.mute_until ?? 0) > now ? (form.mute_until ?? 0) - now : 0

  return (
    <Modal
      onClose={onClose}
      preventAutoFocus
      className="flex flex-col gap-0 overflow-hidden p-0 sm:h-[min(42rem,calc(100dvh-2rem))] sm:max-w-2xl"
    >
      <DialogHeader className="gap-3 border-b px-6 pt-6 pb-4">
        <DialogTitle className="pr-6">{nameText(node.name)}</DialogTitle>
        <div className="flex justify-center sm:justify-start"><Segments label="设置分页" options={TAB_ITEMS} value={tab} onPick={setTab} /></div>
      </DialogHeader>
      <form noValidate className="flex min-h-0 flex-1 flex-col" onSubmit={submit}>
        <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5 [scrollbar-gutter:stable]">
          {tab === "basic" && (
            <Stack>
              <Columns>
                <Field label="名称"><Input maxLength={64} {...input("name")} /></Field>
                <Field label="分组" hint="公开页可见，留空为未分组"><GroupInput nodes={nodes} value={form.group ?? ""} onChange={(v) => setField("group", v)} /></Field>
                <Field label="公开备注"><Input {...input("public_remark")} placeholder="公开页可见，最多 100 字" /></Field>
                <Field label="私有备注"><Input {...input("remark")} placeholder="仅管理员可见" /></Field>
              </Columns>
              <section className="space-y-3">
                <div className="grid gap-4 sm:grid-cols-[1fr_1fr_11rem]">
                  <Field label="IPv4"><Input {...input("ipv4_pin")} placeholder={`自动：${node.ipv4_auto || "无"}`} /></Field>
                  <Field label="IPv6"><Input {...input("ipv6_pin")} placeholder={`自动：${node.ipv6_auto || "无"}`} /></Field>
                  <Field label="国旗 / 国家地区" className="w-44 sm:w-auto" helpWidth="max-w-72" help={<><p>用于手动指定首页卡片显示的国旗与归属地区；适合广播 IP、中转机或 GeoIP 识别不准的机器。留空则按 IP 自动识别。</p><ExampleLine list={ISO_HINTS} /></>}>
                    <CountryPicker value={form.country_pin ?? ""} auto={node.country_auto} onChange={(v) => setField("country_pin", v)} />
                  </Field>
                </div>
                <p className="text-xs leading-relaxed text-muted-foreground">留空按 IP 自动识别；若服务器实际地区与 IP 识别不符，点开「国旗 / 国家地区」即可搜索中文或代码强制修改国旗。</p>
              </section>
              <Columns gap={3}>
                <OptionRow title="公开显示" hint="关闭后只在管理后台可见" toggle><Switch checked={form.public} onCheckedChange={(v) => setField("public", v)} /></OptionRow>
                <OptionRow title="离线与负载告警" hint="掉线、高负载或硬件异常时推送通知" toggle><Switch checked={Boolean(form.notify)} onCheckedChange={(v) => setField("notify", v)} /></OptionRow>
              </Columns>
              <Stack space={2} className="rounded-lg border bg-muted/30 px-3 py-2.5 text-sm">
                <div>
                  <div className="font-medium">计划维护静默窗口</div>
                  <div className="tnum text-xs text-muted-foreground">{muteLeft > 0 ? `维护静默中（剩余 ${uptime(muteLeft)}），期间抑制所有告警` : "未开启维护窗口；变更系统或重启机器前可临时静默告警"}</div>
                </div>
                <Row wrap align="stretch" gap={1.5} className="pt-1">
                  {MUTE_WINDOWS.filter(({ hours }) => hours > 0 || muteLeft > 0).map(({ hours, label }) => (
                    <Button key={hours} type="button" size="xs" variant={hours ? "outline" : "ghost"} onClick={() => setField("mute_until", hours ? Math.floor(Date.now() / 1000) + hours * 3600 : 0)}>{label}</Button>
                  ))}
                </Row>
              </Stack>
            </Stack>
          )}
          {tab === "guard" && (
            <Stack space={5}>
              <Field label="服务 / 进程 / 端口守护 (watch_targets)" hint="逗号分隔多个守护目标。Agent 每 10 秒本地巡检一次，异常或恢复时自动触发关键服务告警。">
                <Input {...input("watchStr")} spellCheck={false} className="font-mono text-xs" placeholder="systemd:nginx, proc:xray, port:443, win_svc:Spooler" />
                <Row wrap gap={1.5} className="pt-1">
                  <span className="text-[11px] text-muted-foreground">快捷添加示例：</span>
                  {WATCH_EXAMPLES.map((ex) => (
                    <button key={ex} type="button" onClick={() => addWatch(ex)} className="rounded border bg-muted/40 px-2 py-0.5 font-mono text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground">+ {ex}</button>
                  ))}
                </Row>
              </Field>
              <NodeAdvancedSecurityAndDdns node={node} probeExtra={probeExtra} setProbeExtra={setProbeExtra} onRblChanged={() => onSaved()} />
            </Stack>
          )}
          {tab === "traffic" && (
            <Stack space={6}>
              <div className="grid grid-cols-2 gap-4">
                <Field label="每月额度 (GB)"><Input type="number" {...input("limitStr")} placeholder="不限" /></Field>
                <Field label="计算方式">
                  <Choice value={form.traffic_mode} onValueChange={(v) => setField("traffic_mode", v)}>
                    {TRAFFIC_MODES.map(([v, l]) => <SelectItem key={v} value={v}>{l}</SelectItem>)}
                  </Choice>
                </Field>
                <Field label="商家计量" hint="照商家后台的算法选，本页的 GB 与这台节点的流量显示都按它换算" className="col-span-2">
                  <Segments label="商家计量" options={[{ key: "1024", label: "1 GB = 1024 MB" }, { key: "1000", label: "1 GB = 1000 MB" }]} value={form.traffic_base === 1000 ? "1000" : "1024"} onPick={(v) => changeBase(Number(v))} />
                </Field>
                <Field label="每月重置" hint="按商家时区，可精确到秒；改后本月重算" className="col-span-2 sm:col-span-1">
                  <Row>
                    <Input type="number" min={1} max={31} aria-label="重置日" className="w-16 shrink-0" {...input("dayStr")} />
                    <span className="shrink-0 text-sm text-muted-foreground">号</span>
                    <Input type="time" step={1} aria-label="重置时刻" className="min-w-0 flex-1" {...input("timeStr")} />
                  </Row>
                </Field>
                <Field label="商家时区" hint={badTz ? undefined : `hub 现为 ${hubZone.label}`} className="col-span-2 sm:col-span-1">
                  <ZoneInput zones={hubZone.zones} empty="跟随 hub" value={form.billing_timezone ?? ""} onChange={(v) => setField("billing_timezone", v)} />
                  {badTz && <p className="text-xs text-amber-600 dark:text-amber-400">hub 所在机器上找不到这个时区，现跟随 hub；装上 tzdata 即恢复</p>}
                </Field>
              </div>
              <details className="rounded-lg border bg-muted/30 px-3 py-2.5">
                <summary className="cursor-pointer text-sm font-medium">流量校正</summary>
                <p className="mt-2 text-xs leading-relaxed text-muted-foreground">按 GB 填入需要校正的值，未修改的计数器继续正常累计。</p>
                <div className="mt-3 grid grid-cols-2 gap-4">
                  {COUNTER_FIELDS.map(([k, lbl]) => <TextField
                    key={k}
                    label={`${lbl} (GB)`}
                    type="number"
                    step="0.001"
                    value={counters[k]}
                    onValue={(value) => setCounter(k, value)}
                  />)}
                </div>
              </details>
            </Stack>
          )}
          {tab === "billing" && (
            <div className="grid grid-cols-2 gap-4">
              <Field label="价格"><Input type="number" min="0" step="0.01" {...input("priceStr")} placeholder="免费" /></Field>
              <Field label="货币" hint={currencyNote(form.currency.toUpperCase())} helpWidth="max-w-72" help={<><p>填三个字母的货币代码，大小写都行。</p><ExampleLine list={FX_HINTS} /></>}>
                <Input maxLength={3} autoCapitalize="characters" spellCheck={false} className="uppercase" {...input("currency")} placeholder="USD" />
              </Field>
              <Field label="付款周期" className="col-span-2 sm:col-span-1">
                <div className="flex gap-2">
                  {unitKind !== "once" && <Input type="number" min="1" step="1" aria-label="周期长度" className="w-16 shrink-0" {...input("unitQty")} />}
                  <Choice triggerClass="min-w-0 flex-1" value={unitKind} onValueChange={(v) => setField("unitKind", v)}>
                    <SelectItem value="months">月</SelectItem><SelectItem value="years">年</SelectItem><SelectItem value="once">一次性</SelectItem>
                  </Choice>
                </div>
              </Field>
              <Field label="到期时间" hint="按商家时区跨日" className="col-span-2 sm:col-span-1" action={canRenew && <Button type="button" variant="outline" size="xs" className="-my-1" title="提前续费后点这里，到期时间往后加一个付款周期，保存后生效" onClick={() => { setField("expires_at", addMonths(form.expires_at!, periodMo)); setBumpCount((n) => n + 1) }}>续期</Button>}>
                <div className="relative">
                  <Input type="date" {...input("expires_at")} />
                  {bumpCount > 0 && <span key={bumpCount} aria-hidden className="pointer-events-none absolute -top-4 left-1/2 -translate-x-1/2 text-sm font-semibold text-primary animate-[renewed_900ms_ease-out_forwards] motion-reduce:hidden">+1</span>}
                </div>
              </Field>
            </div>
          )}
        </div>
        <DialogFooter className="border-t px-6 py-4">
          <Button type="button" variant="ghost" onClick={onClose}>取消</Button>
          <Button type="submit" disabled={busy}>保存</Button>
        </DialogFooter>
      </form>
    </Modal>
  )
}
