import { useMemo, useState } from "react"
import { Pencil } from "lucide-react"
import { Field, OptionRow, Segments, TextField } from "@/components/FieldKit"
import { CountryBadge } from "@/components/RegionFlag"
import { nameText, NodePicker, ProbePicker, ScopeFields, useNodeScope } from "@/components/ScopePickers"
import {
  Badge,
  Button,
  Card,
  Cluster,
  Split,
  Stack,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui"
import { api, jsonInit, type Node, type PingKind, type PingTask } from "@/lib/controlClient"
import { editProbe, HTTP_STATUS, INTERVAL_SECONDS, prepareProbe, regionChoices } from "@/lib/probeDraft"
import { useAssignment } from "@/lib/useAssignment"
import { useFormSave } from "@/lib/useDialogSave"
import { DialogFormShell } from "@/pages/fleet/fleetUi"

export interface HttpProbePreset { label: string; name: string; url: string; expectCode: number; chain: string }

export const HTTP_PROBE_PRESETS: readonly HttpProbePreset[] = [
  { label: "Cloudflare 204（通用直出）", name: "Cloudflare 响应", url: "https://cp.cloudflare.com/generate_204", expectCode: 204, chain: "通用连通探测 (cp.cloudflare.com/generate_204)，不触发 Google/AI 分流" },
  { label: "OpenAI API (401)", name: "OpenAI 响应", url: "https://api.openai.com/v1/models", expectCode: 401, chain: "节点直连 OpenAI API (/v1/models)，校验 401 非区域封锁" },
  { label: "Google 204", name: "Google 响应", url: "https://www.gstatic.com/generate_204", expectCode: 204, chain: "Google 连通探测 (gstatic.com/generate_204)" },
  { label: "Claude API (401)", name: "Claude 响应", url: "https://api.anthropic.com/v1/messages", expectCode: 401, chain: "Anthropic Claude API 连通探测 (/v1/messages)，校验 401" },
  { label: "GitHub API", name: "GitHub 响应", url: "https://api.github.com", expectCode: 200, chain: "GitHub API 连通探测 (api.github.com)" },
  { label: "YouTube 204", name: "YouTube 响应", url: "https://www.youtube.com/generate_204", expectCode: 204, chain: "YouTube 连通探测 (youtube.com/generate_204)" },
  { label: "Apple 200", name: "Apple 响应", url: "https://captive.apple.com/hotspot-detect.html", expectCode: 200, chain: "Apple 连通探测 (captive.apple.com)" },
]

const NET_PRESETS = [
  { label: "Cloudflare 1.1.1.1", name: "Cloudflare DNS", tcp: "1.1.1.1:443", icmp: "1.1.1.1" },
  { label: "Google 8.8.8.8", name: "Google DNS", tcp: "8.8.8.8:443", icmp: "8.8.8.8" },
  { label: "阿里 DNS 223.5.5.5", name: "阿里公共 DNS", tcp: "223.5.5.5:443", icmp: "223.5.5.5" },
  { label: "腾讯 DNSPod 119.29.29.29", name: "腾讯公共 DNS", tcp: "119.29.29.29:53", icmp: "119.29.29.29" },
] as const

const PROTOCOL_MODES: { key: PingKind; label: string }[] = [
  { key: "tcp", label: "TCP 端口" }, { key: "icmp", label: "ICMP Ping" }, { key: "http", label: "HTTP(S) 服务与证书" },
]

const chipCls = (on: boolean) =>
  `rounded-md border px-2 py-1 text-[11px] transition-colors disabled:pointer-events-none disabled:opacity-50 ${
    on ? "border-primary bg-primary/10 font-medium text-primary" : "border-border bg-muted/35 text-muted-foreground hover:bg-muted hover:text-foreground"
  }`

export const JitterBadge = ({ ms }: { ms: number }) => (
  <Badge variant="outline" title="近期往返延迟抖动 (RFC 3550 Jitter)" className={`tnum font-normal ${ms >= 30 ? "border-near/40 bg-near/10 text-near" : "text-muted-foreground"}`}>±{Math.round(ms)}ms</Badge>
)

export const CertDaysBadge = ({ days }: { days: number }) => (
  <Badge variant="outline" className={`tnum font-normal ${days < 7 ? "border-over/40 bg-over/10 text-over" : days < 14 ? "border-near/40 bg-near/10 text-near" : "border-border text-muted-foreground"}`}>
    {days < 0 ? `🔒 已过期 ${Math.abs(days)} 天` : `🔒 剩余 ${days} 天`}
  </Badge>
)

export const StatusBadge = ({ code, expectCode = 0 }: { code: number; expectCode?: number }) => {
  const pass = expectCode > 0 ? code === expectCode : code >= 200 && code < 400
  return <Badge variant="outline" className={`tnum font-normal ${pass ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400" : "border-over/40 bg-over/10 text-over"}`}>HTTP {code}</Badge>
}

export function PingForm({ task, nodes, onClose, onSaved }: { task: Partial<PingTask>; nodes: Node[]; onClose: () => void; onSaved: () => void }) {
  const [draft, setDraft] = useState(() => editProbe(task))
  const { kind } = draft
  const selection = useAssignment(nodes, () => task.nodes ?? [], Boolean(task.auto_join))
  const { ids: selectedIds, chosen } = selection
  const { domesticIds, overseasIds, unknownCount } = useMemo(() => regionChoices(nodes), [nodes])
  const samePick = (ids: number[]) => ids.length === selectedIds.length && ids.every((id) => chosen.has(id))
  const update = (fields: Partial<typeof draft>) => setDraft((current) => ({ ...current, ...fields }))

  const field = (
    key: "name" | "target" | "interval" | "code" | "expect_keyword" | "chain",
    props: Omit<React.ComponentProps<typeof TextField>, "value" | "onValue">,
  ) => <TextField {...props} value={draft[key]} onValue={(value) => update({ [key]: value })} />

  const [busy, handleSave] = useFormSave(onClose, (commit) => {
    const result = prepareProbe(draft, selection)
    if (!result.body) return result.error
    return commit(
      () => api("/ping-tasks", jsonInit("POST", result.body)),
      "已保存，正在向节点下发",
      () => onSaved(),
    )
  })

  return (
    <DialogFormShell title={task.id ? "编辑探测任务" : "添加探测任务"} maxWidth="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-2xl" noValidate preventAutoFocus onClose={onClose} onSubmit={handleSave} submitLabel="保存" submitDisabled={busy}>
      <Stack space={5}>
        <Field label="探测协议"><Segments label="探测协议类型" value={kind} onPick={(kind) => update({ kind })} options={PROTOCOL_MODES} /></Field>
        <section className="grid grid-cols-[1fr_6.5rem] gap-4 sm:grid-cols-[1fr_1.5fr_6.5rem]">
          {field("name", {
            label: "名称",
            fieldClassName: "col-span-full sm:col-span-1",
            autoFocus: !task.id,
            maxLength: 64,
            placeholder: kind === "http" ? "主站 HTTPS" : kind === "icmp" ? "骨干网网关" : "上海电信",
          })}
          {field("target", {
            label: kind === "http" ? "请求 URL" : kind === "icmp" ? "目标主机 (IP / 域名)" : "目标地址",
            hint: kind === "http" ? "输入 https:// 或 http:// 地址；HTTPS 自动检测 SSL 证书有效期" : kind === "icmp" ? "填纯 IP 或域名（若含 :port 保存时自动剥离端口），测量真实 ICMP 往返与抖动" : "host:port，各节点独立发起 TCP 握手测速",
            placeholder: kind === "http" ? "https://cp.cloudflare.com/generate_204" : kind === "icmp" ? "1.1.1.1" : "1.1.1.1:443",
            maxLength: 260,
            spellCheck: false,
          })}
          {field("interval", {
            label: "间隔（秒）",
            hint: `${INTERVAL_SECONDS.min}–${INTERVAL_SECONDS.max}`,
            type: "number",
            className: "tnum",
            ...INTERVAL_SECONDS,
          })}
        </section>

        <Stack space={1.5}>
          <div className="text-[11px] font-medium text-muted-foreground">常见探测地址一键填入（也可在上方输入框自由自定义）：</div>
          <Cluster align="stretch" gap={1.5}>
            {(kind === "http" ? HTTP_PROBE_PRESETS : NET_PRESETS).map((preset) => {
              const target = "url" in preset ? preset.url : kind === "icmp" ? preset.icmp : preset.tcp
              const apply = () => update({
                target,
                name: draft.name.trim() ? draft.name : preset.name,
                ...("url" in preset && {
                  chain: draft.chain.trim() ? draft.chain : preset.chain,
                  code: String(preset.expectCode),
                }),
              })
              return (
                <button key={"url" in preset ? preset.url : preset.tcp} type="button" onClick={apply} className={chipCls(draft.target.trim() === target)}>
                  {preset.label}
                </button>
              )
            })}
          </Cluster>
        </Stack>

        {kind === "http" && (
          <section className="grid gap-4 rounded-xl border bg-muted/25 p-4 sm:grid-cols-2">
            {field("code", {
              label: "期望状态码",
              hint: "留空或填 0 表示 2xx / 3xx（200–399）均正常；填具体码（如 200）精确匹配",
              type: "number",
              min: 0,
              max: HTTP_STATUS.max,
              className: "tnum bg-background",
              placeholder: "0（2xx / 3xx 均通过）",
            })}
            {field("expect_keyword", {
              label: "响应关键词断言",
              hint: "非空时要求响应体前 16 KiB 包含此子串，不匹配则判定探测失败",
              maxLength: 128,
              spellCheck: false,
              className: "bg-background",
              placeholder: "可选，例如 ok 或 healthy",
            })}
          </section>
        )}

        {field("chain", {
          label: "链路说明（可选）",
          hint: "可选，用于首页卡片悬停说明与详情页 Ping 顶部链路注解",
          maxLength: 200,
          placeholder: "OVH → PROWEE → ATT5 → OpenAI API",
        })}

        <section className="space-y-3 border-t pt-4">
          <Split align="baseline"><h3 className="text-sm font-medium">运行节点</h3><span className="tnum text-xs text-muted-foreground">已选 {selectedIds.length} / {nodes.length}</span></Split>
          <Stack space={1.5}>
            <Cluster gap={1.5}>
              <span className="text-[11px] font-medium text-muted-foreground">按区域快选：</span>
              <button type="button" disabled={!overseasIds.length} title="排除中国大陆 / 香港 / 澳门及尚未识别地区的节点" onClick={() => selection.select(overseasIds)} className={chipCls(overseasIds.length > 0 && samePick(overseasIds))}>仅海外节点 ({overseasIds.length})</button>
              <button type="button" disabled={!domesticIds.length} onClick={() => selection.select(domesticIds)} className={chipCls(domesticIds.length > 0 && samePick(domesticIds))}>仅国内/港澳 ({domesticIds.length})</button>
              <button type="button" disabled={!nodes.length} onClick={() => selection.select(nodes.map((n) => n.id))} className={chipCls(nodes.length > 0 && selectedIds.length === nodes.length)}>全选</button>
              <button type="button" disabled={!selectedIds.length} onClick={() => selection.select([])} className={chipCls(false)}>清空</button>
            </Cluster>
            {unknownCount > 0 && <p className="text-[11px] text-near">另有 {unknownCount} 台尚未识别地区的节点未自动勾选，请手动确认</p>}
            <p className="text-[11px] text-muted-foreground">未勾选探测的节点在前台卡片将自动显示主题中配置的占位微条（如「OpenAI 响应 · 关闭」），可在「外观 → 主题设置」自定义文案与颜色。</p>
          </Stack>
          <NodePicker nodes={nodes} chosen={chosen} onPick={selection.toggle} />
          <OptionRow title="新节点自动加入" hint="以后添加的节点自动运行此探测任务" toggle><Switch checked={draft.auto_join} onCheckedChange={(auto_join) => update({ auto_join })} /></OptionRow>
          <OptionRow title="置顶到首页卡片" hint="开启后，在对应节点首页卡片底部直接展示该任务的近期响应微柱（如 OpenAI 响应、三网主线路）" toggle><Switch checked={draft.card_pin} onCheckedChange={(card_pin) => update({ card_pin })} /></OptionRow>
        </section>
      </Stack>
    </DialogFormShell>
  )
}

function NodeProbesDialog({ node, tasks, onClose, onSaved }: { node: Node; tasks: PingTask[]; onClose: () => void; onSaved: () => void }) {
  const { base, ids, chosen, toggle } = useAssignment(tasks, () =>
    tasks.filter((task) => task.nodes.includes(node.id)).map((task) => task.id),
  )

  const [busy, handleSave] = useFormSave(onClose, (commit) => commit(
    () => api(`/nodes/${node.id}/ping-tasks`, jsonInit("PUT", { tasks: ids, base })),
    "已保存，正在下发",
    () => onSaved(),
  ))

  return (
    <DialogFormShell title={`「${nameText(node.name)}」的探测任务`} maxWidth="sm:max-w-xl" noValidate preventAutoFocus onClose={onClose} onSubmit={handleSave} submitLabel="保存" submitDisabled={busy}>
      <section className="min-w-0 space-y-3">
        <Split align="baseline"><h3 className="text-sm font-medium">运行的监控</h3><span className="tnum text-xs text-muted-foreground">已选 {ids.length} / {tasks.length}</span></Split>
        <ProbePicker tasks={tasks} chosen={chosen} onPick={toggle} />
      </section>
    </DialogFormShell>
  )
}

const TABLE_COLUMNS = {
  node: [["节点", "w-[32%]"], ["探测任务", undefined]],
  task: [
    ["名称", "w-[19%]"], ["协议 / 目标", "w-[29%]"], ["状态 / 抖动 / 证书", "w-[22%]"],
    ["间隔", "w-[9%]"], ["运行节点", "w-[13%]"],
  ],
} as const

export function ProbeTable({ view, isAdmin, empty, children }: {
  view: keyof typeof TABLE_COLUMNS
  isAdmin: boolean
  empty: string | false
  children: React.ReactNode
}) {
  const columns = TABLE_COLUMNS[view]
  const actions = view === "node" ? "w-13 text-right" : "text-right"
  return (
    <Card variant="table">
      <Table>
        <TableHeader>
          <TableRow>
            {columns.map(([label, width]) => <TableHead key={label} className={width}>{label}</TableHead>)}
            {isAdmin && <TableHead className={actions}>操作</TableHead>}
          </TableRow>
        </TableHeader>
        <TableBody>
          {children}
          {empty && (
            <TableRow>
              <TableCell colSpan={columns.length + Number(isAdmin)} className="py-10 text-center text-sm text-muted-foreground">
                {empty}
              </TableCell>
            </TableRow>
          )}
        </TableBody>
      </Table>
    </Card>
  )
}

export function PingByNode({ nodes, tasks, isAdmin, reload }: { nodes: Node[]; tasks: PingTask[]; isAdmin: boolean; reload: () => void }) {
  const [activeNode, setActiveNode] = useState<Node | null>(null)
  const scope = useNodeScope(nodes)
  const filtered = scope.visible
  const byNode = useMemo(() => {
    const index = new Map<number, string[]>()
    for (const task of tasks) {
      for (const id of task.nodes) {
        const names = index.get(id)
        if (names) names.push(task.name)
        else index.set(id, [task.name])
      }
    }
    return index
  }, [tasks])

  return (
    <>
      <div className="flex gap-2">
        <ScopeFields scope={scope} className="min-w-0 flex-1 sm:w-64 sm:flex-none" />
      </div>
      <ProbeTable view="node" isAdmin={isAdmin} empty={!filtered.length && (nodes.length ? "没有匹配的节点" : "还没有节点")}>
        {filtered.map((node) => {
          const assigned = byNode.get(node.id) ?? [], labelList = assigned.join("、")
          return (
            <TableRow key={node.id}>
              <TableCell className="whitespace-normal">
                <div className="font-medium text-balance break-keep">{nameText(node.name)}{node.country && "\u2007"}{node.country && <CountryBadge code={node.country} pinned={Boolean(node.country_pin)} />}</div>
                {node.group && <div className="text-xs text-balance text-muted-foreground">{node.group}</div>}
              </TableCell>
              <TableCell className="max-w-0 text-sm">
                {assigned.length ? <div className="truncate" title={labelList}><span className="tnum">{assigned.length} 个</span><span className="text-muted-foreground"> · {labelList}</span></div> : <span className="text-muted-foreground">未配置</span>}
              </TableCell>
              {isAdmin && <TableCell className="text-right"><Button variant="ghost" size="icon" onClick={() => setActiveNode(node)} title="选择监控" aria-label="选择监控"><Pencil /></Button></TableCell>}
            </TableRow>
          )
        })}
      </ProbeTable>
      {isAdmin && activeNode && <NodeProbesDialog node={activeNode} tasks={tasks} onClose={() => setActiveNode(null)} onSaved={reload} />}
    </>
  )
}
