import { useEffect, useMemo, useRef, useState } from "react"
import { Pencil } from "lucide-react"
import { toast } from "sonner"
import { Field, OptionRow, Segments, TextField } from "@/components/common"
import { CountryBadge } from "@/components/Flag"
import { GroupFilter, nameText, NodePicker, NodeSearch, ProbePicker, searchNodes, useGroupFilter } from "@/components/pickers"
import {
  Badge,
  Button,
  Card,
  Row,
  Stack,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui"
import { api, inGroup, isDomesticOrHkNode, type Node, type PingKind, type PingTask } from "@/lib/api"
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

function stripHostPort(raw: string): string {
  const txt = raw.trim()
  if (txt.startsWith("[")) { const end = txt.indexOf("]"); return end > 1 ? txt.slice(1, end) : txt }
  const idx = txt.indexOf(":")
  return idx > 0 && idx === txt.lastIndexOf(":") && /^\d+$/.test(txt.slice(idx + 1)) ? txt.slice(0, idx) : txt
}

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
  const [draft, setDraft] = useState(task)
  const kind: PingKind = draft.kind === "http" ? "http" : draft.kind === "icmp" ? "icmp" : "tcp"
  const [intervalStr, setIntervalStr] = useState(String(task.interval ?? 60))
  const [codeStr, setCodeStr] = useState(task.expect_code ? String(task.expect_code) : "")
  const [busy, setBusy] = useState(false)
  const baseNodesRef = useRef(task.nodes ?? []), knownIdsRef = useRef(new Set(nodes.map((n) => n.id)))

  useEffect(() => {
    const added = nodes.filter((n) => !knownIdsRef.current.has(n.id)).map((n) => n.id)
    for (const id of added) knownIdsRef.current.add(id)
    if (!task.auto_join || !added.length) return
    baseNodesRef.current = [...baseNodesRef.current, ...added]
    setDraft((prev) => ({ ...prev, nodes: [...(prev.nodes ?? []), ...added] }))
  }, [nodes, task.auto_join])

  const selectedSet = new Set(draft.nodes)
  const selectedIds = nodes.filter((n) => selectedSet.has(n.id)).map((n) => n.id)
  const hasRegion = (n: Pick<Node, "country" | "country_pin">) => Boolean(n.country_pin?.trim() || n.country?.trim())
  const overseasIds = useMemo(() => nodes.filter((n) => hasRegion(n) && !isDomesticOrHkNode(n)).map((n) => n.id), [nodes])
  const domesticIds = useMemo(() => nodes.filter((n) => isDomesticOrHkNode(n)).map((n) => n.id), [nodes])
  const unknownCount = useMemo(() => nodes.filter((n) => !hasRegion(n)).length, [nodes])
  const samePick = (ids: number[]) => ids.length === selectedIds.length && ids.every((id) => selectedSet.has(id))

  const toggleGroup = (subset: Node[], on: boolean) => setDraft((prev) => {
    const next = new Set(prev.nodes)
    for (const item of subset) { if (on) next.add(item.id); else next.delete(item.id) }
    return { ...prev, nodes: [...next] }
  })

  async function handleSave(e: React.FormEvent) {
    e.preventDefault()
    const title = draft.name?.trim() ?? "", rawTarget = draft.target?.trim() ?? ""
    const target = kind === "icmp" ? stripHostPort(rawTarget) : rawTarget
    if (!title || !target) return void toast.error("请填写名称和探测目标")
    if (kind === "http" && !/^https?:\/\/.+/i.test(target)) return void toast.error("HTTP / HTTPS 监控目标须以 https:// 或 http:// 开头")
    const iv = Number(intervalStr)
    if (!Number.isInteger(iv) || iv < 5 || iv > 3600) return void toast.error("探测间隔要填 5–3600 之间的整数秒")
    const expectedCode = codeStr.trim() === "" ? 0 : Number(codeStr.trim())
    if (kind === "http" && (!Number.isInteger(expectedCode) || (expectedCode !== 0 && (expectedCode < 100 || expectedCode > 599)))) {
      return void toast.error("期望状态码请填 0（或留空）表示 2xx/3xx，或 100–599 之间的 HTTP 状态码")
    }
    setBusy(true)
    try {
      await api("/ping-tasks", {
        method: "POST",
        body: JSON.stringify({
          ...(task.id ? { id: task.id, base: baseNodesRef.current } : {}),
          name: title, target, interval: iv, kind,
          expect_code: kind === "http" ? expectedCode : 0, expect_keyword: kind === "http" ? (draft.expect_keyword ?? "") : "",
          nodes: selectedIds, auto_join: Boolean(draft.auto_join), card_pin: Boolean(draft.card_pin), chain: (draft.chain ?? "").trim(),
        }),
      })
      toast.success("已保存，正在向节点下发"); onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <DialogFormShell title={task.id ? "编辑探测任务" : "添加探测任务"} maxWidth="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-2xl" noValidate preventAutoFocus onClose={onClose} onSubmit={handleSave} submitLabel="保存" submitDisabled={busy}>
      <Stack space={5}>
        <Field label="探测协议"><Segments label="探测协议类型" value={kind} onPick={(next) => setDraft((prev) => ({ ...prev, kind: next }))} options={PROTOCOL_MODES} /></Field>
        <section className="grid grid-cols-[1fr_6.5rem] gap-4 sm:grid-cols-[1fr_1.5fr_6.5rem]">
          <TextField
            label="名称"
            fieldClassName="col-span-full sm:col-span-1"
            autoFocus={!task.id}
            maxLength={64}
            value={draft.name ?? ""}
            onValue={(value) => setDraft({ ...draft, name: value })}
            placeholder={kind === "http" ? "主站 HTTPS" : kind === "icmp" ? "骨干网网关" : "上海电信"}
          />
          <TextField
            label={kind === "http" ? "请求 URL" : kind === "icmp" ? "目标主机 (IP / 域名)" : "目标地址"}
            hint={kind === "http" ? "输入 https:// 或 http:// 地址；HTTPS 自动检测 SSL 证书有效期" : kind === "icmp" ? "填纯 IP 或域名（若含 :port 保存时自动剥离端口），测量真实 ICMP 往返与抖动" : "host:port，各节点独立发起 TCP 握手测速"}
            maxLength={260}
            spellCheck={false}
            value={draft.target ?? ""}
            onValue={(value) => setDraft({ ...draft, target: value })}
            placeholder={kind === "http" ? "https://cp.cloudflare.com/generate_204" : kind === "icmp" ? "1.1.1.1" : "1.1.1.1:443"}
          />
          <TextField
            label="间隔（秒）"
            hint="5–3600"
            type="number"
            min="5"
            max="3600"
            className="tnum"
            value={intervalStr}
            onValue={setIntervalStr}
          />
        </section>

        <Stack space={1.5}>
          <div className="text-[11px] font-medium text-muted-foreground">常见探测地址一键填入（也可在上方输入框自由自定义）：</div>
          <Row wrap align="stretch" gap={1.5}>
            {kind === "http" ? HTTP_PROBE_PRESETS.map((p) => (
              <button key={p.url} type="button" onClick={() => { setDraft((prev) => ({ ...prev, target: p.url, name: prev.name?.trim() ? prev.name : p.name, chain: prev.chain?.trim() ? prev.chain : p.chain })); setCodeStr(String(p.expectCode)) }}
                className={chipCls((draft.target ?? "").trim() === p.url)}>{p.label}</button>
            )) : NET_PRESETS.map((p) => {
              const dest = kind === "icmp" ? p.icmp : p.tcp
              return <button key={p.tcp} type="button" onClick={() => setDraft((prev) => ({ ...prev, target: dest, name: prev.name?.trim() ? prev.name : p.name }))} className={chipCls((draft.target ?? "").trim() === dest)}>{p.label}</button>
            })}
          </Row>
        </Stack>

        {kind === "http" && (
          <section className="grid gap-4 rounded-xl border bg-muted/25 p-4 sm:grid-cols-2">
            <TextField
              label="期望状态码"
              hint="留空或填 0 表示 2xx / 3xx（200–399）均正常；填具体码（如 200）精确匹配"
              type="number"
              min="0"
              max="599"
              className="tnum bg-background"
              value={codeStr}
              onValue={setCodeStr}
              placeholder="0（2xx / 3xx 均通过）"
            />
            <TextField
              label="响应关键词断言"
              hint="非空时要求响应体前 16 KiB 包含此子串，不匹配则判定探测失败"
              maxLength={128}
              spellCheck={false}
              className="bg-background"
              value={draft.expect_keyword ?? ""}
              onValue={(value) => setDraft({ ...draft, expect_keyword: value })}
              placeholder="可选，例如 ok 或 healthy"
            />
          </section>
        )}

        <TextField
          label="链路说明（可选）"
          hint="可选，用于首页卡片悬停说明与详情页 Ping 顶部链路注解"
          maxLength={200}
          value={draft.chain ?? ""}
          onValue={(value) => setDraft({ ...draft, chain: value })}
          placeholder="OVH → PROWEE → ATT5 → OpenAI API"
        />

        <section className="space-y-3 border-t pt-4">
          <Row split align="baseline"><h3 className="text-sm font-medium">运行节点</h3><span className="tnum text-xs text-muted-foreground">已选 {selectedIds.length} / {nodes.length}</span></Row>
          <Stack space={1.5}>
            <Row wrap gap={1.5}>
              <span className="text-[11px] font-medium text-muted-foreground">按区域快选：</span>
              <button type="button" disabled={!overseasIds.length} title="排除中国大陆 / 香港 / 澳门及尚未识别地区的节点" onClick={() => setDraft((p) => ({ ...p, nodes: overseasIds }))} className={chipCls(overseasIds.length > 0 && samePick(overseasIds))}>仅海外节点 ({overseasIds.length})</button>
              <button type="button" disabled={!domesticIds.length} onClick={() => setDraft((p) => ({ ...p, nodes: domesticIds }))} className={chipCls(domesticIds.length > 0 && samePick(domesticIds))}>仅国内/港澳 ({domesticIds.length})</button>
              <button type="button" disabled={!nodes.length} onClick={() => setDraft((p) => ({ ...p, nodes: nodes.map((n) => n.id) }))} className={chipCls(nodes.length > 0 && selectedIds.length === nodes.length)}>全选</button>
              <button type="button" disabled={!selectedIds.length} onClick={() => setDraft((p) => ({ ...p, nodes: [] }))} className={chipCls(false)}>清空</button>
            </Row>
            {unknownCount > 0 && <p className="text-[11px] text-near">另有 {unknownCount} 台尚未识别地区的节点未自动勾选，请手动确认</p>}
            <p className="text-[11px] text-muted-foreground">未勾选探测的节点在前台卡片将自动显示主题中配置的占位微条（如「OpenAI 响应 · 关闭」），可在「外观 → 主题设置」自定义文案与颜色。</p>
          </Stack>
          <NodePicker nodes={nodes} chosen={selectedSet} onPick={toggleGroup} />
          <OptionRow title="新节点自动加入" hint="以后添加的节点自动运行此探测任务" toggle><Switch checked={Boolean(draft.auto_join)} onCheckedChange={(v) => setDraft({ ...draft, auto_join: v })} /></OptionRow>
          <OptionRow title="置顶到首页卡片" hint="开启后，在对应节点首页卡片底部直接展示该任务的近期响应微柱（如 OpenAI 响应、三网主线路）" toggle><Switch checked={Boolean(draft.card_pin)} onCheckedChange={(v) => setDraft({ ...draft, card_pin: v })} /></OptionRow>
        </section>
      </Stack>
    </DialogFormShell>
  )
}

function NodeProbesDialog({ node, tasks, onClose, onSaved }: { node: Node; tasks: PingTask[]; onClose: () => void; onSaved: () => void }) {
  const [initialIds] = useState(() => tasks.filter((t) => t.nodes.includes(node.id)).map((t) => t.id))
  const [pickedSet, setPickedSet] = useState(() => new Set(initialIds))
  const [busy, setBusy] = useState(false)
  const selectedIds = tasks.filter((t) => pickedSet.has(t.id)).map((t) => t.id)

  const toggleTasks = (subset: PingTask[], on: boolean) => setPickedSet((prev) => {
    const next = new Set(prev)
    for (const item of subset) { if (on) next.add(item.id); else next.delete(item.id) }
    return next
  })

  async function handleSave(e: React.FormEvent) {
    e.preventDefault(); setBusy(true)
    try {
      await api(`/nodes/${node.id}/ping-tasks`, { method: "PUT", body: JSON.stringify({ tasks: selectedIds, base: initialIds }) })
      toast.success("已保存，正在下发"); onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <DialogFormShell title={`「${nameText(node.name)}」的探测任务`} maxWidth="sm:max-w-xl" noValidate preventAutoFocus onClose={onClose} onSubmit={handleSave} submitLabel="保存" submitDisabled={busy}>
      <section className="min-w-0 space-y-3">
        <Row split align="baseline"><h3 className="text-sm font-medium">运行的监控</h3><span className="tnum text-xs text-muted-foreground">已选 {selectedIds.length} / {tasks.length}</span></Row>
        <ProbePicker tasks={tasks} chosen={pickedSet} onPick={toggleTasks} />
      </section>
    </DialogFormShell>
  )
}

export function PingByNode({ nodes, tasks, isAdmin, reload }: { nodes: Node[]; tasks: PingTask[]; isAdmin: boolean; reload: () => void }) {
  const [keyword, setKeyword] = useState(""), [group, setGroup] = useGroupFilter(nodes), [activeNode, setActiveNode] = useState<Node | null>(null)
  const filtered = inGroup(searchNodes(nodes, keyword), group)
  const byNode = new Map<number, PingTask[]>(nodes.map((n) => [n.id, []]))
  for (const task of tasks) for (const nid of task.nodes) byNode.get(nid)?.push(task)

  return (
    <>
      <div className="flex gap-2">
        <NodeSearch className="min-w-0 flex-1 sm:w-64 sm:flex-none" value={keyword} onChange={setKeyword} />
        <GroupFilter nodes={nodes} value={group} onChange={setGroup} className="w-32" />
      </div>
      <Card variant="table">
        <Table>
          <TableHeader><TableRow><TableHead className="w-[32%]">节点</TableHead><TableHead>探测任务</TableHead>{isAdmin && <TableHead className="w-13 text-right">操作</TableHead>}</TableRow></TableHeader>
          <TableBody>
            {filtered.map((node) => {
              const assigned = byNode.get(node.id) ?? [], labelList = assigned.map((t) => t.name).join("、")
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
            {!filtered.length && <TableRow><TableCell colSpan={isAdmin ? 3 : 2} className="py-10 text-center text-sm text-muted-foreground">{nodes.length ? "没有匹配的节点" : "还没有节点"}</TableCell></TableRow>}
          </TableBody>
        </Table>
      </Card>
      {isAdmin && activeNode && <NodeProbesDialog node={activeNode} tasks={tasks} onClose={() => setActiveNode(null)} onSaved={reload} />}
    </>
  )
}
