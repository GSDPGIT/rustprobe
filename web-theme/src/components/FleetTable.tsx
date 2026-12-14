import { Cluster, Columns, Row, Stack, Toolbar } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import { useMemo, useState } from "preact/hooks"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { BillingBadges, CountryFlag, EdgeTelemetryPills, RemarkPills, RouteUnlockPills, TempBadge, WorkloadBadges } from "@/components/NodeSignals"
import { IconChevronDown, IconChevronRight, IconShare, IconSort, OsIcon } from "@/components/Glyphs"
import { LazyLatencyPanel } from "@/components/LazyLatencyPanel"
import { MiniBar } from "@/components/MiniBar"
import { cn } from "@/lib/classNames"
import {
  baseOf, bytes, compactBytes, compactRate, cpuName, cycle, deployed, distroShort, expiresIn, FOREVER,
  isInMaintenance, money, monthUsage, osName, pair, percent, rate, remainingValue, shortMoney, shortUptime, sinceSeen, uptime, useLiveRates,
} from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

type SortField = "default" | "name" | "uptime" | "load" | "speed" | "cpu" | "mem" | "disk" | "traffic" | "sla" | "value"

function sortScore(node: Node, field: SortField, currency: TargetCurrency): number {
  const m = node.online ? node.metrics : null
  switch (field) {
    case "uptime": return m?.uptime ?? -1
    case "load": return m?.load[0] ?? -1
    case "speed": return m ? m.net_rx + m.net_tx : -1
    case "cpu": return m?.cpu ?? -1
    case "mem": return m ? percent(m.mem_used, m.mem_total) : -1
    case "disk": return m ? percent(m.disk_used, m.disk_total) : -1
    case "traffic": return node.traffic_limit > 0 ? percent(monthUsage(node), node.traffic_limit) : monthUsage(node) / 1e12
    case "sla": return node.sla_30d ?? -1
    case "value": return remainingValue(node, currency) ?? -1
    default: return 0
  }
}

export function FleetTable({ nodes, showBilling, targetCurrency, onOpen, onShare, onWarmDetail }: {
  nodes: Node[]; showBilling: boolean; targetCurrency: TargetCurrency
  onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
}) {
  const { lang, t } = useI18n()
  const fx = useLiveRates()
  const [sortCol, setSortCol] = useState<SortField>("default")
  const [descending, setDescending] = useState(true)
  const isEn = lang.startsWith("en"), isJa = lang.startsWith("ja")

  const toggleSort = (col: SortField) => {
    if (sortCol === col) setDescending((v) => !v)
    else { setSortCol(col); setDescending(col !== "name") }
  }

  const ordered = useMemo(() => {
    if (sortCol === "default") return nodes
    const dir = descending ? -1 : 1
    if (sortCol === "name") return [...nodes].sort((a, b) => a.name.localeCompare(b.name, "zh-CN") * dir)
    return nodes.map((node) => ({ node, score: sortScore(node, sortCol, targetCurrency) }))
      .sort((a, b) => (a.score - b.score) * dir)
      .map(({ node }) => node)
  }, [nodes, sortCol, descending, targetCurrency, fx.updatedAt])

  const th = (col: SortField, label: string, cls?: string) => (
    <th scope="col" onClick={() => toggleSort(col)}
      className={cn("cursor-pointer px-2.5 py-2.5 text-left text-[11px] font-semibold tracking-wide text-muted-foreground select-none hover:text-foreground", cls)}>
      <span className="inline-flex items-center gap-1">{label}<IconSort className={cn("size-3 opacity-45", sortCol === col && "text-brand opacity-100")} /></span>
    </th>
  )

  const spanCount = showBilling ? 11 : 10
  return (
    <div className="surface overflow-x-auto">
      <table className="w-full min-w-[780px] border-collapse text-xs">
        <thead>
          <tr className="border-b border-border/80 bg-muted/35">
            {th("name", isEn ? "Node" : isJa ? "ノード" : "节点", "pl-3.5")}
            <th className="px-2 py-2.5 text-left text-[11px] font-semibold text-muted-foreground max-lg:hidden">OS</th>
            {th("uptime", t("online"), "max-md:hidden")}
            {th("load", t("loadLabel"), "max-xl:hidden")}
            {th("speed", `${t("sortSpeed")} ↓|↑`)}
            {th("cpu", "CPU", "w-24")}
            {th("mem", t("mem"), "w-24")}
            {th("disk", t("storage"), "w-24 max-sm:hidden")}
            {th("traffic", t("monthTraffic"), "w-32")}
            {th("sla", "30d SLA", "max-lg:hidden")}
            {showBilling && th("value", t("sortValue"), "pr-3.5 text-right")}
          </tr>
        </thead>
        <tbody className="divide-y divide-border/60">
          {ordered.map((node) => (
            <FleetTableRow key={node.id} node={node} spanCount={spanCount} showBilling={showBilling} targetCurrency={targetCurrency}
              isEn={isEn} isJa={isJa} onOpen={onOpen} onShare={onShare} onWarmDetail={onWarmDetail} />
          ))}
        </tbody>
      </table>
    </div>
  )
}

const FleetTableRow = memo(function FleetTableRow({ node, spanCount, showBilling, targetCurrency, isEn, isJa, onOpen, onShare, onWarmDetail }: {
  node: Node; spanCount: number; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean
  onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
}) {
  const [open, setOpen] = useState(false)
  const live = node.online ? node.metrics : null, active = deployed(node), muted = isInMaintenance(node)
  const unitBase = baseOf(node), usedTraffic = monthUsage(node)
  const memRatio = live ? percent(live.mem_used, live.mem_total) : null
  const cacheRatio = live?.mem_cached ? percent(live.mem_cached, live.mem_total) : null
  const toggle = () => setOpen((v) => !v)

  return (
    <>
      <tr tabIndex={0} aria-expanded={open} onPointerEnter={onWarmDetail} onClick={toggle}
        onKeyDown={(ev) => (ev.key === "Enter" || ev.key === " ") && (ev.preventDefault(), toggle())}
        className={cn("cursor-pointer transition-colors hover:bg-accent/55", !node.online && active && (muted ? "bg-maint/[0.03]" : "bg-danger/[0.03]"), open && "bg-accent/40")}>
        <td className="py-2 pr-2 pl-3.5">
          <Row>
            <span className="text-muted-foreground">{open ? <IconChevronDown className="size-3.5" /> : <IconChevronRight className="size-3.5" />}</span>
            <span className={cn("size-2 shrink-0 rounded-full", muted ? "bg-maint" : node.online ? "bg-online dot-pulse" : active ? "bg-danger" : "bg-muted-foreground/40")} />
            <CountryFlag code={node.country} />
            <span className="max-w-44 truncate font-medium text-foreground" title={node.name}>{node.name}</span>
            <WorkloadBadges node={node} compact /><EdgeTelemetryPills node={node} compact />
            {live?.temp && <TempBadge temp={live.temp} />}
          </Row>
        </td>
        <td className="px-2 py-2 text-muted-foreground max-lg:hidden">
          <span className="inline-flex items-center gap-1.5"><OsIcon os={node.os} /><span className="max-w-24 truncate">{distroShort(node.os) || "—"}</span></span>
        </td>
        <td className="tnum px-2.5 py-2 text-muted-foreground max-md:hidden">
          {muted ? <span className="font-medium text-maint">{isEn ? "Maint" : isJa ? "保守" : "维护中"}</span>
            : node.online ? (live ? shortUptime(live.uptime) : "—")
            : <span className="text-danger">{isEn ? "Offline" : isJa ? "オフライン" : "离线"}</span>}
        </td>
        <td className="tnum px-2.5 py-2 text-muted-foreground max-xl:hidden">{live ? live.load[0].toFixed(2) : "—"}</td>
        <td className="tnum px-2.5 py-2 font-medium whitespace-nowrap">
          {live ? <span><span className="text-online">{compactRate(live.net_rx)}</span><span className="mx-1 text-muted-foreground/50">|</span><span className="text-brand">{compactRate(live.net_tx)}</span></span>
            : <span className="text-muted-foreground">— | —</span>}
        </td>
        <td className="px-2 py-2"><MiniBar pct={live ? live.cpu : null} /></td>
        <td className="px-2 py-2"><MiniBar pct={memRatio} secondaryPct={cacheRatio} tooltip={live ? `${bytes(live.mem_used)}${live.mem_cached ? ` (+${bytes(live.mem_cached)})` : ""} / ${bytes(live.mem_total)}` : undefined} /></td>
        <td className="px-2 py-2 max-sm:hidden"><MiniBar pct={live ? percent(live.disk_used, live.disk_total) : null} /></td>
        <td className="px-2 py-2"><MiniBar pct={node.traffic_limit > 0 ? percent(usedTraffic, node.traffic_limit) : null} label={`${compactBytes(usedTraffic, unitBase)} / ${node.traffic_limit > 0 ? compactBytes(node.traffic_limit, unitBase) : FOREVER}`} /></td>
        <td className="tnum px-2.5 py-2 max-lg:hidden">
          {node.sla_30d != null
            ? <span className={cn("font-medium", node.sla_30d >= 99 ? "text-online" : node.sla_30d >= 95 ? "text-warn" : "text-danger")}>{node.sla_30d.toFixed(2)}%</span>
            : <span className="text-muted-foreground">—</span>}
        </td>
        {showBilling && <td className="py-2 pr-3.5 pl-2 text-right"><BillingBadges node={node} targetCurrency={targetCurrency} compact /></td>}
      </tr>
      {open && (
        <tr className="bg-muted/25">
          <td colSpan={spanCount} className="px-5 py-3.5">
            <ExpandedFleetDrawer node={node} showBilling={showBilling} targetCurrency={targetCurrency} isEn={isEn} isJa={isJa} onOpen={() => onOpen(node.id)} onShare={() => onShare(node)} />
          </td>
        </tr>
      )}
    </>
  )
})

function ExpandedFleetDrawer({ node, showBilling, targetCurrency, isEn, isJa, onOpen, onShare }: {
  node: Node; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean; onOpen: () => void; onShare: () => void
}) {
  const live = node.online ? node.metrics : null, unitBase = baseOf(node), expiryDays = expiresIn(node)
  const residual = remainingValue(node, targetCurrency), offlineSecs = sinceSeen(node)
  const pick = (en: string, ja: string, zh: string) => (isEn ? en : isJa ? ja : zh)

  const specCells: { label: string; value: string }[] = [
    { label: pick("CPU: ", "CPU：", "CPU 遥测："), value: live ? `${live.cpu.toFixed(1)}%${live.cpu_steal !== undefined ? ` · Steal ${live.cpu_steal.toFixed(1)}%` : ""}${live.cpu_iowait !== undefined ? ` · IOwait ${live.cpu_iowait.toFixed(1)}%` : ""}` : "—" },
    { label: pick("Memory: ", "メモリ：", "内存 / 缓存："), value: live ? `${pair(live.mem_used, live.mem_total)}${live.mem_cached ? ` (${isEn ? "cache" : "缓存"} ${bytes(live.mem_cached)})` : ""}` : bytes(node.mem_total) },
    { label: pick("Disk I/O: ", "ディスク：", "磁盘读写："), value: live && (live.disk_read !== undefined || live.disk_write !== undefined) ? `R ${rate(live.disk_read ?? 0)} · W ${rate(live.disk_write ?? 0)}` : live ? pair(live.disk_used, live.disk_total) : bytes(node.disk_total) },
    { label: pick("Sockets: ", "接続/プロセス：", "连接 / 进程："), value: live ? `TCP ${live.tcp} · UDP ${live.udp} · ${live.procs} procs` : "—" },
    { label: pick("Today: ", "本日：", "今日流量："), value: `↓ ${bytes(node.day_rx, undefined, unitBase)} · ↑ ${bytes(node.day_tx, undefined, unitBase)}` },
    { label: pick("All-time: ", "累計：", "累计总流量："), value: `↓ ${bytes(node.total_rx, undefined, unitBase)} · ↑ ${bytes(node.total_tx, undefined, unitBase)}` },
    { label: node.online ? pick("Uptime: ", "稼働：", "持续在线：") : pick("Offline: ", "停止：", "离线时长："), value: `${node.online ? (live ? uptime(live.uptime) : "—") : offlineSecs >= 60 ? uptime(offlineSecs) : isEn ? "just now" : "刚刚"}${node.traffic_reset_day > 0 ? (isEn ? ` · Reset day ${node.traffic_reset_day}` : ` · 每月 ${node.traffic_reset_day} 日重置`) : ""}` },
    ...(showBilling ? [{ label: pick("Plan: ", "プラン：", "账单详情："), value: `${node.price > 0 ? `${money(node.price, node.currency)} / ${cycle(node.billing_cycle)}` : isEn ? "Free" : "免费"}${residual !== null && residual > 0 ? ` · ${isEn ? "Rem" : "剩"} ${shortMoney(residual, targetCurrency)}` : ""}${expiryDays !== null ? ` (${expiryDays < 0 ? `${-expiryDays}d overdue` : `${expiryDays}d`})` : ""}` }] : []),
  ]

  return (
    <Stack space={3} className="text-xs">
      <Toolbar>
        <Cluster>
          <span className="font-semibold text-foreground">{node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}C` : `${node.cpu_cores}C CPU`}</span>
          <span className="text-muted-foreground">·</span>
          <span className="text-muted-foreground">{[osName(node.os), node.kernel, node.virt !== "none" && node.virt, node.arch].filter(Boolean).join(" / ")}</span>
          <RemarkPills node={node} />
          {live && <RouteUnlockPills routes={live.routes} unlocks={live.unlocks} />}
        </Cluster>
        <Row>
          <button type="button" onClick={(ev) => { ev.stopPropagation(); onShare() }}
            className="inline-flex items-center gap-1 rounded-lg border bg-card px-2.5 py-1 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
            <IconShare className="size-3.5 text-brand" />{pick("Share Card", "共有カード", "分享 / 出鸡卡")}
          </button>
          <button type="button" onClick={(ev) => { ev.stopPropagation(); onOpen() }}
            className="inline-flex items-center gap-1 rounded-lg bg-primary px-3 py-1 text-xs font-medium text-primary-foreground shadow-2xs transition-opacity hover:opacity-90">
            {pick("Full Telemetry →", "詳細を開く →", "进入完整详情 →")}
          </button>
        </Row>
      </Toolbar>
      <Columns gap={0} className="tnum gap-x-6 gap-y-1.5 lg:grid-cols-4">
        {specCells.map((cell) => <div key={cell.label}><span className="text-muted-foreground">{cell.label}</span>{cell.value}</div>)}
      </Columns>
      {live?.disks && live.disks.length > 0 && (
        <Cluster align="stretch" className="pt-1">
          {live.disks.map((part) => (
            <span key={part.mount} className="tnum inline-flex items-center gap-1.5 rounded-md border bg-card px-2 py-0.5 text-[11px]">
              <span className="font-medium text-foreground">{part.mount}</span>
              <span className="text-muted-foreground">({part.fs})</span>
              <span>{pair(part.used, part.total)}</span>
            </span>
          ))}
        </Cluster>
      )}
      <LazyLatencyPanel nodeId={node.id} />
    </Stack>
  )
}
