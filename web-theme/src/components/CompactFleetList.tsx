import { Row, Split, Tiles } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { BillingBadges, CountryFlag, EdgeTelemetryPills, RouteUnlockPills, TempBadge, WorkloadBadges } from "@/components/NodeSignals"
import { IconArrowDown, IconArrowUp, OsIcon } from "@/components/Glyphs"
import { UptimeBars } from "@/components/UsageGauge"
import { MiniBar } from "@/components/MiniBar"
import { cn } from "@/lib/classNames"
import { baseOf, bytes, compactBytes, compactRate, deployed, FOREVER, isInMaintenance, monthUsage, percent, splitRemarks } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

const COLS_BILL = "lg:grid-cols-[minmax(188px,1.4fr)_minmax(216px,1.8fr)_154px_172px_162px]"
const COLS_STD = "lg:grid-cols-[minmax(220px,1.5fr)_minmax(256px,2fr)_160px_176px]"

export function CompactFleetList({ nodes, showBilling, targetCurrency, onOpen, onWarmDetail }: {
  nodes: Node[]; showBilling: boolean; targetCurrency: TargetCurrency; onOpen: (id: number) => void; onWarmDetail: () => void
}) {
  const { lang, t } = useI18n(), cols = showBilling ? COLS_BILL : COLS_STD, isEn = lang.startsWith("en"), isJa = lang.startsWith("ja")
  return (
    <div className="surface divide-y divide-border/70 overflow-hidden">
      <div className={cn("hidden items-center gap-x-3 bg-muted/35 px-3.5 py-2 text-[11px] font-semibold tracking-wide text-muted-foreground lg:grid", cols)}>
        <span>{isEn ? "Node" : isJa ? "ノード" : "节点"}</span>
        <Tiles columns={4} gap={1.5} className="text-center"><span>CPU</span><span>{t("mem")}</span><span>{t("storage")}</span><span>{t("monthTraffic")}</span></Tiles>
        <Tiles gap={1.5} className="text-right"><span>↓ RX</span><span>↑ TX</span></Tiles>
        <span className="text-right">30d SLA</span>
        {showBilling && <span className="text-right">{t("sortValue")}</span>}
      </div>
      {nodes.map((item) => <FleetCompactItem key={item.id} node={item} cols={cols} showBilling={showBilling} targetCurrency={targetCurrency} isEn={isEn} isJa={isJa} onOpen={onOpen} onWarmDetail={onWarmDetail} />)}
    </div>
  )
}

const FleetCompactItem = memo(function FleetCompactItem({ node, cols, showBilling, targetCurrency, isEn, isJa, onOpen, onWarmDetail }: {
  node: Node; cols: string; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean; onOpen: (id: number) => void; onWarmDetail: () => void
}) {
  const live = node.online ? node.metrics : null, active = deployed(node), muted = isInMaintenance(node), offline = !node.online && active
  const unitBase = baseOf(node), monthlyUsed = monthUsage(node)
  const memRatio = live ? percent(live.mem_used, live.mem_total) : null
  const cacheRatio = live?.mem_cached ? percent(live.mem_cached, live.mem_total) : null
  const diskRatio = live ? percent(live.disk_used, live.disk_total) : null
  const leadRemark = splitRemarks(node.public_remark || node.remark)[0]
  const pick = (en: string, ja: string, zh: string) => (isEn ? en : isJa ? ja : zh)
  const dotTitle = muted ? pick("Maintenance", "メンテナンス", "维护中") : node.online ? pick("Online", "オンライン", "在线") : active ? pick("Offline", "オフライン", "离线") : pick("Pending", "未接続", "未接入")
  const dotCls = muted ? "bg-maint" : node.online ? "bg-online dot-pulse" : active ? "bg-danger" : "bg-muted-foreground/40"
  const openNode = () => onOpen(node.id)

  return (
    <div role="button" tabIndex={0} onPointerEnter={onWarmDetail} onClick={openNode} onKeyDown={(ev) => (ev.key === "Enter" || ev.key === " ") && (ev.preventDefault(), openNode())}
      className={cn("grid cursor-pointer items-center gap-x-3 gap-y-2 px-3.5 py-2.5 transition-colors hover:bg-accent/55", cols, offline && (muted ? "bg-maint/[0.03] hover:bg-maint/[0.06]" : "bg-danger/[0.03] hover:bg-danger/[0.06]"))}>
      <Split shrinkable>
        <Row shrinkable className="flex-1">
          <span title={dotTitle} className={cn("size-2 shrink-0 rounded-full", dotCls)} />
          <CountryFlag code={node.country} /><OsIcon os={node.os} />
          <span className="min-w-0 truncate text-[13px] font-medium text-foreground" title={node.name}>{node.name}</span>
        </Row>
        <Row gap={1.5} className="shrink-0">
          {muted && <span className="rounded bg-maint/14 px-1 py-0.5 text-[10px] font-medium text-maint ring-1 ring-inset ring-maint/30">{pick("Maint", "保守", "维护中")}</span>}
          <WorkloadBadges node={node} compact /><EdgeTelemetryPills node={node} compact />
          {live?.temp && <TempBadge temp={live.temp} />}
          {live && (live.routes?.length || live.unlocks?.length)
            ? <div className="hidden 2xl:block"><RouteUnlockPills routes={live.routes} unlocks={live.unlocks} compact /></div>
            : leadRemark && <span title={leadRemark} className="hidden max-w-26 truncate rounded-md bg-brand/8 px-1.5 py-0.5 text-[10px] font-medium text-brand ring-1 ring-inset ring-brand/18 2xl:inline-block dark:bg-brand/12 dark:ring-brand/25">{leadRemark}</span>}
          <Row className="tnum text-[11px] font-medium lg:hidden">
            <span className="text-online">↓{live ? compactRate(live.net_rx) : "—"}</span>
            <span className="text-brand">↑{live ? compactRate(live.net_tx) : "—"}</span>
          </Row>
        </Row>
      </Split>

      <div className={cn("grid grid-cols-4 gap-1.5", offline && "opacity-45")}>
        <MiniBar pct={live ? live.cpu : null} label={live ? `${live.cpu.toFixed(0)}%` : "—"} tooltip={`CPU (${node.cpu_cores}C)`} />
        <MiniBar pct={memRatio} secondaryPct={cacheRatio} label={memRatio !== null ? `${memRatio.toFixed(0)}%` : "—"} tooltip={live ? `${bytes(live.mem_used)}${live.mem_cached ? ` (+${bytes(live.mem_cached)})` : ""} / ${bytes(live.mem_total)}` : undefined} />
        <MiniBar pct={diskRatio} label={diskRatio !== null ? `${diskRatio.toFixed(0)}%` : "—"} tooltip={live ? `${bytes(live.disk_used)} / ${bytes(live.disk_total)}` : undefined} />
        <MiniBar pct={node.traffic_limit > 0 ? percent(monthlyUsed, node.traffic_limit) : null} label={`${compactBytes(monthlyUsed, unitBase)}/${node.traffic_limit > 0 ? compactBytes(node.traffic_limit, unitBase) : FOREVER}`} tooltip={pick("Monthly traffic", "月間トラフィック", "当月计费流量")} />
      </div>

      <div className="tnum hidden grid-cols-2 items-center gap-1.5 text-right text-xs font-medium lg:grid">
        <span className="inline-flex items-center justify-end gap-0.5 whitespace-nowrap text-foreground"><IconArrowDown className="size-3 shrink-0 text-online" />{live ? compactRate(live.net_rx) : "—"}</span>
        <span className="inline-flex items-center justify-end gap-0.5 whitespace-nowrap text-foreground/85"><IconArrowUp className="size-3 shrink-0 text-brand" />{live ? compactRate(live.net_tx) : "—"}</span>
      </div>

      <Split gap={0} className="lg:justify-end">
        <UptimeBars bars={node.uptime_bars} sla={node.sla_30d} online={node.online} />
        {showBilling && <div className="lg:hidden"><BillingBadges node={node} targetCurrency={targetCurrency} compact /></div>}
      </Split>
      {showBilling && <div className="hidden items-center justify-end whitespace-nowrap lg:flex"><BillingBadges node={node} targetCurrency={targetCurrency} compact /></div>}
    </div>
  )
})
