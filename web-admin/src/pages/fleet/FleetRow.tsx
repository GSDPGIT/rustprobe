import { createContext, memo, useCallback, useContext, useRef, useState } from "react"
import { flushSync } from "react-dom"
import { onWindow, slotObserver } from "../../../../web-shared/viewport"
import { Activity, Bell, Copy, Download, Pencil, Terminal, Trash2 } from "lucide-react"
import { buttonProps } from "@/components/ui/ActionButton"
import { Flow, Stack } from "@/components/ui/layout"
import { cellProps, rowProps } from "@/components/ui/DataGrid"
import { copy } from "@/components/FieldKit"
import { DragHandle } from "@/components/ReorderList"
import { CountryBadge } from "@/components/RegionFlag"
import { nameText, QuickFlagPicker } from "@/components/ScopePickers"
import { badgeProps } from "@/components/ui/StatusTag"
import { HintBubble } from "@/components/ui/HintBubble"
import { type Node, shortAddress, type Source, type UserRole } from "@/lib/controlClient"
import { bytes, cycleLabel, FOREVER, money, rate, uptime } from "@/lib/displayUnits"
import { levelTextClass, RowMuteButton } from "@/pages/fleet/fleetUi"

export interface FleetThresholds { warnAt: number; expiryDays: number; cpuWarn: number; memWarn: number; diskWarn: number; nowSec: number }
export type FleetRowAction = "inspect" | "ops" | "install" | "edit" | "delete"
export interface FleetRowHandlers {
  dragHandle: (id: number) => Pick<React.ComponentProps<"button">, "onPointerDown" | "onKeyDown">
  changeRank: (id: number, targetRank: number) => void
  triggerAction: (action: FleetRowAction, id: number) => void
  selectRow: (id: number, checked: boolean, shiftKey: boolean) => void
  applyMute: (id: number, hours: number) => void
  pinCountry: (id: number, countryPin: string) => void
}

export function fleetAccess(role: UserRole, refusal: string) {
  const isAdmin = role === "admin"
  return { isAdmin, canOp: isAdmin || role === "operator", refused: Boolean(refusal) }
}

type FleetAccess = ReturnType<typeof fleetAccess>
interface FleetView {
  totalCount: number
  thresholds: FleetThresholds
  filtering: boolean
  access: FleetAccess
  handlers: FleetRowHandlers
}

// Only real cells subscribe to thresholds and permissions. Placeholder
// rows retain their identity across settings reads and clock changes.
const ViewContext = createContext<FleetView | null>(null)
export const FleetPolicy = ViewContext.Provider

export const fleetRows = (rowClass: string) => ({
  plain: rowProps(rowClass),
  picked: rowProps(`${rowClass} bg-primary/[0.03] dark:bg-primary/[0.06]`),
})

interface FleetRowProps {
  node: Node
  rank: number
  selected: boolean
  appearance: ReturnType<typeof fleetRows>
  dragged?: true
  observe: ReturnType<typeof slotObserver> | null
}

type FleetRowModel = ReturnType<typeof buildRowModel>

const SOURCE_NOTE: Record<Source, string> = { manual: "手动填写", interface: "网卡地址", exit: "hub 看到的出口，不在节点网卡上（NAT 或代理）", connection: "hub 看到的连接地址" }

const usage = (used: number, total: number) => total > 0 ? (used / total) * 100 : 0

function highestDiskUsage(m: NonNullable<Node["metrics"]>) {
  const root = usage(m.disk_used, m.disk_total)
  if (root >= 100 || !m.disks?.length) return Math.min(100, root)
  return Math.min(100, m.disks.reduce((peak, d) => d.total > 0 ? Math.max(peak, usage(d.used, d.total)) : peak, root))
}

export const quotaToneClass = (n: Node, warnAt: number) =>
  n.traffic_limit <= 0 ? "" : n.month_used >= n.traffic_limit ? "text-over" : n.month_used * 100 >= n.traffic_limit * warnAt ? "text-near" : ""

// Offline rows expose network warnings, not the last hardware sample.
const liveMetrics = (n: Node) => n.online ? n.metrics : undefined

export function isNodeHighLoad(n: Node, { cpuWarn, memWarn, diskWarn }: FleetThresholds): boolean {
  const m = liveMetrics(n)
  if (!m) return false
  return m.cpu >= (cpuWarn || 90) || usage(m.mem_used, m.mem_total) >= (memWarn || 90) || highestDiskUsage(m) >= (diskWarn || 90)
}

const statuses = {
  offline: (n: Node) => !n.online,
  muted: (n: Node, t: FleetThresholds) => (n.mute_until ?? 0) > t.nowSec,
  load: isNodeHighLoad,
  traffic: (n: Node, t: FleetThresholds) => Boolean(quotaToneClass(n, t.warnAt)),
  expiring: (n: Node, t: FleetThresholds) => n.expires_in !== null && n.expires_in <= t.expiryDays,
  private: (n: Node) => !n.public,
}
const labels = { offline: "离线", muted: "维护中", load: "高负载", traffic: "流量预警", expiring: "即将到期", private: "不公开" }
export const ATTENTION_FILTERS = (Object.keys(statuses) as (keyof typeof statuses)[]).map(key => ({
  key, label: labels[key], match: statuses[key],
}))

// Summary and unfiltered chips share the same pass, including the disk scan.
export function summarizeFleet(nodes: Node[], t: FleetThresholds) {
  const stats = {
    offline: 0, private: 0, muted: 0, expiring: 0, load: 0, traffic: 0,
    rxRate: 0, txRate: 0, monthRx: 0, monthTx: 0, alerts: 0, expiryDays: t.expiryDays,
  }
  for (const node of nodes) {
    const muted = statuses.muted(node, t)
    const load = statuses.load(node, t)
    const over = statuses.traffic(node, t)
    if (!muted && (!node.online || over || load)) stats.alerts++
    if (statuses.offline(node)) stats.offline++
    if (statuses.private(node)) stats.private++
    if (statuses.expiring(node, t)) stats.expiring++
    if (muted) stats.muted++
    if (load) stats.load++
    if (over) stats.traffic++
    const sample = liveMetrics(node)
    stats.rxRate += sample?.net_rx ?? 0
    stats.txRate += sample?.net_tx ?? 0
    stats.monthRx += node.month_rx
    stats.monthTx += node.month_tx
  }
  return stats
}

function buildRowModel({ node: n, rank, selected }: FleetRowProps, view: FleetView) {
  const { thresholds: t, totalCount, filtering, access, handlers } = view
  const m = liveMetrics(n)
  const memCap = m?.mem_total || n.mem_total || 0
  const temp = m?.temp && m.temp > 0 ? Math.round(m.temp) : 0
  const muteLeft = (n.mute_until ?? 0) - t.nowSec
  const gpus = m?.gpus ?? []
  const cTotal = m?.containers_total ?? m?.containers?.length ?? 0
  const cRun = m?.containers_running ?? m?.containers?.reduce((count, c) => count + Number(c.state === "running"), 0) ?? 0

  const warnings: { text: string; tone: "crit" | "warn" }[] = []
  const badSvc = m?.services?.reduce((count, s) => count + Number(!s.ok), 0) ?? 0
  if (badSvc > 0) warnings.push({ text: `服务异常 ${badSvc}`, tone: "crit" })
  else if ((m?.oom_kills ?? 0) > 0) warnings.push({ text: `OOM ${m!.oom_kills}`, tone: "crit" })
  const smartBad = m?.smart?.find((s) => s.health === "crit" || s.health === "warn")
  if (smartBad) warnings.push({ text: smartBad.health === "crit" ? "SMART 危险" : "SMART 预警", tone: "crit" })
  if (n.rbl_hits?.length) warnings.push({ text: `RBL ${n.rbl_hits.length}`, tone: "crit" })
  if (n.net_diag === "ip_blocked") warnings.push({ text: "疑似被墙", tone: "warn" })
  else if (n.net_diag === "port_blocked") warnings.push({ text: "端口阻断", tone: "warn" })

  const expiryTone = n.expires_in === null ? "" : n.expires_in <= 0 ? "text-over font-medium" : n.expires_in <= t.expiryDays ? "text-near" : ""
  const expiryText = n.expires_at ? (n.expires_in !== null && n.expires_in < 0 ? `${n.expires_at}（已过期）` : n.expires_at) : FOREVER

  return {
    id: n.id, rank, totalCount, selected, name: n.name, country: n.country,
    countryAuto: n.country_auto ?? "", countryPinned: Boolean(n.country_pin), group: n.group ?? "", addresses: n.addresses ?? [],
    online: n.online, isPublic: n.public, notifyOn: Boolean(n.notify),
    mutedFor: muteLeft > 0 ? uptime(muteLeft) : "",
    offlineFor: !n.online && n.last_seen_ago !== null && n.last_seen_ago >= 60 ? uptime(n.last_seen_ago) : "",
    live: Boolean(m), cpuPct: m ? Math.round(m.cpu) : 0, memPct: m ? Math.round(usage(m.mem_used, memCap)) : 0,
    diskPct: m ? Math.round(highestDiskUsage(m)) : 0, tempText: temp > 0 ? `${temp}°C` : "",
    tempTone: temp >= 85 ? "text-over font-medium" : temp >= 72 ? "text-near" : "", stealWarn: (m?.cpu_steal ?? 0) >= 15,
    gpuTag: gpus.length ? `GPU ${Math.round(gpus.reduce((max, g) => Math.max(max, g.util), -Infinity))}%` : "",
    containerTag: cTotal > 0 ? `${cRun}/${cTotal}` : "", containerWarn: cTotal > 0 && cRun < cTotal, warnings,
    txRate: m ? rate(m.net_tx) : "0 B/s", rxRate: m ? rate(m.net_rx) : "0 B/s",
    usedText: bytes(n.month_used, undefined, n.traffic_base), quotaTone: quotaToneClass(n, t.warnAt),
    limitText: n.traffic_limit > 0 ? bytes(n.traffic_limit, undefined, n.traffic_base) : FOREVER,
    priceText: n.price > 0 ? money(n.price, n.currency) : "免费", cycleText: n.price > 0 ? cycleLabel(n.billing_cycle) : "",
    expiryText, expiryTone, filtering, access, handlers,
  }
}

type Addresses = FleetRowModel["addresses"]
const sameAddresses = (a: Addresses, b: Addresses) => a === b || (
  a.length === b.length && a.every(({ address, source }, i) => address === b[i].address && source === b[i].source)
)

// A single set of paths for the active fleet, including print/find mode.
// Rows only mount references, with the button's current color and size.
const symbols = { inspect: Activity, ops: Terminal, install: Download, edit: Pencil, delete: Trash2, copy: Copy }
export const fleetSymbols = (
  <svg aria-hidden="true" className="hidden">
    <defs>{Object.entries(symbols).map(([id, Icon]) => <Icon key={id} id={`fleet-${id}`} />)}</defs>
  </svg>
)
function glyph(id: keyof typeof symbols, className?: string) {
  return <svg aria-hidden="true" className={className} width="24" height="24" viewBox="0 0 24 24">
    <use href={`#fleet-${id}`} />
  </svg>
}

// A viewport jump can expose dozens of addresses. Keep a native copy
// button until the first hint request, then let Radix handle dismissal.
const copyIcon = glyph("copy", "size-3 shrink-0 opacity-0 transition-opacity group-hover:opacity-100")

function AddressAction({ address, source }: Addresses[number]) {
  const [hint, setHint] = useState<"keyboard" | "pointer" | "closed">()
  const button = {
    type: "button" as const,
    "aria-label": `复制 ${address}`,
    onClick: () => copy(address, `已复制 ${address}`),
    className: "tnum group inline-flex items-center gap-1 text-sm hover:text-foreground",
    children: <>{shortAddress(address)}{copyIcon}</>,
  }
  if (!hint) {
    return <button {...button} data-slot="tooltip-trigger" data-state="closed"
      onPointerMove={e => {
        if (e.pointerType !== "touch" && !e.buttons) {
          const mode = e.currentTarget === document.activeElement ? "keyboard" : "pointer"
          flushSync(() => setHint(mode))
        }
      }}
      onFocus={e => { if (e.currentTarget.matches(":focus-visible")) setHint("keyboard") }}
    />
  }
  return <HintBubble
    disableHoverableContent open={hint !== "closed"} onOpenChange={open => setHint(open ? "pointer" : "closed")}
    trigger={{ ...button, autoFocus: hint === "keyboard" }}
    content={{
      side: "right", sideOffset: 6, className: "max-w-xs",
      children: <>
        <div className="tnum">{address}</div>
        <div className="opacity-70">{SOURCE_NOTE[source]}，点击复制</div>
      </>,
    }}
  />
}

const missingValue = <span className="text-sm text-muted-foreground">—</span>
const IpColumn = memo(({ items }: { items: Addresses }) => items.length ? (
  <div className="flex w-fit flex-col gap-y-0.5">
    {items.map(item => <AddressAction key={item.address} {...item} />)}
  </div>
) : missingValue, (a, b) => sameAddresses(a.items, b.items))

function OrderInput({ id, rank, max, name, onCommit }: { id: number; rank: number; max: number; name: string; onCommit: (id: number, targetRank: number) => void }) {
  const [draft, setDraft] = useState<string | null>(null)
  const cancelled = useRef(false)

  const finish = (event: React.FocusEvent<HTMLInputElement>) => {
    setDraft(null)
    if (cancelled.current) return
    const parsed = Number.parseInt(event.currentTarget.value.trim(), 10)
    const next = Math.min(max, parsed)
    if (Number.isFinite(parsed) && next >= 1 && next !== rank) onCommit(id, next)
  }

  return (
    <input
      type="text" inputMode="numeric" pattern="[0-9]*" value={draft ?? String(rank)}
      aria-label={`${name} 排序编号（1-${max}）`} title={`默认排序编号 ${rank}（点击输入 1-${max} 后回车或失焦即可调整）`}
      onFocus={(e) => { cancelled.current = false; setDraft(String(rank)); e.currentTarget.select() }}
      onChange={(e) => setDraft(e.target.value.replace(/[^\d]/g, ""))}
      onKeyDown={(event) => {
        if (event.key !== "Enter" && event.key !== "Escape") return
        event.preventDefault()
        cancelled.current = event.key === "Escape"
        event.currentTarget.blur()
      }}
      onBlur={finish}
      className="tnum h-7 w-10 rounded-md border border-transparent bg-muted/60 px-1 text-center text-xs font-medium text-foreground transition-colors hover:border-border focus:border-primary focus:bg-background focus:ring-2 focus:ring-primary/20 focus:outline-none"
    />
  )
}

function rowEqual(a: FleetRowModel, b: FleetRowModel) {
  for (const key of Object.keys(a) as (keyof FleetRowModel)[]) {
    if (a[key] === b[key]) continue
    if (key === "addresses" && sameAddresses(a.addresses, b.addresses)) continue
    if (key !== "warnings") return false
  }
  return a.warnings.length === b.warnings.length && a.warnings.every(
    ({ text, tone }, i) => text === b.warnings[i].text && tone === b.warnings[i].tone,
  )
}

// Cache the previous frame only. Entries for renamed/removed nodes expire
// on the next scan, and measurements never cross a font or table change.
function widthScanner() {
  const ctx = document.createElement("canvas").getContext("2d")
  let family = ""
  let names = new Map<string, number>()
  let addresses = new Map<string, number>()
  return (rows: Node[]) => {
    const anchors = new Set<number>()
    if (!ctx) return anchors
    const font = getComputedStyle(document.body).fontFamily
    if (font !== family) {
      names.clear()
      addresses.clear()
      family = font
    }
    const widest = (weight: string, previous: Map<string, number>, scan: (visit: (text: string, id: number) => void) => void) => {
      ctx.font = `${weight}14px ${family}`
      const current = new Map<string, number>()
      let peak = 0, anchor = 0
      scan((text, id) => {
        if (current.has(text)) return
        const width = previous.get(text) ?? ctx.measureText(text).width
        current.set(text, width)
        if (width > peak) {
          peak = width
          anchor = id
        }
      })
      if (peak) anchors.add(anchor)
      return current
    }
    names = widest("500 ", names, visit => {
      for (const n of rows) visit(n.name.slice(n.name.lastIndexOf(" ") + 1) + n.country, n.id)
    })
    addresses = widest("", addresses, visit => {
      for (const n of rows) {
        for (const entry of n.addresses ?? []) visit(shortAddress(entry.address), n.id)
      }
    })
    return anchors
  }
}

// One observer per table keeps a jump in one synchronous commit. A table
// with variable-height rows must also measure its preceding boundary row.
// Compact slots reserve their full height. A small positive lead keeps
// incremental scrolling smooth without mounting two extra rows on jumps.
function tableSlots(top: number, bottom: number): ReturnType<typeof slotObserver> {
  type Visit = Parameters<ReturnType<typeof slotObserver>>[1]
  const pendingRows = new Map<Element, Visit>()
  const visibleRows = new Map<Element, Visit>()
  let previousY: number | undefined
  function revealJump() {
    const y = scrollY
    const from = previousY
    previousY = y
    const height = innerHeight
    if (from !== undefined && Math.abs(y - from) < height) return
    const body = pendingRows.keys().next().value?.closest("tbody")
    if (!body) return
    const start = -top, end = height + bottom
    // DOM sibling traversal avoids repeated indexing into a live collection
    // after table mutations. Read all geometry before committing new cells.
    const rows = body.rows
    let first = 0, limit = rows.length
    while (first < limit) {
      const at = (first + limit) >>> 1
      if (rows[at].getBoundingClientRect().bottom < start) first = at + 1
      else limit = at
    }
    // React applies these state updates together when the callback exits.
    // No temporary row arrays or per-jump visit maps are needed.
    flushSync(() => {
      for (const [row, visit] of visibleRows) {
        const box = row.getBoundingClientRect()
        if (box.bottom < start || box.top > end) visit(false, box.height)
      }
      for (let row: Element | null = rows.item(first); row; row = row.nextElementSibling) {
        if (row.getBoundingClientRect().top > end) break
        if (!row.firstElementChild) pendingRows.get(row)?.(true, 0)
      }
    })
  }

  const observe = slotObserver(top, flushSync, bottom, pendingRows, () => {
    // Don't read scrollY while mounting the table; the first scroll locates it.
    previousY = undefined
    return onWindow("scroll", revealJump, { passive: true })
  }, row => visibleRows.delete(row))

  return (row, visit) => {
    const update: Visit = (active, height) => {
      // Re-observation after print, search or a change of row type may
      // start with cells already mounted even for an offscreen row.
      if (active ? visibleRows.has(row) : !visibleRows.has(row) && !row.firstElementChild) return
      if (active) visibleRows.set(row, update)
      else visibleRows.delete(row)
      visit(active, height)
    }
    return observe(row, update)
  }
}

const compactSlots = tableSlots(4, 4)
const variableSlots = tableSlots(84, 8)
const compactHeight = 61
const rowHeight = (n: Node) => (n.metrics || (n.addresses?.length ?? 0) > 1) ? 81 : compactHeight

// Keep one screen for table auto-layout. Count the same reserved pixels
// as the offscreen slots, rather than treating every metrics row as compact.
export function createFleetWindow() {
  let measure: ReturnType<typeof widthScanner> | undefined
  return (nodes: Node[], height: number, ready: boolean) => {
    let budget = Math.max(15 * compactHeight, height)
    let eager = 0
    while (budget > 0 && eager < 24 && eager < nodes.length) {
      budget -= rowHeight(nodes[eager++])
    }
    const observe = nodes.some(n => rowHeight(n) !== compactHeight) ? variableSlots : compactSlots
    const anchors = ready ? (measure ??= widthScanner())(nodes) : null
    return (id: number, index: number) => index < eager || anchors?.has(id) ? null : observe
  }
}

// Keep the actual tr for hit testing, scroll targets and the complete order.
// Only mounted rows build the formatted model and interactive cells.
const placeholder = { "data-slot": "table-row", className: "border-b" }

export const FleetRow = memo(function FleetRow(props: FleetRowProps) {
  const { node, dragged, selected, observe, appearance } = props
  const [spacer, setSpacer] = useState<number | null>(0)
  const watch = useCallback((row: HTMLTableRowElement) => observe?.(row, (visible, height) => {
    if (visible) setSpacer(null)
    else if (row.firstElementChild && !row.matches(":focus-within") && !row.querySelector('[aria-expanded="true"]')) {
      setSpacer(height)
    }
  }), [observe])
  const mount = !observe || dragged || spacer === null
  // Offscreen slots only need their border and height, not a stacking
  // context, transitions or descendant selectors. Keep the same tr on entry.
  const attrs = !mount ? placeholder : selected ? appearance.picked : appearance.plain
  return (
    <tr {...attrs} ref={observe ? watch : undefined} data-id={node.id} data-dragging={dragged}
      data-selected={selected || undefined} aria-label={mount ? undefined : node.name}
      style={mount ? undefined : { height: spacer || rowHeight(node) }}>
      {mount && <MountedCells slot={props} />}
    </tr>
  )
})

function MountedCells({ slot }: { slot: FleetRowProps }) {
  const policy = useContext(ViewContext)!
  return <FleetCells row={buildRowModel(slot, policy)} />
}

// Identical actions share immutable elements. The owning cell resolves the
// current row, so a sort or live refresh never leaves a stale node callback.
const iconAction = buttonProps({ variant: "ghost", size: "icon" })

function action(key: FleetRowAction, label: string, disabled = false, title = label) {
  return <button {...iconAction} data-action={key} disabled={disabled} title={title} aria-label={label}>
    {glyph(key, key === "delete" ? "text-destructive" : undefined)}
  </button>
}
const inspect = action("inspect", "实时监控与硬件/容器抽屉")
const ops = action("ops", "安全轻运维", false, "安全轻运维 (Zero-Trust Ops)")
const offline = action("ops", "安全轻运维", true, "节点离线，无法执行实时轻运维")
const install = action("install", "安装 Agent")
const refused = action("install", "安装 Agent", true)
const edit = action("edit", "编辑节点")
const remove = action("delete", "删除节点")

// Resolve the fixed column variants once, not on every viewport entry.
const cells = {
  select: cellProps("w-9 pr-0"),
  order: cellProps("w-[86px] pr-1 whitespace-nowrap"),
  name: cellProps("whitespace-normal"),
  plain: cellProps(),
  metrics: cellProps("tnum"),
  traffic: cellProps("tnum text-sm whitespace-normal"),
  billing: cellProps("tnum text-sm"),
  actions: cellProps("text-right whitespace-nowrap"),
}

// Preserve the separate unit text run: joining it changes glyph placement.
function metricReading(title: string, label: string, warn = 80, crit = 92) {
  const prefix = <span className="text-muted-foreground">{label}</span>
  const star = <span className="ml-0.5 text-near">*</span>
  return (pct: number, note?: string) => (
    <span title={note || title}>
      {prefix}
      <span className={levelTextClass(pct, warn, crit, true)}>{pct}%</span>
      {note && star}
    </span>
  )
}

const cpu = metricReading("CPU 使用率", "C ", 75, 90)
const memory = metricReading("内存使用率", "M ")
const disk = metricReading("磁盘最高使用率", "D ")

// Resolve static badge and cell styles once, outside the row mount path.
const maintenance = badgeProps("outline", "border-cyan-500/40 bg-cyan-500/10 font-normal text-cyan-700 dark:text-cyan-300")
const onlineBadge = <span {...badgeProps("default", "font-normal")}>在线</span>
const offlineBadge = <span {...badgeProps("secondary", "font-normal")}>离线</span>
const privateBadge = <span {...badgeProps("outline", "font-normal")}>不公开</span>

const FleetCells = memo(function FleetCells({ row }: { row: FleetRowModel }) {
  const { canOp, isAdmin, refused: blocked } = row.access
  const warnings = row.warnings.map(({ text, tone }) => {
    const size = row.live ? "px-1" : "px-1.5 py-0.5"
    const color = tone === "crit" ? "bg-over/15 text-over" : "bg-near/15 text-near"
    return <span key={text} className={`rounded ${size} text-[10px] font-medium ${color}`}>{text}</span>
  })
  return (
    <>
      {canOp && (
        <td {...cells.select}>
          <input type="checkbox" checked={row.selected} aria-label={`选择 ${row.name}`} onChange={() => {}} onClick={(e) => row.handlers.selectRow(row.id, e.currentTarget.checked, e.shiftKey)} className="size-3.5 rounded accent-primary align-middle" />
        </td>
      )}
      {isAdmin && (
        <td {...cells.order}>
          <Flow gap={1}>
            <DragHandle {...row.handlers.dragHandle(row.id)} name={row.name} disabled={row.filtering} title={row.filtering ? "清空搜索和筛选后可拖动排序（可直接改右侧编号）" : "按住拖动调整默认排序"} />
            <OrderInput id={row.id} rank={row.rank} max={row.totalCount} name={row.name} onCommit={row.handlers.changeRank} />
          </Flow>
        </td>
      )}
      <td {...cells.name}>
        <div className="min-w-24">
          <div className="font-medium text-balance break-keep">
            {nameText(row.name)}{(row.country || isAdmin) && "\u2007"}
            {isAdmin ? <QuickFlagPicker code={row.country} pinned={row.countryPinned} auto={row.countryAuto} onPick={(pin) => row.handlers.pinCountry(row.id, pin)} /> : row.country && <CountryBadge code={row.country} pinned={row.countryPinned} />}
          </div>
          {(row.group || row.notifyOn) && (
            <Flow gap={1.5} className="mt-0.5 text-xs text-muted-foreground">
              {row.group && <span className="text-balance">{row.group}</span>}
              {row.notifyOn && <span title="已开启离线与资源告警" className="inline-flex items-center"><Bell className="size-3 opacity-70" /></span>}
            </Flow>
          )}
        </div>
      </td>
      <td {...cells.plain}><IpColumn items={row.addresses} /></td>
      <td {...cells.plain}>
        <Flow column gap={1} className="w-fit min-w-14">
          {row.mutedFor ? <span {...maintenance} title={`计划维护中，剩余 ${row.mutedFor}`}>维护中</span> : row.online ? onlineBadge : offlineBadge}
          {!row.isPublic && privateBadge}
          {(row.mutedFor || row.offlineFor) && <div className="flex w-14 justify-center"><span className={`tnum text-xs whitespace-nowrap ${row.mutedFor ? "text-cyan-700 dark:text-cyan-300" : "text-muted-foreground"}`}>{row.mutedFor || row.offlineFor}</span></div>}
        </Flow>
      </td>
      <td {...cells.metrics}>
        {row.live ? (
          <Stack space={1}>
            <Flow wrap gap={0} className="gap-x-2.5 gap-y-0.5 text-xs">
              {cpu(row.cpuPct, row.stealWarn ? "CPU 使用率（存在较高超售 Steal，点击右侧监控查看明细）" : undefined)}
              {memory(row.memPct)}
              {disk(row.diskPct)}
              {row.tempText && <span title="CPU / SoC 温度" className={row.tempTone || "text-muted-foreground"}>{row.tempText}</span>}
            </Flow>
            <Flow wrap gap={0} className="gap-x-2 gap-y-0.5 text-[11px] whitespace-nowrap text-muted-foreground">
              <span>↑ {row.txRate}</span><span>↓ {row.rxRate}</span>
              {row.gpuTag && <span className="rounded bg-violet-500/10 px-1 text-[10px] text-violet-700 dark:text-violet-300">{row.gpuTag}</span>}
              {row.containerTag && <span className={`rounded px-1 text-[10px] ${row.containerWarn ? "bg-near/15 font-medium text-near" : "bg-muted text-muted-foreground"}`} title="运行中容器 / 总容器数">🐳 {row.containerTag}</span>}
              {warnings}
            </Flow>
          </Stack>
        ) : warnings.length ? (
          <Flow wrap gap={1}>{warnings}</Flow>
        ) : missingValue}
      </td>
      <td {...cells.traffic}><span className={`whitespace-nowrap ${row.quotaTone}`}>{row.usedText}</span> <span className="whitespace-nowrap text-muted-foreground">/ {row.limitText}</span></td>
      <td {...cells.billing}>
        <div className="whitespace-nowrap">{row.priceText}{row.cycleText && <span className="ml-0.5 text-xs text-muted-foreground">/{row.cycleText}</span>}</div>
        <div className={`text-xs whitespace-nowrap ${row.expiryTone || "text-muted-foreground"}`}>{row.expiryText}</div>
      </td>
      <td {...cells.actions} onClick={event => {
        const button = (event.target as Element).closest<HTMLButtonElement>("button[data-action]")
        if (button && !button.disabled && event.currentTarget.contains(button)) {
          row.handlers.triggerAction(button.dataset.action as FleetRowAction, row.id)
        }
      }}>
        {inspect}
        {isAdmin && (row.online ? ops : offline)}
        {canOp && <RowMuteButton muted={Boolean(row.mutedFor)} onPick={(hrs) => row.handlers.applyMute(row.id, hrs)} />}
        {isAdmin && (blocked ? refused : install)}
        {isAdmin && edit}
        {isAdmin && remove}
      </td>
    </>
  )
}, (before, after) => rowEqual(before.row, after.row))
