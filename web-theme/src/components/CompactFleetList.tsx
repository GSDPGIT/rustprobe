import { Box, Tracks, Flow, Tiles, surfaceBox } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import { useCallback, useEffect, useRef, useState } from "@/lib/lifetime"
import { slotObserver, watchFullDocument } from "../../../web-shared/viewport"
import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { BillingBadges, CountryFlag, compactSignals, remarks, linkRates, RouteUnlockPills } from "@/components/NodeSignals"
import { IconArrowDown, IconArrowUp, OsIcon } from "@/components/Glyphs"
import { nodeUptime } from "@/components/UsageGauge"
import { resourceBars } from "@/components/MiniBar"
import { cn } from "@/lib/classNames"
import { liveMetrics, compactRate, deployed, isInMaintenance } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

const COLS_BILL = "lg:grid-cols-[minmax(188px,1.4fr)_minmax(216px,1.8fr)_154px_172px_162px]"
const COLS_STD = "lg:grid-cols-[minmax(220px,1.5fr)_minmax(256px,2fr)_160px_176px]"
const COMPACT_WINDOW_THRESHOLD = 80
const COMPACT_EAGER_ROWS = 28
const COMPACT_PLACEHOLDER_STYLE = { minHeight: "48px", contain: "layout style" } as const
const observeCompactRow = slotObserver(84)

export function CompactFleetList({ nodes, showBilling, targetCurrency, onOpen, onWarmDetail }: {
  nodes: Node[]; showBilling: boolean; targetCurrency: TargetCurrency; onOpen: (id: number) => void; onWarmDetail: () => void
}) {
  const { lang, t } = useI18n(), cols = showBilling ? COLS_BILL : COLS_STD, isEn = lang.startsWith("en"), isJa = lang.startsWith("ja")
  const [fullDoc, setFullDoc] = useState(false)
  const large = nodes.length > COMPACT_WINDOW_THRESHOLD && typeof IntersectionObserver !== "undefined"
  useEffect(function syncFullCompact() {
    if (large) return watchFullDocument(setFullDoc)
    setFullDoc(false)
  }, [large])
  const observer = large && !fullDoc ? observeCompactRow : null
  return surfaceBox({ divided: true },
    <div className={cn("hidden items-center gap-x-3 bg-muted/35 px-3.5 py-2 text-[11px] font-semibold tracking-wide text-muted-foreground lg:grid", cols)}>
      <span>{isEn ? "Node" : isJa ? "ノード" : "节点"}</span>
      <Tiles columns={4} gap={1.5} className="text-center"><span>CPU</span><span>{t("mem")}</span><span>{t("storage")}</span><span>{t("monthTraffic")}</span></Tiles>
      <Tiles gap={1.5} className="text-right"><span>↓ RX</span><span>↑ TX</span></Tiles>
      <span className="text-right">30d SLA</span>
      {showBilling && <span className="text-right">{t("sortValue")}</span>}
    </div>,
    nodes.map((item, index) => <FleetCompactItem key={item.id} node={item} eager={index < COMPACT_EAGER_ROWS} observer={observer} cols={cols} showBilling={showBilling} targetCurrency={targetCurrency} isEn={isEn} isJa={isJa} onOpen={onOpen} onWarmDetail={onWarmDetail} />),
  )
}

const FleetCompactItem = memo(function FleetCompactItem({ node, eager, observer, cols, showBilling, targetCurrency, isEn, isJa, onOpen, onWarmDetail }: {
  node: Node; eager: boolean; observer: ReturnType<typeof slotObserver> | null; cols: string; showBilling: boolean; targetCurrency: TargetCurrency; isEn: boolean; isJa: boolean; onOpen: (id: number) => void; onWarmDetail: () => void
}) {
  const [near, setNear] = useState(eager || !observer)
  const slotRef = useRef<HTMLDivElement | null>(null)
  useEffect(function trackCompactVisibility() {
    if (!observer) { setNear(true); return }
    const rowEl = slotRef.current
    if (rowEl) return observer(rowEl, (visible) => setNear(visible))
  }, [observer])
  const openNode = useCallback(() => onOpen(node.id), [onOpen, node.id])
  if (observer && !near) {
    return <div ref={slotRef} style={COMPACT_PLACEHOLDER_STYLE} aria-hidden="true" />
  }
  const live = liveMetrics(node), active = deployed(node), muted = isInMaintenance(node), offline = !node.online && active
  const leadRemark = remarks(node)[0]
  const pick = (en: string, ja: string, zh: string) => (isEn ? en : isJa ? ja : zh)
  const bars = resourceBars(node, live, pick("Monthly traffic", "月間トラフィック", "当月计费流量"))
  const dotTitle = muted ? pick("Maintenance", "メンテナンス", "维护中") : node.online ? pick("Online", "オンライン", "在线") : active ? pick("Offline", "オフライン", "离线") : pick("Pending", "未接続", "未接入")
  const dotCls = muted ? "bg-maint" : node.online ? "bg-online dot-pulse" : active ? "bg-danger" : "bg-muted-foreground/40"

  const item = (
    <div ref={slotRef} role="button" tabIndex={0} onPointerEnter={onWarmDetail} onClick={openNode} onKeyDown={(ev) => (ev.key === "Enter" || ev.key === " ") && (ev.preventDefault(), openNode())}
      className={cn("grid cursor-pointer items-center gap-x-3 gap-y-2 px-3.5 py-2.5 transition-colors hover:bg-accent/55", cols, offline && (muted ? "bg-maint/[0.03] hover:bg-maint/[0.06]" : "bg-danger/[0.03] hover:bg-danger/[0.06]"))}>
      <Flow split shrinkable>
        <Flow shrinkable className="flex-1">
          <span title={dotTitle} className={cn("size-2 shrink-0 rounded-full", dotCls)} />
          <CountryFlag code={node.country} /><OsIcon os={node.os} />
          <span className="min-w-0 truncate text-[13px] font-medium text-foreground" title={node.name}>{node.name}</span>
        </Flow>
        <Flow fixed gap={1.5}>
          {muted && <span className="rounded bg-maint/14 px-1 py-0.5 text-[10px] font-medium text-maint ring-1 ring-inset ring-maint/30">{pick("Maint", "保守", "维护中")}</span>}
          {compactSignals(node, live?.temp)}
          {live && (live.routes?.length || live.unlocks?.length)
            ? <div className="hidden 2xl:block"><RouteUnlockPills routes={live.routes} unlocks={live.unlocks} compact /></div>
            : leadRemark && <span title={leadRemark} className="hidden max-w-26 truncate rounded-md bg-brand/8 px-1.5 py-0.5 text-[10px] font-medium text-brand ring-1 ring-inset ring-brand/18 2xl:inline-block dark:bg-brand/12 dark:ring-brand/25">{leadRemark}</span>}
          <Flow className="tnum text-[11px] font-medium lg:hidden">
            {linkRates(live)}
          </Flow>
        </Flow>
      </Flow>

      <Tracks gap={1.5} className={cn("grid-cols-4", offline && "opacity-45")}>
        {bars.cpu}
        {bars.memory}
        {bars.disk}
        {bars.traffic}
      </Tracks>

      <Box className="tnum hidden grid-cols-2 items-center gap-1.5 text-right text-xs font-medium lg:grid">
        <span className="inline-flex items-center justify-end gap-0.5 whitespace-nowrap text-foreground"><IconArrowDown className="size-3 shrink-0 text-online" />{live ? compactRate(live.net_rx) : "—"}</span>
        <span className="inline-flex items-center justify-end gap-0.5 whitespace-nowrap text-foreground/85"><IconArrowUp className="size-3 shrink-0 text-brand" />{live ? compactRate(live.net_tx) : "—"}</span>
      </Box>

      <Flow split gap={0} className="lg:justify-end">
        {nodeUptime(node)}
        {showBilling && <div className="lg:hidden"><BillingBadges node={node} targetCurrency={targetCurrency} compact /></div>}
      </Flow>
      {showBilling && <div className="hidden items-center justify-end whitespace-nowrap lg:flex"><BillingBadges node={node} targetCurrency={targetCurrency} compact /></div>}</div>
  )
  return item
})
