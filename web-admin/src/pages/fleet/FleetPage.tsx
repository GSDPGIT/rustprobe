import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ArrowDownAZ, Bell, BellOff, CreditCard, Eye, EyeOff, FolderInput, Layers, Link2, Plus, Server, ShieldCheck, Sparkles, Trash2, Wrench, X } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, Segments } from "@/components/common"
import { useDragOrder } from "@/components/drag"
import { regionName } from "@/components/Flag"
import { GroupFilter, NodeSearch, searchNodes, useGroupFilter } from "@/components/pickers"
import { Button, Card, Row, Table, TableBody, TableHead, TableHeader, TableRow } from "@/components/ui"
import { api, batchNodes, byName, fetchFxRates, groupsOf, inGroup, keepOrder, moveIdToRank, type FxRates, type Node, type UserRole } from "@/lib/api"
import { uninstallCommand, type CommandPlatform } from "@/lib/commands"
import { useSettings } from "@/lib/settings"
import { InstallDialog, RegisterDialog, useRegisterWindow } from "@/pages/Install"
import { BatchOpsUpgradeModal, OpsModal } from "@/pages/OpsModal"
import { BatchBillingModal, BatchGroupModal, BatchPingBindModal } from "@/pages/fleet/BatchActions"
import { FleetDetailDrawer } from "@/pages/fleet/FleetDetailDrawer"
import { CreateNode, GroupDialog, NodeForm } from "@/pages/fleet/FleetDialogs"
import { ATTENTION_FILTERS, buildRowModel, FleetRow, type FleetRowHandlers, type FleetThresholds } from "@/pages/fleet/FleetRow"
import { FleetSummaryBar } from "@/pages/fleet/FleetSummaryBar"
import { MuteMenuPopover, UninstallSnippet } from "@/pages/fleet/fleetUi"

type BatchModal = "group" | "billing" | "ping-bind" | "delete" | "ops-upgrade" | null

export function FleetPage({ nodes, refresh, site, refusal, role = "admin" }: { nodes: Node[]; refresh: () => void; site: string; refusal: string; role?: UserRole }) {
  const isAdmin = role === "admin"
  const canOp = isAdmin || role === "operator"
  const cfg = useSettings(true, isAdmin).s
  const thresholds: FleetThresholds = {
    warnAt: Number(cfg?.notify_traffic) || 80, expiryDays: Number(cfg?.notify_expiry) || 7,
    cpuWarn: Number(cfg?.notify_cpu) || 90, memWarn: Number(cfg?.notify_mem) || 90, diskWarn: Number(cfg?.notify_disk) || 90,
    nowSec: Math.floor(Date.now() / 1000),
  }

  const [addOpen, setAddOpen] = useState(false)
  const [editNode, setEditNode] = useState<Node | null>(null)
  const [inspectNode, setInspectNode] = useState<Node | null>(null)
  const [opsTarget, setOpsTarget] = useState<Node | null>(null)
  const [deployTarget, setDeployTarget] = useState<Node | null>(null)
  const [delTarget, setDelTarget] = useState<Node | null>(null)
  const [regOpen, setRegOpen] = useState(false)
  const [grpOpen, setGrpOpen] = useState(false)
  const [alphaAsk, setAlphaAsk] = useState(false)
  const [delBusy, setDelBusy] = useState(false)
  const [unPlat, setUnPlat] = useState<CommandPlatform>("unix")

  const regWin = useRegisterWindow(isAdmin)
  const [rawPicked, setRawPicked] = useState<Set<number>>(new Set())
  const lastClickRef = useRef<number | null>(null)
  const [batchDlg, setBatchDlg] = useState<BatchModal>(null)
  const [mutePop, setMutePop] = useState(false)
  const [batchRunning, setBatchRunning] = useState(false)

  const [q, setQ] = useState("")
  const [grp, setGrp] = useGroupFilter(nodes)
  const [badgeKey, setBadgeKey] = useState("all")
  const [fx, setFx] = useState<FxRates | null>(null)

  useEffect(() => {
    let active = true
    void fetchFxRates().then((r) => active && r && setFx(r))
    return () => { active = false }
  }, [])

  const scrollPendingRef = useRef<{ id: number; group?: string } | null>(null)
  const drag = useDragOrder(nodes, "nodes", refresh)
  const orderRef = useRef(drag.order)
  useEffect(() => { orderRef.current = drag.order })

  const byGroup = inGroup(searchNodes(drag.order, q), grp)
  const filters = ATTENTION_FILTERS.map((f) => ({ ...f, rows: byGroup.filter((n) => f.match(n, thresholds)) }))
  const curBucket = filters.find((b) => b.key === badgeKey)
  const showChips = badgeKey !== "all" || ATTENTION_FILTERS.some((f) => nodes.some((n) => f.match(n, thresholds)))
  const chipList = filters.filter((b) => b.key === badgeKey || b.rows.length > 0).map((b) => ({
    key: b.key,
    label: <>{b.label} <span className={`tnum ml-0.5 text-xs font-normal ${b.key === badgeKey ? "text-muted-foreground" : ""}`}>{b.rows.length}</span></>,
  }))
  const visible = curBucket?.rows ?? byGroup

  const idPool = useMemo(() => new Set(nodes.map((n) => n.id)), [nodes])
  const chosenIds = useMemo(() => [...rawPicked].filter((id) => idPool.has(id)), [rawPicked, idPool])
  const chosenSet = useMemo(() => new Set(chosenIds), [chosenIds])
  const visIds = useMemo(() => visible.map((n) => n.id), [visible])
  const visHit = visIds.filter((id) => chosenSet.has(id)).length
  const allOn = visIds.length > 0 && visHit === visIds.length
  const halfOn = visHit > 0 && !allOn

  const masterCheck = useRef<HTMLInputElement>(null)
  useEffect(() => { if (masterCheck.current) masterCheck.current.indeterminate = halfOn }, [halfOn])
  useEffect(() => {
    const tgt = scrollPendingRef.current
    if (!tgt) return
    const n = nodes.find((x) => x.id === tgt.id)
    if (!n || (tgt.group !== undefined && n.group !== tgt.group)) return
    document.querySelector(`tbody tr[data-id="${tgt.id}"]`)?.scrollIntoView({ block: "center", behavior: "smooth" })
    scrollPendingRef.current = null
  })

  const filtering = q.trim() !== "" || grp !== "all" || badgeKey !== "all"
  const headRef = useRef<HTMLTableRowElement>(null)
  const [colSnap, setColSnap] = useState<{ w: number; ratios: number[] } | null>(null)
  const snapAndSet = <T,>(fn: (v: T) => void) => (v: T) => {
    const row = headRef.current
    if (!filtering && row) {
      const w = row.getBoundingClientRect().width
      setColSnap({ w, ratios: [...row.cells].map((c) => c.getBoundingClientRect().width / w) })
    }
    fn(v)
  }
  const frozenCols = filtering ? colSnap : null
  useEffect(() => {
    if (!frozenCols) return
    const w0 = innerWidth
    const onResize = () => innerWidth !== w0 && setColSnap(null)
    addEventListener("resize", onResize)
    return () => removeEventListener("resize", onResize)
  }, [frozenCols])

  const colW = (i: number) => (frozenCols?.ratios[i] ? { width: `${frozenCols.ratios[i] * 100}%` } : undefined)
  const unCmd = refusal ? "" : uninstallCommand(site, unPlat)
  const notifyLocked = () => toast("筛选时不能拖动排序", { id: "drag-locked", action: { label: "清除筛选", onClick: () => { scrollTo(0, 0); setQ(""); setGrp("all"); setBadgeKey("all") } } })
  const blockDrag = {
    onPointerDown: (e: React.PointerEvent) => e.button === 0 && notifyLocked(),
    onKeyDown: (e: React.KeyboardEvent) => { if (e.key === "ArrowUp" || e.key === "ArrowDown") { e.preventDefault(); notifyLocked() } },
  }

  const muteOne = async (id: number, hrs: number) => {
    const mute_until = hrs > 0 ? Math.floor(Date.now() / 1000) + hrs * 3600 : 0
    try {
      if (isAdmin) await api(`/nodes/${id}`, { method: "PUT", body: JSON.stringify({ mute_until }) })
      else await batchNodes({ ids: [id], action: "set_mute", mute_until }).catch(() => api(`/nodes/${id}`, { method: "PUT", body: JSON.stringify({ mute_until }) }))
      toast.success(hrs > 0 ? `已开启 ${hrs} 小时计划维护静默` : "已取消维护窗口")
      refresh()
    } catch (e) { toast.error((e as Error).message) }
  }

  const pinFlag = async (id: number, pin: string) => {
    const iso = pin.trim().toUpperCase()
    try {
      await api(`/nodes/${id}`, { method: "PUT", body: JSON.stringify({ country_pin: iso }) })
      toast.success(iso ? `已修改国旗为 ${regionName(iso)} (${iso})` : "已恢复按 IP 自动识别国旗")
      refresh()
    } catch (e) { toast.error((e as Error).message) }
  }

  const ctxRef = useRef({ drag, filtering, blockDrag, nodes, visIds, muteOne, pinFlag })
  useLayoutEffect(() => { ctxRef.current = { drag, filtering, blockDrag, nodes, visIds, muteOne, pinFlag } })

  const [handlers] = useState<FleetRowHandlers>(() => {
    const pickModal = { monitor: setInspectNode, ops: setOpsTarget, install: setDeployTarget, edit: setEditNode, delete: setDelTarget }
    return {
      dragHandle: (id) => ({
        onPointerDown: (e) => (ctxRef.current.filtering ? ctxRef.current.blockDrag : ctxRef.current.drag.handle(id)).onPointerDown(e),
        onKeyDown: (e) => (ctxRef.current.filtering ? ctxRef.current.blockDrag : ctxRef.current.drag.handle(id)).onKeyDown(e),
      }),
      changeRank: (id, rank) => {
        const ids = ctxRef.current.drag.order.map((n) => n.id)
        const next = moveIdToRank(ids, id, rank)
        if (!next) return
        const tbody = headRef.current?.closest("table")?.tBodies[0] ?? null
        void ctxRef.current.drag.arrange(next, tbody).then((ok) => ok && toast.success(`默认排序已更新（第 ${Math.max(1, Math.min(ids.length, Math.round(rank)))} 位）`, { id: "order-saved", duration: 2000 }))
      },
      triggerAction: (act, id) => { const n = ctxRef.current.nodes.find((x) => x.id === id); if (n) pickModal[act](n) },
      applyMute: (id, h) => void ctxRef.current.muteOne(id, h),
      pinCountry: (id, c) => void ctxRef.current.pinFlag(id, c),
      selectRow: (id, on, shift) => setRawPicked((prev) => {
        const next = new Set(prev)
        const list = ctxRef.current.visIds
        const anchor = lastClickRef.current
        if (shift && anchor !== null) {
          const i0 = list.indexOf(anchor); const i1 = list.indexOf(id)
          if (i0 >= 0 && i1 >= 0) {
            for (let k = Math.min(i0, i1); k <= Math.max(i0, i1); k++) { if (on) next.add(list[k]); else next.delete(list[k]) }
            lastClickRef.current = id; return next
          }
        }
        if (on) next.add(id); else next.delete(id)
        lastClickRef.current = id
        return next
      }),
    }
  })

  const focusNode = (id: number, joined?: string) => { if (joined) scrollPendingRef.current = { id, group: joined }; refresh() }

  const doAlphaSort = async () => {
    setAlphaAsk(false)
    const tbody = headRef.current!.closest("table")!.tBodies[0]
    const prev = drag.order.map((n) => n.id)
    if (!(await drag.arrange(byName(drag.order).map((n) => n.id), tbody))) return
    toast.success("已按名称排序", { duration: 15_000, action: { label: "撤销", onClick: () => drag.arrange(keepOrder(prev, orderRef.current).map((n) => n.id), tbody) } })
  }

  const doDeleteOne = async () => {
    if (!delTarget) return
    setDelBusy(true)
    try { await api(`/nodes/${delTarget.id}`, { method: "DELETE" }); toast.success("已删除"); setDelTarget(null); refresh() }
    catch (e) { toast.error((e as Error).message) } finally { setDelBusy(false) }
  }

  const runBatch = async (req: Parameters<typeof batchNodes>[0], msg: string, clear = false) => {
    if (!chosenIds.length || batchRunning) return
    setBatchRunning(true)
    try { await batchNodes(req); toast.success(msg); if (clear) setRawPicked(new Set()); setBatchDlg(null); refresh() }
    catch (e) { toast.error((e as Error).message) } finally { setBatchRunning(false) }
  }

  const pickedNames = useMemo(() => {
    const names = nodes.filter((n) => chosenSet.has(n.id)).map((n) => n.name)
    return names.length <= 4 ? names.join("、") : `${names.slice(0, 4).join("、")} 等 ${names.length} 台`
  }, [nodes, chosenSet])

  const rankMap = useMemo(() => new Map(drag.order.map((n, i) => [n.id, i + 1])), [drag.order])
  const offsetCol = (canOp ? 1 : 0) + (isAdmin ? 1 : 0)

  return (
    <div className={`space-y-4 ${chosenIds.length > 0 ? "pb-20" : ""}`}>
      {refusal && <p className="text-sm text-muted-foreground">{refusal}</p>}
      <FleetSummaryBar nodes={nodes} site={site} fxRates={fx} thresholds={thresholds} />

      <Row wrap className="justify-end">
        <div className={`mr-auto flex w-full gap-2 sm:w-auto ${showChips ? "xl:mr-0" : ""}`}>
          <NodeSearch className="min-w-0 flex-1 sm:w-64 sm:flex-none xl:w-48" value={q} onChange={snapAndSet(setQ)} />
          <GroupFilter nodes={nodes} value={grp} onChange={snapAndSet(setGrp)} className="w-32" />
        </div>
        {showChips && (
          <div className="order-last min-h-8 w-full xl:order-none xl:mr-auto xl:w-auto">
            {chipList.length > 0 && <Segments label="按状态筛选" value={badgeKey} onPick={(k) => snapAndSet(setBadgeKey)(badgeKey === k ? "all" : k)} options={chipList} />}
          </div>
        )}
        {isAdmin && (
          <>
            <Button variant="outline" disabled={!nodes.length} onClick={() => setGrpOpen(true)}><Layers /> 分组</Button>
            <Button variant="outline" disabled={Boolean(refusal)} onClick={() => { regWin.sync(); setRegOpen(true) }} className="tnum"><Server /> 批量添加{regWin.left > 0 && ` · ${Math.ceil(regWin.left / 60)} 分`}</Button>
            <Button disabled={Boolean(refusal)} onClick={() => setAddOpen(true)}><Plus /> 添加节点</Button>
          </>
        )}
      </Row>

      <Card variant="table">
        <Table className={frozenCols ? "table-fixed" : ""} style={frozenCols ? { minWidth: frozenCols.w } : undefined}>
          <TableHeader>
            <TableRow ref={headRef}>
              {canOp && (
                <TableHead className="w-9 pr-0" style={colW(0)}>
                  <input ref={masterCheck} type="checkbox" checked={allOn} disabled={!visible.length} aria-label="全选当前列表节点" className="size-3.5 rounded accent-primary align-middle" onChange={(e) => {
                    const on = e.target.checked
                    setRawPicked((prev) => { const next = new Set(prev); visIds.forEach((id) => (on ? next.add(id) : next.delete(id))); return next })
                  }} />
                </TableHead>
              )}
              {isAdmin && <TableHead className="w-[86px] pr-1 whitespace-nowrap" style={colW(canOp ? 1 : 0)} title="拖动或手动输入编号调整默认排序，最上方为 1">排序</TableHead>}
              <TableHead className="w-[19%]" style={colW(offsetCol)}>
                {isAdmin && nodes.length > 1 ? (
                  <button type="button" className="-mx-1 inline-flex items-center gap-1 rounded px-1 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none" title={groupsOf(nodes).length ? "按分组名、再按名称排序" : "按名称排序"} onClick={() => (byName(drag.order).map((n) => n.id).join() === drag.order.map((n) => n.id).join() ? toast("已经是按名称排的顺序") : setAlphaAsk(true))}>
                    名称 <ArrowDownAZ className="size-3.5" />
                  </button>
                ) : "名称"}
              </TableHead>
              <TableHead className="w-[14%]" style={colW(offsetCol + 1)}>IP</TableHead>
              <TableHead className="w-[8%]" style={colW(offsetCol + 2)}>状态</TableHead>
              <TableHead className="w-[21%]" style={colW(offsetCol + 3)}>实时负载 / 容器 / GPU</TableHead>
              <TableHead className="w-[12%]" style={colW(offsetCol + 4)}>流量</TableHead>
              <TableHead className="w-[11%]" style={colW(offsetCol + 5)}>价格 / 到期</TableHead>
              <TableHead className="text-right" style={colW(offsetCol + 6)}>操作</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {visible.map((node) => {
              const meta = drag.row(node.id)
              return <FleetRow key={node.id} {...buildRowModel({ node, rank: rankMap.get(node.id) ?? 1, totalCount: drag.order.length, selected: chosenSet.has(node.id), thresholds, rowClass: meta.className, dragged: meta["data-dragging"], filtering, refused: Boolean(refusal), role, handlers })} />
            })}
          </TableBody>
        </Table>
        {!visible.length && <p className="py-10 text-center text-sm text-muted-foreground">{!nodes.length ? "还没有节点，右上角添加" : curBucket && byGroup.length ? `当前没有${curBucket.label}的节点` : "没有匹配的节点"}</p>}
      </Card>

      {canOp && chosenIds.length > 0 && (
        <Row role="region" aria-label="批量操作栏" wrap gap={1.5} className="fixed inset-x-4 bottom-4 z-30 mx-auto w-fit max-w-full rounded-xl border bg-background/95 px-3 py-2 shadow-xl backdrop-blur-md animate-in fade-in slide-in-from-bottom-3 duration-150 dark:border-white/15">
          <span className="tnum px-1.5 text-xs font-medium">已选 {chosenIds.length} 台</span>
          <Button size="xs" variant="ghost" onClick={() => setRawPicked(new Set())} title="取消选择" className="text-muted-foreground"><X className="size-3.5" /> 取消</Button>
          <span className="mx-0.5 h-4 w-px bg-border" />
          {isAdmin && (
            <>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "set_public", public: true }, `已将 ${chosenIds.length} 台设为公开`)}><Eye className="size-3.5" /> 公开</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "set_public", public: false }, `已将 ${chosenIds.length} 台设为私有`)}><EyeOff className="size-3.5" /> 私有</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("group")}><FolderInput className="size-3.5" /> 分组</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "set_notify", notify: true }, `已开启 ${chosenIds.length} 台节点的告警通知`)}><Bell className="size-3.5" /> 开告警</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "set_notify", notify: false }, `已关闭 ${chosenIds.length} 台节点的告警通知`)}><BellOff className="size-3.5" /> 关告警</Button>
            </>
          )}
          <MuteMenuPopover open={mutePop} onOpenChange={setMutePop} side="top" align="center" widthClass="w-40" includeCancel trigger={<Button size="xs" variant="outline" disabled={batchRunning}><Wrench className="size-3.5" /> 维护静默</Button>} onSelect={(hrs) => void runBatch({ ids: chosenIds, action: "set_mute", mute_until: hrs > 0 ? Math.floor(Date.now() / 1000) + hrs * 3600 : 0 }, hrs > 0 ? `已为 ${chosenIds.length} 台节点开启 ${hrs} 小时维护静默` : `已取消 ${chosenIds.length} 台节点的维护窗口`)} />
          {isAdmin && (
            <>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("ping-bind")}><Link2 className="size-3.5" /> 绑定探测</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "reprobe" }, `已触发 ${chosenIds.length} 台节点的 IP 原生归属与流媒体解锁重测`)}><Sparkles className="size-3.5" /> 重测 IP/解锁</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("billing")}><CreditCard className="size-3.5" /> 计费/币种</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("ops-upgrade")}><ShieldCheck className="size-3.5" /> 滚动升级 Agent</Button>
              <Button size="xs" variant="destructive" disabled={batchRunning} onClick={() => setBatchDlg("delete")}><Trash2 className="size-3.5" /> 删除</Button>
            </>
          )}
        </Row>
      )}

      {inspectNode && <FleetDetailDrawer nodeId={inspectNode.id} initialNode={inspectNode} nodes={nodes} site={site} onOpenOps={isAdmin ? (n) => { setInspectNode(null); setOpsTarget(n) } : undefined} onRefresh={refresh} onClose={() => setInspectNode(null)} />}
      {isAdmin && opsTarget && <OpsModal node={nodes.find((n) => n.id === opsTarget.id) ?? opsTarget} onClose={() => setOpsTarget(null)} />}
      {batchDlg === "ops-upgrade" && <BatchOpsUpgradeModal nodes={nodes.filter((n) => chosenSet.has(n.id))} onClose={() => setBatchDlg(null)} onDone={refresh} />}
      {batchDlg === "ping-bind" && <BatchPingBindModal ids={chosenIds} onClose={() => setBatchDlg(null)} onDone={() => { setBatchDlg(null); refresh() }} />}
      {batchDlg === "group" && <BatchGroupModal ids={chosenIds} nodes={nodes} onClose={() => setBatchDlg(null)} onDone={() => { setBatchDlg(null); refresh() }} />}
      {batchDlg === "billing" && <BatchBillingModal ids={chosenIds} onClose={() => setBatchDlg(null)} onDone={() => { setBatchDlg(null); refresh() }} />}
      {batchDlg === "delete" && (
        <ConfirmDialog title={`批量删除 ${chosenIds.length} 台节点？`} description={`将删除「${pickedNames}」及其全部历史监控指标、流量记录与连接凭证，操作不可撤销。`} confirmLabel={batchRunning ? "删除中…" : `确认删除 (${chosenIds.length} 台)`} busy={batchRunning} onClose={() => setBatchDlg(null)} onConfirm={() => void runBatch({ ids: chosenIds, action: "delete" }, `已批量删除 ${chosenIds.length} 台节点`, true)}>
          <UninstallSnippet heading="卸载各机器上的 agent" command={unCmd} platform={unPlat} onPlatformChange={setUnPlat} />
        </ConfirmDialog>
      )}
      {addOpen && <CreateNode onClose={() => setAddOpen(false)} onSaved={(id) => { scrollPendingRef.current = { id }; refresh() }} />}
      {editNode && <NodeForm node={editNode} nodes={nodes} onClose={() => setEditNode(null)} onSaved={(g) => focusNode(editNode.id, g)} />}
      {alphaAsk && <ConfirmDialog title="按名称重新排序？" description={`全部 ${nodes.length} 台节点将${groupsOf(nodes).length ? "先按分组名、组内再按名称" : "按名称"}重排${groupsOf(nodes).length ? "，未分组的排在最后" : ""}。当前的顺序会被替换，公开页同步变化；排序后 15 秒内可在提示里撤销。`} confirmLabel="排序" onClose={() => setAlphaAsk(false)} onConfirm={() => void doAlphaSort()} />}
      {grpOpen && <GroupDialog nodes={drag.order} onClose={() => setGrpOpen(false)} onSaved={focusNode} />}
      {regOpen && <RegisterDialog site={site} reg={regWin} onClose={() => { setRegOpen(false); refresh() }} />}
      {deployTarget && <InstallDialog node={deployTarget} site={site} onClose={() => setDeployTarget(null)} onRotated={refresh} />}
      {delTarget && (
        <ConfirmDialog title={`删除节点「${delTarget.name}」？`} description="历史指标、流量记录和凭证一并删除，不可恢复。" confirmLabel="删除节点" busy={delBusy} onClose={() => setDelTarget(null)} onConfirm={() => void doDeleteOne()}>
          <UninstallSnippet heading="卸载 agent" command={unCmd} platform={unPlat} onPlatformChange={setUnPlat} showHint />
        </ConfirmDialog>
      )}
    </div>
  )
}
