import { useEffect, useMemo, useState } from "react"
import { ArrowDownUp, RefreshCw, RotateCcw, Terminal } from "lucide-react"
import { toast } from "sonner"
import { Field, Segments, TEXTAREA, TextField } from "@/components/FieldKit"
import { nameText } from "@/components/ScopePickers"
import {
  Badge,
  Button,
  Choice,
  Cluster,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Modal,
  Row,
  SelectItem,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Toolbar,
} from "@/components/ui"
import { api, type Node, type OpsExecResponse, type OpsPort, type OpsProcess } from "@/lib/controlClient"
import { verifyOpsEnvelope, type OpsAction, type OpsIdentity, type SignedOpsEnvelope } from "@/lib/ed25519"
import { bytes } from "@/lib/displayUnits"
import { StatusPill } from "./fleet/fleetUi"
import { runRollout, type UpgradeJob, type UpgradeStatus } from "@/lib/rollout"

type ActionTab = "inspect" | "restart" | "upgrade"
type SortCol = "cpu" | "mem" | "pid" | "name"
type ServiceKind = "docker" | "systemd" | "win_svc"

const UNIT_RE = /^[A-Za-z0-9._@-]+$/
const PROC_COLS: readonly [SortCol, string, string][] = [["pid", "PID", "w-20"], ["name", "进程名", ""], ["cpu", "CPU %", "w-28 text-right"], ["mem", "物理内存", "w-32 text-right"]]
const cleanVer = (s: string) => s.trim().replace(/^v/i, "")

export function OpsModal({ node, onClose }: { node: Node; onClose: () => void }) {
  const [identity, setIdentity] = useState<OpsIdentity | null>(null), [envelopeText, setEnvelopeText] = useState(""), [idError, setIdError] = useState("")
  const [tab, setTab] = useState<ActionTab>("inspect"), [busy, setBusy] = useState(false), [errMsg, setErrMsg] = useState(""), [okMsg, setOkMsg] = useState("")
  const [procs, setProcs] = useState<OpsProcess[] | null>(null), [ports, setPorts] = useState<OpsPort[] | null>(null)
  const [sortBy, setSortBy] = useState<SortCol>("cpu"), [portQuery, setPortQuery] = useState("")
  const [svcKind, setSvcKind] = useState<ServiceKind>(/windows/i.test(node.os) ? "win_svc" : "systemd")
  const [svcName, setSvcName] = useState(""), [targetVer, setTargetVer] = useState("")

  useEffect(() => {
    let alive = true
    if (node.online) void api<OpsIdentity>(`/nodes/${node.id}/ops`).then((res) => { if (alive) setIdentity(res) }).catch((err: Error) => { if (alive) setIdError(err.message) })
    return () => { alive = false }
  }, [node.id, node.online])

  const discoveredUnits = useMemo(() => [
    ...(node.metrics?.containers ?? []).filter((c) => UNIT_RE.test(c.name)).map((c) => ({ kind: "docker" as ServiceKind, name: c.name, label: `docker:${c.name}` })),
    ...(node.metrics?.services ?? []).filter((s) => (s.kind === "systemd" || s.kind === "win_svc") && UNIT_RE.test(s.name)).map((s) => ({ kind: s.kind as ServiceKind, name: s.name, label: `${s.kind}:${s.name}` })),
  ], [node.metrics?.containers, node.metrics?.services])

  const orderedProcs = useMemo(() => !procs ? [] : [...procs].sort((a, b) =>
    sortBy === "cpu" ? b.cpu - a.cpu || b.mem - a.mem : sortBy === "mem" ? b.mem - a.mem || b.cpu - a.cpu : sortBy === "pid" ? a.pid - b.pid : a.name.localeCompare(b.name)
  ), [procs, sortBy])

  const visiblePorts = useMemo(() => {
    if (!ports) return []
    const q = portQuery.trim().toLowerCase()
    return q ? ports.filter((p) => `${p.proto} ${p.local} ${p.pid} ${p.name}`.toLowerCase().includes(q)) : ports
  }, [ports, portQuery])

  async function runSigned(action: OpsAction, target = "") {
    if (!identity || !envelopeText.trim()) return void toast.error("请粘贴已在本机签名的运维请求")
    setBusy(true); setErrMsg(""); setOkMsg("")
    try {
      const env = JSON.parse(envelopeText) as SignedOpsEnvelope
      const body = await verifyOpsEnvelope(env)
      const reqT = action === "upgrade_agent" ? cleanVer(target) : target
      const bodyT = action === "upgrade_agent" ? cleanVer(body.target) : body.target
      if (body.v !== 2 || body.action !== action || bodyT !== reqT || body.node !== identity.node || body.deployment !== identity.deployment) {
        throw new Error("签名请求与当前节点、部署或运维动作不匹配")
      }
      const resp = await api<OpsExecResponse>(`/nodes/${node.id}/ops`, { method: "POST", body: JSON.stringify(env) })
      if (!resp.ok) return void setErrMsg(resp.status === "unknown" ? "执行结果未知。保留原签名，使用相同请求再次查询。" : resp.error || "节点拒绝执行该运维指令")
      if (action === "inspect_top") { setProcs(resp.data?.processes ?? []); setPorts(resp.data?.ports ?? []); toast.success("已获取实时 Top 15 进程与监听端口快照") }
      else { const msg = resp.data?.message || (action === "restart_unit" ? `已成功重启 ${target}` : "Agent 已验证 Ed25519 发布签名并完成自升级，即将重启生效"); setOkMsg(msg); toast.success(msg) }
    } catch (err) { setErrMsg((err as Error).message) } finally { setBusy(false) }
  }

  const signPreview = tab === "inspect" ? "inspect_top" : tab === "restart" ? `restart_unit ${svcKind}:${UNIT_RE.test(svcName.trim()) ? svcName.trim() : "服务名称"}` : `upgrade_agent${cleanVer(targetVer) ? ` ${cleanVer(targetVer)}` : ""}`
  const canRun = !busy && Boolean(identity) && Boolean(envelopeText.trim()) && node.online

  return (
    <Modal
      onClose={onClose}
      preventAutoFocus
      className="flex max-h-[calc(100dvh-2rem)] flex-col gap-4 overflow-hidden sm:max-w-3xl"
    >
      <DialogHeader>
        <DialogTitle className="flex items-center gap-2"><Terminal className="size-4 text-primary" /><span>零信任安全轻运维 · {nameText(node.name)}</span></DialogTitle>
        <DialogDescription>在管理员电脑本地签名，再提交签名请求。Agent 会校验节点、部署和运维动作。</DialogDescription>
      </DialogHeader>
      <Stack className="min-h-0 flex-1 overflow-y-auto pr-1 [scrollbar-gutter:stable]">
        {identity && (
          <Stack space={2} className="rounded-xl border p-3 text-xs">
            <p>通过可信渠道从节点导出 <code>/opt/rustprobe/rustprobe-agent ops-identity --env-file /opt/rustprobe/agent.env</code>（Windows 节点路径为 <code>C:\ProgramData\RustProbe\rustprobe-agent.exe ops-identity --env-file C:\ProgramData\RustProbe\agent.env</code>）生成的 JSON。核对节点值后，在管理员电脑签名。</p>
            <p className="break-all">节点标识 <code>{identity.node}</code></p>
            <p className="break-all">部署标识 <code>{identity.deployment}</code></p>
            <code className="block break-all select-all">rustprobe-agent ops-sign ops-key.pem trusted-node-identity.json {signPreview}</code>
            <label className="block" htmlFor="signed-ops-envelope">本地签名产生的 JSON</label>
            <textarea id="signed-ops-envelope" rows={3} className={TEXTAREA} placeholder="粘贴包含 payload_b64、sig_b64 和 pubkey_b64 的 JSON" value={envelopeText} onChange={(e) => setEnvelopeText(e.target.value)} />
          </Stack>
        )}
        {idError && <p role="alert" className="text-xs text-destructive">{idError}</p>}

        <Toolbar>
          <Segments label="轻运维动作" value={tab} onPick={(next) => { setTab(next); setErrMsg(""); setOkMsg("") }} options={[{ key: "inspect", label: "Top 15 进程 & 端口" }, { key: "restart", label: "重启容器 / 服务" }, { key: "upgrade", label: "升级 Agent" }]} />
          {tab === "inspect" && <Button size="sm" disabled={!canRun} onClick={() => runSigned("inspect_top")}><RefreshCw className={`size-3.5 ${busy ? "animate-spin" : ""}`} />{procs ? "刷新实时快照" : "签名抓取快照"}</Button>}
        </Toolbar>

        {!node.online && <p className="rounded-md bg-near/15 px-3 py-2 text-xs text-near">该节点当前处于离线状态，需等节点重新连接 Hub 后才能下发实时轻运维指令。</p>}
        {errMsg && <div role="alert" className="rounded-md bg-destructive/10 px-3 py-2.5 text-xs leading-relaxed text-destructive">{errMsg}</div>}
        {okMsg && <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 px-3 py-2.5 text-xs text-emerald-700 dark:text-emerald-300">{okMsg}</div>}

        {tab === "inspect" && (
          <Stack>
            {!procs ? <div className="rounded-xl border border-dashed py-10 text-center text-xs text-muted-foreground">点击右上角「签名抓取快照」，实时拉取该节点的 Top 15 高占用进程与 TCP / UDP 监听端口表。</div> : (
              <>
                <Stack space={2}>
                  <h4 className="text-xs font-medium">Top {orderedProcs.length} 活跃进程（点击表头排序）</h4>
                  <div className="overflow-x-auto rounded-xl border">
                    <Table>
                      <TableHeader><TableRow>{PROC_COLS.map(([col, lbl, cls]) => <TableHead key={col} className={cls}><button type="button" onClick={() => setSortBy(col)} className="inline-flex items-center gap-1 hover:text-foreground"><span>{lbl}</span>{sortBy === col && <ArrowDownUp className="size-3" />}</button></TableHead>)}</TableRow></TableHeader>
                      <TableBody>
                        {orderedProcs.map((p) => <TableRow key={`${p.pid}-${p.name}`}><TableCell className="tnum font-mono text-xs text-muted-foreground">{p.pid}</TableCell><TableCell className="font-mono text-xs font-medium">{p.name}</TableCell><TableCell className="tnum text-right text-xs">{p.cpu.toFixed(1)}%</TableCell><TableCell className="tnum text-right text-xs">{bytes(p.mem)}</TableCell></TableRow>)}
                        {!orderedProcs.length && <TableRow><TableCell colSpan={4} className="py-6 text-center text-xs text-muted-foreground">无进程数据</TableCell></TableRow>}
                      </TableBody>
                    </Table>
                  </div>
                </Stack>
                <Stack space={2}>
                  <Toolbar>
                    <h4 className="text-xs font-medium">监听端口列表 ({visiblePorts.length})</h4>
                    <Input value={portQuery} onChange={(e) => setPortQuery(e.target.value)} placeholder="按端口号或进程名过滤…" className="h-7 w-48 text-xs" />
                  </Toolbar>
                  <div className="max-h-60 overflow-y-auto rounded-xl border [scrollbar-gutter:stable]">
                    <Table>
                      <TableHeader><TableRow><TableHead className="w-20">协议</TableHead><TableHead>监听地址</TableHead><TableHead className="w-24">PID</TableHead><TableHead>所属进程</TableHead></TableRow></TableHeader>
                      <TableBody>
                        {visiblePorts.map((pt, idx) => <TableRow key={`${pt.proto}-${pt.local}-${idx}`}><TableCell><Badge variant="outline" className="px-1.5 py-0 text-[10px] uppercase">{pt.proto}</Badge></TableCell><TableCell className="tnum font-mono text-xs">{pt.local}</TableCell><TableCell className="tnum font-mono text-xs text-muted-foreground">{pt.pid || "—"}</TableCell><TableCell className="font-mono text-xs">{pt.name || "—"}</TableCell></TableRow>)}
                        {!visiblePorts.length && <TableRow><TableCell colSpan={4} className="py-6 text-center text-xs text-muted-foreground">没有匹配的监听端口</TableCell></TableRow>}
                      </TableBody>
                    </Table>
                  </div>
                </Stack>
              </>
            )}
          </Stack>
        )}

        {tab === "restart" && (
          <Stack className="rounded-xl border bg-muted/20 p-4">
            {discoveredUnits.length > 0 && (
              <Stack space={1.5}>
                <div className="text-xs text-muted-foreground">点击自动填充节点上已发现的容器或守护服务：</div>
                <Cluster align="stretch" gap={1.5}>
                  {discoveredUnits.map((u) => <button key={u.label} type="button" onClick={() => { setSvcKind(u.kind); setSvcName(u.name) }} className="rounded-md border bg-background px-2 py-1 font-mono text-xs hover:bg-accent">{u.label}</button>)}
                </Cluster>
              </Stack>
            )}
            <div className="grid gap-3 sm:grid-cols-[11rem_1fr]">
              <Field label="服务类型">
                <Choice
                  triggerClass="w-full bg-background"
                  value={svcKind}
                  onValueChange={(v) => setSvcKind(v as ServiceKind)}
                >
                  <SelectItem value="docker">Docker / Podman 容器</SelectItem><SelectItem value="systemd">Linux systemd 服务</SelectItem><SelectItem value="win_svc">Windows 系统服务</SelectItem>
                </Choice>
              </Field>
              <TextField
                label="容器或服务名称"
                hint={svcKind === "docker" ? "例如 nginx-proxy（发送 docker:nginx-proxy）" : svcKind === "systemd" ? "例如 nginx 或 xray（发送 systemd:nginx）" : "例如 Spooler（发送 win_svc:Spooler）"}
                value={svcName}
                onValue={setSvcName}
                spellCheck={false}
                placeholder={svcKind === "docker" ? "nginx-proxy" : svcKind === "systemd" ? "nginx" : "Spooler"}
                className="bg-background font-mono text-xs"
              />
            </div>
            <div>
              <Button size="sm" disabled={!canRun || !svcName.trim()} onClick={() => {
                const clean = svcName.trim()
                if (!UNIT_RE.test(clean)) return void toast.error("名称只能包含字母、数字、点、下划线、@ 或连字符")
                void runSigned("restart_unit", `${svcKind}:${clean}`)
              }}><RotateCcw className={`size-3.5 ${busy ? "animate-spin" : ""}`} />{busy ? "正在签名并重启…" : `Ed25519 签名重启 ${svcKind}:${svcName.trim() || "..."}`}</Button>
            </div>
          </Stack>
        )}

        {tab === "upgrade" && (
          <Stack space={3} className="rounded-xl border bg-muted/20 p-4">
            <Stack space={1} className="text-xs leading-relaxed text-muted-foreground">
              <p>当前运行版本：<strong className="tnum text-foreground">{node.agent_version ? `v${node.agent_version}` : "未知"}</strong></p>
              <p>双重零信任校验：Agent 先校验您的管理员 Ed25519 签名指令，再直接从 Hub 拉取对应架构的发布二进制，并强制校验内置 Release 公钥签名、SHA-256 与版本号防降级后原子替换重启。</p>
            </Stack>
            <TextField
              label="期望目标版本（可选）"
              hint="留空表示升级到 Hub 当前中继的最新签名版，填写如 0.1.0 可锁定版本"
              value={targetVer}
              onValue={setTargetVer}
              placeholder="留空默认最新签名版（如 0.1.0）"
              className="bg-background font-mono text-xs"
            />
            <div>
              <Button size="sm" disabled={!canRun} onClick={() => runSigned("upgrade_agent", cleanVer(targetVer))}>
                <RefreshCw className={`size-3.5 ${busy ? "animate-spin" : ""}`} />{busy ? "正在下发并校验签名升级…" : "Ed25519 签名远程自升级"}
              </Button>
            </div>
          </Stack>
        )}
      </Stack>
      <DialogFooter className="border-t pt-3"><Button type="button" variant="ghost" onClick={onClose}>关闭</Button></DialogFooter>
    </Modal>
  )
}

function parseBatchEnvelopes(raw: string): SignedOpsEnvelope[] | null {
  try { const v = JSON.parse(raw) as SignedOpsEnvelope | SignedOpsEnvelope[]; return Array.isArray(v) ? v : [v] }
  catch { try { return raw.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).map((l) => JSON.parse(l) as SignedOpsEnvelope) } catch { return null } }
}

export function BatchOpsUpgradeModal({ nodes, onClose, onDone }: { nodes: Node[]; onClose: () => void; onDone: () => void }) {
  const [identities, setIdentities] = useState<Record<number, OpsIdentity | null>>({}), [probing, setProbing] = useState(true)
  const [batchText, setBatchText] = useState(""), [executing, setExecuting] = useState(false), [rowStates, setRowStates] = useState<Record<number, UpgradeStatus>>({})
  const keySig = useMemo(() => nodes.map((n) => `${n.id}:${n.online ? 1 : 0}`).join(","), [nodes])

  useEffect(() => {
    let alive = true
    const entries = keySig.split(",").filter(Boolean).map((s) => { const [id, flag] = s.split(":"); return { id: Number(id), online: flag === "1" } })
    Promise.all(entries.map(async (e) => {
      if (!e.online) return [e.id, null] as const
      try { return [e.id, await api<OpsIdentity>(`/nodes/${e.id}/ops`)] as const } catch { return [e.id, null] as const }
    })).then((pairs) => { if (alive) { setIdentities(Object.fromEntries(pairs)); setProbing(false) } })
    return () => { alive = false }
  }, [keySig])

  const readyNodes = useMemo(() => nodes.filter((n) => Boolean(identities[n.id])), [nodes, identities])

  async function executeBatch() {
    const raw = batchText.trim()
    if (!raw) return void toast.error("请粘贴每台节点对应的本地 Ed25519 签名 JSON（支持 JSON 数组、单对象或每行一条 JSON）")
    const envelopes = parseBatchEnvelopes(raw)
    if (!envelopes) return void toast.error("签名 JSON 解析失败：请粘贴 JSON 数组、单个签名对象或每行一条完整签名对象")
    const matched = new Map<number, UpgradeJob>()
    for (const env of envelopes) {
      try {
        const body = await verifyOpsEnvelope(env)
        if (body.v !== 2 || body.action !== "upgrade_agent") continue
        const hit = readyNodes.find((n) => identities[n.id]?.node === body.node && identities[n.id]?.deployment === body.deployment)
        if (hit) matched.set(hit.id, { id: hit.id, env, target: body.target, exp: body.exp })
      } catch { /* ignore invalid entries */ }
    }
    const jobs = [...matched.values()]
    if (!jobs.length) return void toast.error("未找到与已选节点匹配的 upgrade_agent 有效 Ed25519 签名请求")

    setExecuting(true)
    setRowStates(Object.fromEntries(jobs.map(({ id }) => [id, { status: "queued", message: "等待灰度批次…" }])))
    const succeeded = await runRollout(jobs, (id, state) => {
      setRowStates(previous => ({ ...previous, [id]: state }))
    }).finally(() => setExecuting(false))
    if (succeeded === 0) toast.error(`灰度滚动升级失败：0 / ${jobs.length} 台成功`)
    else if (succeeded < jobs.length) toast.warning(`灰度滚动升级部分完成：成功 ${succeeded} / ${jobs.length} 台`)
    else toast.success(`灰度滚动升级完成：成功 ${succeeded} / ${jobs.length} 台`)
    if (succeeded > 0) onDone()
  }

  return (
    <Modal
      onClose={onClose}
      locked={executing}
      className="flex max-h-[calc(100dvh-2rem)] flex-col gap-4 overflow-hidden sm:max-w-2xl"
    >
      <DialogHeader>
        <DialogTitle>灰度滚动升级 Agent（Ed25519 零信任双重校验）</DialogTitle>
        <DialogDescription>已选中 {nodes.length} 台节点，每次并发 2 台滚动升级。每台 Agent 会独立校验管理员签名与内置 Release 公钥后原子替换重启。</DialogDescription>
      </DialogHeader>
      <Stack space={3} className="min-h-0 flex-1 overflow-y-auto pr-1 text-xs">
        <div className="divide-y rounded-lg border">
          {nodes.map((node) => {
            const id = identities[node.id], st = rowStates[node.id]
            return (
              <Toolbar key={node.id} className="px-3 py-2">
                <div className="min-w-0">
                  <Row><span className="font-medium text-foreground">{nameText(node.name)}</span><span className="tnum text-[11px] text-muted-foreground">{node.agent_version ? `v${node.agent_version}` : "未知版本"}</span></Row>
                  {st?.message && <p className={`mt-0.5 text-[11px] ${st.status === "error" ? "text-destructive" : "text-muted-foreground"}`}>{st.message}</p>}
                </div>
                <div className="shrink-0">
                  {st ? <StatusPill tone={st.status === "ok" ? "ok" : st.status === "error" ? "crit" : "info"}>{st.status === "queued" ? "排队中" : st.status === "running" ? "升级中…" : st.status === "ok" ? "已完成" : "失败"}</StatusPill>
                    : probing ? <Badge variant="outline" className="text-[10px]">检测中…</Badge>
                    : !node.online ? <Badge variant="secondary" className="text-[10px]">离线</Badge>
                    : id ? <StatusPill tone="ok">就绪</StatusPill> : <Badge variant="secondary" className="text-[10px]">未配签名公钥</Badge>}
                </div>
              </Toolbar>
            )
          })}
        </div>
        <Field label={`粘贴本地批量签名的 upgrade_agent JSON（${readyNodes.length} 台就绪）`} hint="支持 JSON 数组 [...] 或每行一条由 rustprobe-agent ops-sign ... upgrade_agent 生成的签名 JSON；系统会自动按节点标识精确匹配。">
          <textarea rows={5} className={TEXTAREA} placeholder='[{"payload_b64":"...","sig_b64":"...","pubkey_b64":"..."}]' value={batchText} onChange={(e) => setBatchText(e.target.value)} />
        </Field>
      </Stack>
      <DialogFooter className="border-t pt-3">
        <Button type="button" variant="ghost" disabled={executing} onClick={onClose}>关闭</Button>
        <Button type="button" disabled={executing || probing || !readyNodes.length || !batchText.trim()} onClick={executeBatch}><RefreshCw className={`size-3.5 ${executing ? "animate-spin" : ""}`} />{executing ? "灰度升级执行中…" : "开始并发灰度升级 (×2)"}</Button>
      </DialogFooter>
    </Modal>
  )
}
