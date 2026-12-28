import { Inline, Action, Flow, MatrixTable, Columns, surfaceBox, stack } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import { useCallback, useEffect, useState } from "@/lib/lifetime"
import { useWindowedRow } from "@/lib/useWindowedRow"
import { slotObserver, watchFullDocument } from "../../../web-shared/viewport"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { BillingBadges, nodeHeading, compactSignals, RemarkPills, RouteUnlockPills } from "@/components/NodeSignals"
import { IconArrowDown, IconArrowUp, IconChevronDown, IconChevronRight, IconShare, IconSort, OsIcon } from "@/components/Glyphs"
import { LazyLatencyPanel } from "@/components/LazyLatencyPanel"
import { resourceBars } from "@/components/MiniBar"
import { cn } from "@/lib/classNames"
import { liveMetrics, baseOf, bytes, compactRate, cpuName, cycle, deployed, distroShort, expiresIn, isInMaintenance, money, osName, pair, diskRate, remainingValue, shortMoney, shortUptime, sinceSeen, uptime, type FleetOrder } from "@/lib/readings"
import { MountCoverage } from "@/components/MountCoverage"
import { useI18n } from "@/lib/i18n"

type SortField = Exclude<FleetOrder, "expiry" | "default">

const TABLE_WINDOW_THRESHOLD = 80
const TABLE_EAGER_ROWS = 28
const TABLE_PLACEHOLDER_STYLE = { height: "44px", contain: "layout style" } as const
const observeTableRow = slotObserver(84)

export function FleetTable({ nodes, sortBy, sortAsc, onSortByChange, showBilling, targetCurrency, onOpen, onShare, onWarmDetail }: {
  nodes: Node[]; showBilling: boolean; targetCurrency: TargetCurrency
  sortBy: FleetOrder; sortAsc: boolean; onSortByChange: (column: SortField) => void
  onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
}) {
  const { lang, t } = useI18n()
  const [fullDoc, setFullDoc] = useState(false)
  const isEn = lang.startsWith("en"), isJa = lang.startsWith("ja")

  // The dashboard already applied the active toolbar or column sort.
  const large = nodes.length > TABLE_WINDOW_THRESHOLD && typeof IntersectionObserver !== "undefined"
  useEffect(function syncFullTable() {
    if (large) return watchFullDocument(setFullDoc)
    setFullDoc(false)
  }, [large])
  const observer = large && !fullDoc ? observeTableRow : null
  const DirectionIcon = sortAsc ? IconArrowUp : IconArrowDown

  const columns: [SortField | null, string, string?][] = [
    ["name", isEn ? "Node" : isJa ? "ノード" : "节点", "pl-3.5"],
    [null, "OS", "max-lg:hidden"],
    ["uptime", t("sortUptime"), "max-md:hidden"],
    ["load", t("loadLabel"), "max-xl:hidden"],
    ["speed", `${t("sortSpeed")} ↓|↑`],
    ["cpu", "CPU", "w-24"],
    ["mem", t("mem"), "w-24"],
    ["disk", t("storage"), "w-24 max-sm:hidden"],
    ["traffic", t("monthTraffic"), "w-32"],
    ["sla", t("sortSla"), "max-lg:hidden"],
  ]
  if (showBilling) columns.push(["value", t("sortValue"), "pr-3.5 text-right"])
  const headers = columns.map(([col, label, cls]) => col === null
    ? <th key="os" className={cn("px-2 py-2.5 text-left text-[11px] font-semibold text-muted-foreground", cls)}>{label}</th>
    : <th key={col} scope="col" aria-sort={sortBy === col ? (sortAsc ? "ascending" : "descending") : undefined}
        className={cn("px-2.5 text-left text-[11px] font-semibold tracking-wide text-muted-foreground", cls)}>
        <Action onClick={() => onSortByChange(col)}
          className={cn("block w-full cursor-pointer py-2.5 select-none hover:text-foreground", col === "value" ? "text-right" : "text-left")}>
          <Inline>{label}{sortBy === col ? <DirectionIcon className="size-3 text-brand" /> : <IconSort className="size-3 opacity-45" />}</Inline>
        </Action>
      </th>)

  return surfaceBox({ className: "overflow-x-auto" },
    <MatrixTable wide columns={headers}>
      {nodes.map((node, index) => (
        <FleetTableRow key={node.id} node={node} eager={index < TABLE_EAGER_ROWS} observer={observer} spanCount={columns.length} showBilling={showBilling} targetCurrency={targetCurrency}
          isEn={isEn} isJa={isJa} onOpen={onOpen} onShare={onShare} onWarmDetail={onWarmDetail} />
      ))}
    </MatrixTable>,
  )
}

const cellSpacing = { os: "px-2 py-2 text-muted-foreground max-lg:hidden", first: "py-2 pr-2 pl-3.5", last: "py-2 pr-3.5 pl-2 text-right" }
const reading = (className: string, value: preact.ComponentChildren) =>
  <td className={cn("tnum px-2.5 py-2", className)}>{value}</td>

const FleetTableRow = memo(function FleetTableRow({ node, eager, observer, spanCount, showBilling, targetCurrency, isEn, isJa, onOpen, onShare, onWarmDetail }: {
  node: Node; eager: boolean; observer: ReturnType<typeof slotObserver> | null; spanCount: number; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean
  onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
}) {
  const [expanded, setExpanded] = useState<boolean>(false)
  const toggle = useCallback(() => setExpanded(previous => !previous), [])
  const { mounted, rowProps } = useWindowedRow<HTMLTableRowElement>(eager, observer, toggle)
  if (!mounted && !expanded) {
    return <><tr {...rowProps} data-node-slot={node.id} style={TABLE_PLACEHOLDER_STYLE} aria-label={node.name} aria-expanded={false}>
      <td colSpan={spanCount} style={TABLE_PLACEHOLDER_STYLE} />
    </tr></>
  }
  const live = liveMetrics(node), active = deployed(node), muted = isInMaintenance(node)
  const bars = resourceBars(node, live)

  const content = (
    <>
      <tr {...rowProps} data-node-slot={node.id} aria-expanded={expanded} onPointerEnter={onWarmDetail}
        className={cn("cursor-pointer transition-colors hover:bg-accent/55", !node.online && active && (muted ? "bg-maint/[0.03]" : "bg-danger/[0.03]"), expanded && "bg-accent/40")}>
        <td className={cellSpacing.first}>
          <Flow>
            <span className="text-muted-foreground">{expanded ? <IconChevronDown className="size-3.5" /> : <IconChevronRight className="size-3.5" />}</span>
            <span className={cn("size-2 shrink-0 rounded-full", muted ? "bg-maint" : node.online ? "bg-online dot-pulse" : active ? "bg-danger" : "bg-muted-foreground/40")} />
            {nodeHeading(node, "max-w-44 truncate font-medium text-foreground", true)}
            {compactSignals(node, live?.temp)}
          </Flow>
        </td>
        <td className={cellSpacing.os}>
          <Inline gap={1.5}><OsIcon os={node.os} /><span className="max-w-24 truncate">{distroShort(node.os) || "—"}</span></Inline>
        </td>
        {reading("text-muted-foreground max-md:hidden", muted ? <span className="font-medium text-maint">{isEn ? "Maint" : isJa ? "保守" : "维护中"}</span>
            : node.online ? (live ? shortUptime(live.uptime) : "—")
            : <span className="text-danger">{isEn ? "Offline" : isJa ? "オフライン" : "离线"}</span>)}
        {reading("text-muted-foreground max-xl:hidden", live ? live.load[0].toFixed(2) : "—")}
        {reading("font-medium whitespace-nowrap", live ? <span><span className="text-online">{compactRate(live.net_rx)}</span><span className="mx-1 text-muted-foreground/50">|</span><span className="text-brand">{compactRate(live.net_tx)}</span></span>
            : <span className="text-muted-foreground">— | —</span>)}
        <td className="px-2 py-2">{bars.cpu}</td>
        <td className="px-2 py-2">{bars.memory}</td>
        <td className="px-2 py-2 max-sm:hidden">{bars.disk}</td>
        <td className="px-2 py-2">{bars.traffic}</td>
        {reading("max-lg:hidden", node.sla_30d != null
            ? <span className={cn("font-medium", node.sla_30d >= 99 ? "text-online" : node.sla_30d >= 95 ? "text-warn" : "text-danger")}>{node.sla_30d.toFixed(2)}%</span>
            : <span className="text-muted-foreground">—</span>)}
        {showBilling && <td className={cellSpacing.last}><BillingBadges node={node} targetCurrency={targetCurrency} compact /></td>}
      </tr>
      {expanded && <tr className="bg-muted/25">
        <td colSpan={spanCount} className="px-5 py-3.5">
          <ExpandedFleetDrawer node={node} showBilling={showBilling} targetCurrency={targetCurrency}
            isEn={isEn} isJa={isJa} onOpen={() => onOpen(node.id)} onShare={() => onShare(node)} />
        </td>
      </tr>}
    </>
  )
  return content
})

function ExpandedFleetDrawer({ node, showBilling, targetCurrency, isEn, isJa, onOpen, onShare }: {
  node: Node; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean; onOpen: () => void; onShare: () => void
}) {
  const live = liveMetrics(node), unitBase = baseOf(node), expiryDays = expiresIn(node)
  const residual = remainingValue(node, targetCurrency, expiryDays), offlineSecs = sinceSeen(node)
  const pick = (en: string, ja: string, zh: string) => (isEn ? en : isJa ? ja : zh)

  const specCells: { label: string; value: string }[] = [
    { label: pick("CPU: ", "CPU：", "CPU 遥测："), value: live ? `${live.cpu.toFixed(1)}%${live.cpu_steal !== undefined ? ` · Steal ${live.cpu_steal.toFixed(1)}%` : ""}${live.cpu_iowait !== undefined ? ` · IOwait ${live.cpu_iowait.toFixed(1)}%` : ""}` : "—" },
    { label: pick("Memory: ", "メモリ：", "内存 / 缓存："), value: live && live.mem_total > 0 ? `${pair(live.mem_used, live.mem_total)}${live.mem_cached ? ` (${isEn ? "cache" : "缓存"} ${bytes(live.mem_cached)})` : ""}` : node.mem_total > 0 ? bytes(node.mem_total) : "—" },
    live && (live.disk_read !== undefined || live.disk_write !== undefined)
      ? { label: pick("Disk I/O: ", "ディスク I/O：", "磁盘读写："), value: `R ${diskRate(live.disk_read)} · W ${diskRate(live.disk_write)}` }
      : { label: pick("Storage: ", "ディスク容量：", "存储空间："), value: live && live.disk_total > 0 ? pair(live.disk_used, live.disk_total) : node.disk_total > 0 ? bytes(node.disk_total) : "—" },
    { label: pick("Sockets: ", "接続/プロセス：", "连接 / 进程："), value: live ? `TCP ${live.tcp} · UDP ${live.udp} · ${live.procs} procs` : "—" },
    { label: pick("Today: ", "本日：", "今日流量："), value: `↓ ${bytes(node.day_rx, undefined, unitBase)} · ↑ ${bytes(node.day_tx, undefined, unitBase)}` },
    { label: pick("All-time: ", "累計：", "累计总流量："), value: `↓ ${bytes(node.total_rx, undefined, unitBase)} · ↑ ${bytes(node.total_tx, undefined, unitBase)}` },
    { label: node.online ? pick("Uptime: ", "稼働：", "持续在线：") : pick("Offline: ", "停止：", "离线时长："), value: `${node.online ? (live ? uptime(live.uptime) : "—") : offlineSecs >= 60 ? uptime(offlineSecs) : isEn ? "just now" : "刚刚"}${node.traffic_reset_day > 0 ? (isEn ? ` · Reset day ${node.traffic_reset_day}` : ` · 每月 ${node.traffic_reset_day} 日重置`) : ""}` },
    ...(showBilling ? [{ label: pick("Plan: ", "プラン：", "账单详情："), value: `${node.price > 0 ? `${money(node.price, node.currency)} / ${cycle(node.billing_cycle)}` : isEn ? "Free" : "免费"}${residual !== null && residual > 0 ? ` · ${isEn ? "Rem" : "剩"} ${shortMoney(residual, targetCurrency)}` : ""}${expiryDays !== null ? ` (${expiryDays < 0 ? `${-expiryDays}d overdue` : `${expiryDays}d`})` : ""}` }] : []),
  ]

  return stack({ space: 3, className: "text-xs" },
    <Flow wrap split>
      <Flow wrap>
        <span className="font-semibold text-foreground">{node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}C` : `${node.cpu_cores}C CPU`}</span><span className="text-muted-foreground">·</span>
        <span className="text-muted-foreground">{[osName(node.os), node.kernel, node.virt !== "none" && node.virt, node.arch].filter(Boolean).join(" / ")}</span>
        <RemarkPills node={node} />{live && <RouteUnlockPills routes={live.routes} unlocks={live.unlocks} />}
      </Flow>
      <Flow>
        <Action layout="compact" onClick={(ev) => { ev.stopPropagation(); onShare() }}
          className="border bg-card px-2.5 py-1 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
          <IconShare className="size-3.5 text-brand" />{pick("Share Card", "共有カード", "分享 / 出鸡卡")}
        </Action>
        <Action layout="compact" onClick={(ev) => { ev.stopPropagation(); onOpen() }}
          className="bg-primary px-3 py-1 text-xs font-medium text-primary-foreground shadow-2xs transition-opacity hover:opacity-90">
          {pick("Full Telemetry →", "詳細を開く →", "进入完整详情 →")}
        </Action>
      </Flow>
    </Flow>,
    <Columns gap={0} className="tnum gap-x-6 gap-y-1.5 lg:grid-cols-4">
      {specCells.map((cell) => <div key={cell.label}><span className="text-muted-foreground">{cell.label}</span>{cell.value}</div>)}
    </Columns>,
    live?.disks && live.disks.length > 0 && (
      <Flow wrap align="stretch" className="pt-1">
        <MountCoverage shown={live.disks.length} count={live.disk_mount_count} />
        {live.disks.map((part) => (
          <Inline key={part.mount} numeric gap={1.5} className="rounded-md border bg-card px-2 py-0.5 text-[11px]">
            <span className="font-medium text-foreground">{part.mount}</span>
            <span className="text-muted-foreground">({part.fs})</span>
            <span>{pair(part.used, part.total)}</span>
          </Inline>
        ))}
      </Flow>
    ),
    <LazyLatencyPanel nodeId={node.id} />,
  )
}
