import { flushSync } from "react-dom"
import { watchFullDocument } from "../../../../web-shared/viewport"
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ArrowDownAZ, Bell, BellOff, CreditCard, Eye, EyeOff, FolderInput, Layers, Link2, Plus, Server, ShieldCheck, Sparkles, Trash2, Wrench, X } from "lucide-react"
import { toast } from "sonner"
import { buttonProps } from "@/components/ui/ActionButton"
import { ConfirmDialog, Segments } from "@/components/FieldKit"
import { useDragOrder } from "@/components/ReorderList"
import { regionName } from "@/components/RegionFlag"
import { ScopeFields, useNodeScope } from "@/components/ScopePickers"
import { Flow, Button, Card, DataGrid, TableHead } from "@/components/ui"
import { api, batchNodes, byName, selectionState, fetchFxRates, inNameOrder, jsonInit, keepOrder, moveIdToRank, type FxRates, type Node, type UserRole } from "@/lib/controlClient"
import { useSelection } from "@/lib/useAssignment"
import { useConfirmDelete, useDialogSave } from "@/lib/useDialogSave"
import { uninstallCommand, type CommandPlatform } from "@/lib/agentCommands"
import { useSettings } from "@/lib/siteOptions"
import { InstallDialog, RegisterDialog, useRegisterWindow } from "@/pages/AgentSetup"
import { BatchOpsUpgradeModal, OpsModal } from "@/pages/OpsModal"
import { BatchBillingModal, BatchGroupModal, BatchPingBindModal } from "@/pages/fleet/BatchActions"
import { FleetDetailDrawer } from "@/pages/fleet/FleetDetailDrawer"
import { CreateNode, GroupDialog, NodeForm } from "@/pages/fleet/FleetDialogs"
import { ATTENTION_FILTERS, FleetRow, fleetWindow, widthAnchors, type FleetRowHandlers, type FleetThresholds } from "@/pages/fleet/FleetRow"
import { FleetSummaryBar } from "@/pages/fleet/FleetSummaryBar"
import { MuteMenuPopover, UninstallSnippet } from "@/pages/fleet/fleetUi"

const batchMute = {
  ...buttonProps({ size: "xs", variant: "outline" }),
  type: "button" as const,
  children: <><Wrench className="size-3.5" /> 维护静默</>,
}
const muteUntil = (hours: number) => hours > 0 ? Math.floor(Date.now() / 1000) + hours * 3600 : 0

type BatchModal = "group" | "billing" | "ping-bind" | "delete" | "ops-upgrade" | null

export function FleetPage({ nodes, refresh, site, refusal, role = "admin" }: { nodes: Node[]; refresh: () => void; site: string; refusal: string; role?: UserRole }) {
  const isAdmin = role === "admin"
  const canOp = isAdmin || role === "operator"
  const cfg = useSettings(true, isAdmin).s
  const nowSec = Math.floor(Date.now() / 1000)
  const warnAt = Number(cfg?.notify_traffic) || 80
  const expiryDays = Number(cfg?.notify_expiry) || 7
  const cpuWarn = Number(cfg?.notify_cpu) || 90
  const memWarn = Number(cfg?.notify_mem) || 90
  const diskWarn = Number(cfg?.notify_disk) || 90
  const thresholds = useMemo<FleetThresholds>(() => ({
    warnAt, expiryDays, cpuWarn, memWarn, diskWarn, nowSec,
  }), [warnAt, expiryDays, cpuWarn, memWarn, diskWarn, nowSec])

  const [addOpen, setAddOpen] = useState(false)
  const [editNode, setEditNode] = useState<Node | null>(null)
  const [inspectNode, setInspectNode] = useState<Node | null>(null)
  const [opsTarget, setOpsTarget] = useState<Node | null>(null)
  const [deployTarget, setDeployTarget] = useState<Node | null>(null)
  const [delTarget, setDelTarget, delBusy, doDeleteOne] = useConfirmDelete<Node>(
    (id) => api(`/nodes/${id}`, { method: "DELETE" }),
    () => "已删除",
    refresh,
  )
  const [regOpen, setRegOpen] = useState(false)
  const [grpOpen, setGrpOpen] = useState(false)
  const [alphaAsk, setAlphaAsk] = useState(false)
  const [unPlat, setUnPlat] = useState<CommandPlatform>("unix")

  const regWin = useRegisterWindow(isAdmin)
  const { chosen: rawPicked, toggle: pick, replace: unpick } = useSelection()
  const lastClickRef = useRef<number | null>(null)
  const [batchDlg, setBatchDlg] = useState<BatchModal>(null)
  const [batchRunning, applyBatch] = useDialogSave()

  const [badgeKey, setBadgeKey] = useState("all")
  const [fx, setFx] = useState<FxRates | null>(null)

  useEffect(() => {
    let active = true
    void fetchFxRates().then((r) => active && r && setFx(r))
    return () => { active = false }
  }, [])

  const scrollPendingRef = useRef<{ id: number; group?: string } | null>(null)
  const drag = useDragOrder(nodes, "nodes", refresh)

  const scope = useNodeScope(nodes, drag.order)
  const { visible: byGroup, groups, query, group, setQuery, setGroup } = scope
  const curBucket = ATTENTION_FILTERS.find((f) => f.key === badgeKey)
  const { visible, chipList, showChips } = useMemo(() => {
    const visible = curBucket ? byGroup.filter((n) => curBucket.match(n, thresholds)) : byGroup
    const chipList = ATTENTION_FILTERS.flatMap((bucket) => {
      const selected = bucket === curBucket
      const count = selected ? visible.length : byGroup.reduce((sum, n) => sum + Number(bucket.match(n, thresholds)), 0)
      if (!selected && !count) return []
      return [{
        key: bucket.key,
        label: <>{bucket.label} <span className={`tnum ml-0.5 text-xs font-normal ${selected ? "text-muted-foreground" : ""}`}>{count}</span></>,
      }]
    })
    const showChips = badgeKey !== "all" || chipList.length > 0 ||
      (byGroup.length < nodes.length && ATTENTION_FILTERS.some((f) => nodes.some((n) => f.match(n, thresholds))))
    return { visible, chipList, showChips }
  }, [badgeKey, curBucket, byGroup, nodes, thresholds])

  const [fullTable, setFullTable] = useState(false)
  const [fontsReady, setFontsReady] = useState(false)
  useEffect(() => { void document.fonts.ready.then(() => setFontsReady(true)) }, [])
  const large = visible.length > 150 && typeof IntersectionObserver !== "undefined"
  useEffect(() => watchFullDocument(value => flushSync(() => setFullTable(value))), [])

  const viewport = large ? innerHeight : 0
  const slots = useMemo(() => large ? fleetWindow(visible, viewport) : null, [large, visible, viewport])
  const anchors = useMemo(() => large && fontsReady ? widthAnchors(visible) : null, [large, fontsReady, visible])
  const rankMap = useMemo(() => {
    const ranks = new Map<number, number>()
    drag.ids.forEach((id, i) => ranks.set(id, i + 1))
    return ranks
  }, [drag.ids])
  const chosenIds = useMemo(() => [...rawPicked].filter((id) => rankMap.has(id)), [rawPicked, rankMap])
  const visIds = useMemo(() => visible === drag.order ? drag.ids : visible.map(n => n.id), [visible, drag.order, drag.ids])
  const selection = selectionState(visible, rawPicked)
  const masterCheck = useRef<HTMLInputElement>(null)
  useEffect(() => { if (masterCheck.current) masterCheck.current.indeterminate = selection === "partial" }, [selection])
  useEffect(() => {
    const tgt = scrollPendingRef.current
    if (!tgt) return
    const n = nodes.find((x) => x.id === tgt.id)
    if (!n || (tgt.group !== undefined && n.group !== tgt.group)) return
    document.querySelector(`tbody tr[data-id="${tgt.id}"]`)?.scrollIntoView({ block: "center", behavior: "smooth" })
    scrollPendingRef.current = null
  })

  const filtering = query.trim() !== "" || group !== "all" || badgeKey !== "all"
  const headRef = useRef<HTMLTableRowElement>(null)
  const [colSnap, setColSnap] = useState<{ w: number; ratios: number[] } | null>(null)
  const snapshotColumns = () => {
    const row = headRef.current
    if (!filtering && row) {
      const w = row.getBoundingClientRect().width
      setColSnap({ w, ratios: [...row.cells].map((c) => c.getBoundingClientRect().width / w) })
    }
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
  const notifyLocked = () => toast("筛选时不能拖动排序", { id: "drag-locked", action: { label: "清除筛选", onClick: () => { scrollTo(0, 0); setQuery(""); setGroup("all"); setBadgeKey("all") } } })
  const blockDrag = {
    onPointerDown: (e: React.PointerEvent) => e.button === 0 && notifyLocked(),
    onKeyDown: (e: React.KeyboardEvent) => { if (e.key === "ArrowUp" || e.key === "ArrowDown") { e.preventDefault(); notifyLocked() } },
  }

  const updateNode = async (id: number, change: { country_pin: string } | { mute_until: number }, notice: string) => {
    const put = () => api(`/nodes/${id}`, jsonInit("PUT", change))
    try {
      if (!isAdmin && "mute_until" in change) {
        await batchNodes({ ids: [id], action: "set_mute", ...change }).catch(put)
      } else await put()
      toast.success(notice)
      refresh()
    } catch (e) { toast.error((e as Error).message) }
  }

  const context = { drag, filtering, blockDrag, nodes, visIds, updateNode, pick }
  const ctxRef = useRef(context)
  useLayoutEffect(() => { ctxRef.current = context })

  const [handlers] = useState<FleetRowHandlers>(() => {
    const pickModal = { inspect: setInspectNode, ops: setOpsTarget, install: setDeployTarget, edit: setEditNode, delete: setDelTarget }
    return {
      dragHandle: (id) => ({
        onPointerDown: (e) => (ctxRef.current.filtering ? ctxRef.current.blockDrag : ctxRef.current.drag.handle(id)).onPointerDown(e),
        onKeyDown: (e) => (ctxRef.current.filtering ? ctxRef.current.blockDrag : ctxRef.current.drag.handle(id)).onKeyDown(e),
      }),
      changeRank: (id, rank) => {
        const { ids } = ctxRef.current.drag
        const next = moveIdToRank(ids, id, rank)
        if (!next) return
        const tbody = headRef.current?.closest("table")?.tBodies[0] ?? null
        void ctxRef.current.drag.arrange(next, tbody).then((ok) => ok && toast.success(`默认排序已更新（第 ${Math.max(1, Math.min(ids.length, Math.round(rank)))} 位）`, { id: "order-saved", duration: 2000 }))
      },
      triggerAction: (act, id) => { const n = ctxRef.current.nodes.find((x) => x.id === id); if (n) pickModal[act](n) },
      applyMute: (id, hours) => {
        const mute_until = muteUntil(hours)
        const label = hours > 0 ? `已开启 ${hours} 小时计划维护静默` : "已取消维护窗口"
        void ctxRef.current.updateNode(id, { mute_until }, label)
      },
      pinCountry: (id, pin) => {
        const iso = pin.trim().toUpperCase()
        const label = iso ? `已修改国旗为 ${regionName(iso)} (${iso})` : "已恢复按 IP 自动识别国旗"
        void ctxRef.current.updateNode(id, { country_pin: iso }, label)
      },
      selectRow: (id, on, shift) => {
        const { visIds, pick } = ctxRef.current
        const anchor = lastClickRef.current
        lastClickRef.current = id
        const start = shift && anchor !== null ? visIds.indexOf(anchor) : -1
        const end = start >= 0 ? visIds.indexOf(id) : -1
        pick(end < 0 ? [id] : visIds.slice(Math.min(start, end), Math.max(start, end) + 1), on)
      },
    }
  })

  const focusNode = (id: number, joined?: string) => { if (joined) scrollPendingRef.current = { id, group: joined }; refresh() }

  const doAlphaSort = async () => {
    setAlphaAsk(false)
    const tbody = headRef.current!.closest("table")!.tBodies[0]
    const prev = drag.ids
    if (!(await drag.arrange(byName(drag.order).map((n) => n.id), tbody))) return
    toast.success("已按名称排序", { duration: 15_000, action: { label: "撤销", onClick: () => drag.arrange(keepOrder(prev, ctxRef.current.drag.order).map((n) => n.id), tbody) } })
  }

  const closeBatch = () => setBatchDlg(null)
  const finishBatch = () => {
    closeBatch()
    refresh()
  }
  const batchForm = { ids: chosenIds, onClose: closeBatch, onDone: finishBatch }
  const runBatch = (req: Parameters<typeof batchNodes>[0], msg: string) => {
    if (!chosenIds.length || batchRunning) return
    return applyBatch(async () => {
      await batchNodes(req)
      toast.success(msg)
      if (req.action === "delete") unpick()
      finishBatch()
    })
  }

  const picked = useMemo(() => rawPicked.size ? nodes.filter(n => rawPicked.has(n.id)) : [], [nodes, rawPicked])
  const names = picked.slice(0, 4).map(n => n.name).join("、")
  const pickedNames = picked.length > 4 ? `${names} 等 ${picked.length} 台` : names

  // Modal and request state changes do not invalidate the entire slot list.
  const { rowClass, activeId } = drag
  const totalCount = drag.ids.length
  const tableRows = useMemo(() => visible.map((node, index) => (
    <FleetRow key={node.id} node={node} rank={rankMap.get(node.id) ?? 1}
      observe={slots && !fullTable && index >= slots.eager && !anchors?.has(node.id) ? slots.observe : null}
      selected={rawPicked.has(node.id)} totalCount={totalCount}
      rowClass={rowClass} dragged={activeId === node.id || undefined}
      thresholds={thresholds} filtering={filtering} refused={Boolean(refusal)}
      role={role} handlers={handlers}
    />
  )), [
    visible, rankMap, slots, fullTable, anchors, rawPicked, totalCount, rowClass,
    activeId, thresholds, filtering, refusal, role, handlers,
  ])

  const offsetCol = (canOp ? 1 : 0) + (isAdmin ? 1 : 0)

  return (
    <div className={`space-y-4 ${chosenIds.length > 0 ? "pb-20" : ""}`}>
      {refusal && <p className="text-sm text-muted-foreground">{refusal}</p>}
      <FleetSummaryBar nodes={nodes} site={site} fxRates={fx} thresholds={thresholds} />

      <Flow wrap className="justify-end">
        <div className={`mr-auto flex w-full gap-2 sm:w-auto ${showChips ? "xl:mr-0" : ""}`}>
          <ScopeFields scope={scope} beforeChange={snapshotColumns} className="min-w-0 flex-1 sm:w-64 sm:flex-none xl:w-48" />
        </div>
        {showChips && (
          <div className="order-last min-h-8 w-full xl:order-none xl:mr-auto xl:w-auto">
            {chipList.length > 0 && <Segments label="按状态筛选" value={badgeKey} onPick={(k) => { snapshotColumns(); setBadgeKey(badgeKey === k ? "all" : k) }} options={chipList} />}
          </div>
        )}
        {isAdmin && (
          <>
            <Button variant="outline" disabled={!nodes.length} onClick={() => setGrpOpen(true)}><Layers /> 分组</Button>
            <Button variant="outline" disabled={Boolean(refusal)} onClick={() => { regWin.sync(); setRegOpen(true) }} className="tnum"><Server /> 批量添加{regWin.left > 0 && ` · ${Math.ceil(regWin.left / 60)} 分`}</Button>
            <Button disabled={Boolean(refusal)} onClick={() => setAddOpen(true)}><Plus /> 添加节点</Button>
          </>
        )}
      </Flow>

      <Card variant="table">
        <DataGrid className={frozenCols ? "table-fixed" : ""} style={frozenCols ? { minWidth: frozenCols.w } : undefined} headRef={headRef} columns={
          <>
            {canOp && (
              <TableHead className="w-9 pr-0" style={colW(0)}>
                <input ref={masterCheck} type="checkbox" checked={selection === "all"} disabled={!visible.length} aria-label="全选当前列表节点" className="size-3.5 rounded accent-primary align-middle" onChange={(e) => {
                  pick(visIds, e.target.checked)
                }} />
              </TableHead>
            )}
            {isAdmin && <TableHead className="w-[86px] pr-1 whitespace-nowrap" style={colW(canOp ? 1 : 0)} title="拖动或手动输入编号调整默认排序，最上方为 1">排序</TableHead>}
            <TableHead className="w-[19%]" style={colW(offsetCol)}>
              {isAdmin && nodes.length > 1 ? (
                <button type="button" className="-mx-1 inline-flex items-center gap-1 rounded px-1 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none" title={groups.length ? "按分组名、再按名称排序" : "按名称排序"} onClick={() => (inNameOrder(drag.order) ? toast("已经是按名称排的顺序") : setAlphaAsk(true))}>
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
          </>
        }>
          {tableRows}
        </DataGrid>
        {!visible.length && <p className="py-10 text-center text-sm text-muted-foreground">{!nodes.length ? "还没有节点，右上角添加" : curBucket && byGroup.length ? `当前没有${curBucket.label}的节点` : "没有匹配的节点"}</p>}
      </Card>

      {canOp && chosenIds.length > 0 && (
        <Flow wrap role="region" aria-label="批量操作栏" gap={1.5} className="fixed inset-x-4 bottom-4 z-30 mx-auto w-fit max-w-full rounded-xl border bg-background/95 px-3 py-2 shadow-xl backdrop-blur-md animate-in fade-in slide-in-from-bottom-3 duration-150 dark:border-white/15">
          <span className="tnum px-1.5 text-xs font-medium">已选 {chosenIds.length} 台</span>
          <Button size="xs" variant="ghost" onClick={() => unpick()} title="取消选择" className="text-muted-foreground"><X className="size-3.5" /> 取消</Button>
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
          <MuteMenuPopover side="top" align="center" widthClass="w-40" includeCancel
            trigger={{ ...batchMute, disabled: batchRunning }}
            onSelect={(hrs) => void runBatch(
              { ids: chosenIds, action: "set_mute", mute_until: muteUntil(hrs) },
              hrs > 0 ? `已为 ${chosenIds.length} 台节点开启 ${hrs} 小时维护静默` : `已取消 ${chosenIds.length} 台节点的维护窗口`,
            )}
          />
          {isAdmin && (
            <>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("ping-bind")}><Link2 className="size-3.5" /> 绑定探测</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => void runBatch({ ids: chosenIds, action: "reprobe" }, `已触发 ${chosenIds.length} 台节点的 IP 原生归属与流媒体解锁重测`)}><Sparkles className="size-3.5" /> 重测 IP/解锁</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("billing")}><CreditCard className="size-3.5" /> 计费/币种</Button>
              <Button size="xs" variant="outline" disabled={batchRunning} onClick={() => setBatchDlg("ops-upgrade")}><ShieldCheck className="size-3.5" /> 滚动升级 Agent</Button>
              <Button size="xs" variant="destructive" disabled={batchRunning} onClick={() => setBatchDlg("delete")}><Trash2 className="size-3.5" /> 删除</Button>
            </>
          )}
        </Flow>
      )}

      {inspectNode && <FleetDetailDrawer nodeId={inspectNode.id} initialNode={inspectNode} nodes={nodes} site={site} onOpenOps={isAdmin ? (n) => { setInspectNode(null); setOpsTarget(n) } : undefined} onRefresh={refresh} onClose={() => setInspectNode(null)} />}
      {isAdmin && opsTarget && <OpsModal node={nodes.find((n) => n.id === opsTarget.id) ?? opsTarget} onClose={() => setOpsTarget(null)} />}
      {batchDlg === "ops-upgrade" && <BatchOpsUpgradeModal nodes={picked} onClose={closeBatch} onDone={refresh} />}
      {batchDlg === "ping-bind" && <BatchPingBindModal {...batchForm} />}
      {batchDlg === "group" && <BatchGroupModal nodes={nodes} {...batchForm} />}
      {batchDlg === "billing" && <BatchBillingModal {...batchForm} />}
      {batchDlg === "delete" && (
        <ConfirmDialog title={`批量删除 ${chosenIds.length} 台节点？`} description={`将删除「${pickedNames}」及其全部历史监控指标、流量记录与连接凭证，操作不可撤销。`} confirmLabel={batchRunning ? "删除中…" : `确认删除 (${chosenIds.length} 台)`} busy={batchRunning} onClose={closeBatch} onConfirm={() => void runBatch({ ids: chosenIds, action: "delete" }, `已批量删除 ${chosenIds.length} 台节点`)}>
          <UninstallSnippet heading="卸载各机器上的 agent" command={unCmd} platform={unPlat} onPlatformChange={setUnPlat} />
        </ConfirmDialog>
      )}
      {addOpen && <CreateNode onClose={() => setAddOpen(false)} onSaved={(id) => { scrollPendingRef.current = { id }; refresh() }} />}
      {editNode && <NodeForm node={editNode} nodes={nodes} onClose={() => setEditNode(null)} onSaved={(g) => focusNode(editNode.id, g)} />}
      {alphaAsk && <ConfirmDialog title="按名称重新排序？" description={`全部 ${nodes.length} 台节点将${groups.length ? "先按分组名、组内再按名称" : "按名称"}重排${groups.length ? "，未分组的排在最后" : ""}。当前的顺序会被替换，公开页同步变化；排序后 15 秒内可在提示里撤销。`} confirmLabel="排序" onClose={() => setAlphaAsk(false)} onConfirm={() => void doAlphaSort()} />}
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
