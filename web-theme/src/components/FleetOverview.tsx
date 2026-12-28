import { Box, Inline, Tracks, drawing, spark, Flow, Columns, Stack } from "@/components/Layout"
import { memo } from "@/lib/renderCache"
import { useId, useMemo } from "preact/hooks"
import { hasThroughput, speedHistory, type Node } from "@/lib/fleetClient"
import { getStudioSkin, type LayoutId, type TargetCurrency } from "@/lib/appearanceSchema"
import { IconActivity, IconArrowDown, IconArrowUp, IconCpu, IconGauge, IconServer, IconWallet } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { bytes, capacityPercent, convertCurrency, fleetBilling, fleetParts, pair, rate, shortMoney, useLiveRates } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

const GAUGE_R = 15, GAUGE_C = 2 * Math.PI * GAUGE_R

function BandwidthSpark({ samples }: { samples: { rx: number; tx: number }[] }) {
  const fillId = `rp-bw-fill-${useId()}`, pts = samples
  if (pts.length < 2) return null
  const peak = Math.max(1024, ...pts.map((s) => Math.max(s.rx, s.tx))), W = 120, H = 32, span = Math.max(1, pts.length - 1)
  const trace = (get: (pt: { rx: number; tx: number }) => number) =>
    pts.map((pt, i) => `${i ? "L" : "M"}${((i / span) * W).toFixed(1)},${(H - 2 - (get(pt) / peak) * (H - 5)).toFixed(1)}`).join("")
  const rxPath = trace((s) => s.rx), txPath = trace((s) => s.tx)
  return spark(W, H, { className: "h-8 w-full overflow-hidden" }, <>
      <defs><linearGradient id={fillId} x1="0" y1="0" x2="0" y2={H} gradientUnits="userSpaceOnUse"><stop offset="0%" stop-color="var(--online)" stop-opacity="0.32" /><stop offset="100%" stop-color="var(--online)" stop-opacity="0" /></linearGradient></defs>
      <path d={`${rxPath}L${W},${H}L0,${H}Z`} fill={`url(#${fillId})`} />
      <path d={txPath} fill="none" stroke="var(--brand)" stroke-width={1.3} stroke-opacity={0.75} vector-effect="non-scaling-stroke" />
      <path d={rxPath} fill="none" stroke="var(--online)" stroke-width={1.6} vector-effect="non-scaling-stroke" />
  </>)
}

const HealthGauge = ({ pct }: { pct: number }) => (
  <Tracks className="relative size-10 shrink-0 place-items-center">
    {drawing(36, 36, { className: "size-10 -rotate-90" }, <>
      <circle cx="18" cy="18" r={GAUGE_R} fill="none" stroke="var(--bar-track)" stroke-width="3.2" />
      <circle cx="18" cy="18" r={GAUGE_R} fill="none" stroke={pct >= 95 ? "var(--online)" : pct >= 70 ? "var(--warn)" : "var(--danger)"}
        stroke-opacity={pct > 0 ? 1 : 0} stroke-width="3.2" stroke-linecap="round" stroke-dasharray={GAUGE_C}
        stroke-dashoffset={GAUGE_C * (1 - pct / 100)} className="transition-[stroke-dashoffset,stroke-opacity] duration-500" />
    </>)}
    <span className="tnum absolute text-[10px] font-semibold text-foreground">{Math.round(pct)}%</span>
  </Tracks>
)

const KpiTile = ({ shellClass, icon, title, badge: tag, editorial, wide, children: body }: {
  shellClass: string; icon: preact.ComponentChildren; title: string; badge?: preact.ComponentChildren; editorial: boolean; wide?: boolean; children: preact.ComponentChildren
}) => (
  <Flow column split align="stretch" gap={0} className={cn(shellClass, wide && "col-span-2 lg:col-span-1")}>
    <Flow split className="text-xs text-muted-foreground">
      <Inline gap={1.5} className={cn("font-medium", editorial && "text-[10.5px] uppercase tracking-wider")}>{!editorial && icon}{title}</Inline>
      {tag}
    </Flow>
    {body}
  </Flow>
)

export function summarize(fleet: Node[]) {
  let online = 0
  const throughput = { rx: 0, tx: 0 }
  let networkReported = 0
  let coresTotal = 0, dayBytes = 0, monthRx = 0, monthTx = 0, allTimeBytes = 0, slaSum = 0, slaCount = 0
  let memInventory = 0, memReported = 0, memTotal = 0, memUsed = 0
  let diskInventory = 0, diskReported = 0, diskTotal = 0, diskUsed = 0
  let peakNode: Node | null = null

  for (const n of fleet) {
    coresTotal += n.cpu_cores
    if (Number.isFinite(n.mem_total) && n.mem_total > 0) memInventory += n.mem_total
    if (Number.isFinite(n.disk_total) && n.disk_total > 0) diskInventory += n.disk_total
    dayBytes += n.day_rx + n.day_tx; monthRx += n.month_rx; monthTx += n.month_tx; allTimeBytes += n.total_rx + n.total_tx
    if (typeof n.sla_30d === "number") { slaSum += n.sla_30d; slaCount++ }
    if (!n.online) continue
    online++
    const live = n.metrics
    if (live) {
      if (hasThroughput(live)) {
        throughput.rx += live.net_rx
        throughput.tx += live.net_tx
        networkReported++
      }
      // A node can report one resource while the other is unavailable.
      // Each numerator and denominator must come from the same sample.
      if (capacityPercent(live.mem_used, live.mem_total) !== undefined) {
        memUsed += live.mem_used
        memTotal += live.mem_total
        memReported++
      }
      if (capacityPercent(live.disk_used, live.disk_total) !== undefined) {
        diskUsed += live.disk_used
        diskTotal += live.disk_total
        diskReported++
      }
      if (!peakNode || live.cpu > (peakNode.metrics?.cpu ?? -1)) peakNode = n
    }
  }

  const onlineRatio = fleet.length ? (online / fleet.length) * 100 : 0
  const meanSla = slaCount ? slaSum / slaCount : null
  return { online, coresTotal, memInventory, memReported, memTotal, memUsed, diskInventory, diskReported, diskTotal, diskUsed, dayBytes, monthRx, monthTx,
    allTimeBytes, peakNode, currentIo: networkReported ? throughput : null, networkReported, onlineRatio, meanSla }
}

export const FleetOverview = memo(function FleetOverview({ nodes, group, layout = "s317", showBilling, targetCurrency }: {
  nodes: Node[]; group: string | null; layout?: LayoutId; showBilling: boolean; targetCurrency: TargetCurrency
}) {
  const { t, lang } = useI18n(), fxState = useLiveRates(), skin = getStudioSkin(layout)
  const { online, coresTotal, memInventory, memReported, memTotal, memUsed, diskInventory, diskReported, diskTotal, diskUsed, dayBytes, monthRx, monthTx,
    allTimeBytes, peakNode, currentIo, networkReported, onlineRatio, meanSla } = useMemo(() => summarize(nodes), [nodes])
  const samples = speedHistory.get(group) ?? []
  const costSummary = useMemo(
    () => (showBilling ? fleetBilling(nodes, targetCurrency) : null),
    [showBilling, nodes, targetCurrency, fxState.updatedAt],
  )
  const hasCostTile = Boolean(costSummary && costSummary.paidCount > 0)

  const capacityRow = (label: string, reported: number, used: number, total: number, inventory: number) => {
    const coverage = `${t("reportingNodes")} ${reported}/${nodes.length}`
    const installed = `${t("knownCapacity")} ${inventory > 0 ? bytes(inventory) : "—"}`
    return (
      <Flow split wrap gap={1}>
        <span className="text-muted-foreground" title={`${coverage} · ${installed}`}>
          {label}{reported < nodes.length && <span className="ml-1 text-[10px]" aria-label={coverage}>{reported}/{nodes.length}</span>}
        </span>
        <span className="font-medium text-foreground">{reported ? pair(used, total) : inventory > 0 ? installed : "—"}</span>
      </Flow>
    )
  }

  const isEditorial = layout === "editorial", isTerminal = layout === "terminal" || skin?.arch === "terminal-hud"
  const isBlade = layout === "quitaview" || skin?.arch === "blade-wide"
  const isCapsule = layout === "glass" || skin?.arch === "capsule-rings" || skin?.arch === "capsule-bars"
  const tileShell = cn("p-3.5", isEditorial ? "editorial-grid-cell bg-card" : cn("surface", isBlade && "rounded-[16px]", isCapsule && "rounded-2xl", isTerminal && "rounded-md font-mono"))
  const shell = { shellClass: tileShell, editorial: isEditorial }
  const statusChips = useMemo(
    () => (lang === "zh-CN" ? fleetParts(nodes) : [online === nodes.length ? t("online") : `${nodes.length - online} ${t("offline")}`]),
    [lang, nodes, online, t],
  )
  const isEn = lang.startsWith("en"), isJa = lang.startsWith("ja")

  const fxLocale = isEn ? "en-US" : isJa ? "ja-JP" : "zh-CN"
  const fxDate = fxState.updatedAt > 0 ? new Date(fxState.updatedAt).toLocaleDateString(fxLocale, { month: "2-digit", day: "2-digit" }) : ""
  const fxTag = fxState.source === "live" && fxDate
    ? (isEn ? `${fxDate} live FX` : isJa ? `${fxDate} リアルタイム` : `${fxDate} 实时汇率`)
    : (isEn ? "ref FX" : isJa ? "参考レート" : "参考汇率")
  const fxHint = targetCurrency === "USD"
    ? `1 CNY = $${convertCurrency(1, "CNY", "USD").toFixed(4)} · ${fxTag}`
    : `1 USD = ${targetCurrency === "CNY" ? "¥" : `${targetCurrency} `}${convertCurrency(1, "USD", targetCurrency).toFixed(4)} · ${fxTag}`

  const overview = (
    <section aria-label={isEn ? "Fleet Overview" : isJa ? "フリート概要" : "全局状态汇总"}
      className={cn("rp-overview", isEditorial ? "grid grid-cols-2 gap-px overflow-hidden rounded-[4px] border border-border bg-border" : "grid grid-cols-2 gap-3", hasCostTile ? "lg:grid-cols-5" : "lg:grid-cols-4")}>
      <KpiTile {...shell} icon={<IconServer className="size-3.5 text-brand" />} title={isTerminal ? "[HEALTH]" : t("healthTitle")}
        badge={meanSla !== null && <span className="tnum rounded-full bg-online/10 px-1.5 py-0.5 text-[10px] font-medium text-online">SLA {meanSla.toFixed(2)}%</span>}>
        <Flow split className="mt-2">
          <Box>
            <div className="tnum text-xl font-semibold tracking-tight text-foreground">{online} <span className="text-sm font-normal text-muted-foreground">/ {nodes.length}</span></div>
            <Flow wrap gap={1} className="mt-1 text-[11px] text-muted-foreground">{statusChips.map((chip, idx) => <span key={chip}>{idx > 0 && " · "}{chip}</span>)}</Flow>
          </Box>
          <HealthGauge pct={onlineRatio} />
        </Flow>
      </KpiTile>

      <KpiTile {...shell} icon={<IconGauge className="size-3.5 text-online" />} title={isTerminal ? "[NET·IO]" : t("bandwidthTitle")}
        badge={networkReported < nodes.length && <span className="tnum text-[10px]" title={t("reportingNodes")}>{networkReported}/{nodes.length}</span>}>
        <Columns gap={0.5} className="tnum mt-1.5 grid-cols-1 text-xs font-semibold">
          <span className="inline-flex items-center gap-1 text-foreground"><IconArrowDown className="size-3 text-online" />{currentIo ? rate(currentIo.rx) : "—"}</span>
          <span className="inline-flex items-center gap-1 text-foreground/85"><IconArrowUp className="size-3 text-brand" />{currentIo ? rate(currentIo.tx) : "—"}</span>
        </Columns>
        <div className="mt-1.5 h-8 text-[11px] text-muted-foreground">
          {!currentIo ? t("noThroughput") : samples.length < 2 ? t("waitingThroughput") : <BandwidthSpark samples={samples} />}
        </div>
      </KpiTile>

      <KpiTile {...shell} icon={<IconActivity className="size-3.5 text-brand" />} title={isTerminal ? "[TRAFFIC]" : t("trafficTitle")}
        badge={<span className="tnum text-[10px] text-muted-foreground">{t("todayPrefix")} {bytes(dayBytes)}</span>}>
        <div className="tnum mt-1.5 text-lg font-semibold tracking-tight text-foreground">{bytes(monthRx + monthTx)}</div>
        <Flow wrap split gap={1} className="tnum mt-1.5 text-[11px] text-muted-foreground">
          <span>↓ {bytes(monthRx)} · ↑ {bytes(monthTx)}</span><span>{t("totalPrefix")} {bytes(allTimeBytes)}</span>
        </Flow>
      </KpiTile>

      <KpiTile {...shell} icon={<IconCpu className="size-3.5 text-brand" />} title={isTerminal ? "[COMPUTE]" : t("computeTitle")}
        badge={<span className="tnum font-medium text-foreground">{coresTotal} {t("coresUnit")}</span>}>
        <Stack space={1} className="tnum mt-1.5 text-xs">
          {capacityRow(t("mem"), memReported, memUsed, memTotal, memInventory)}
          {capacityRow(t("storage"), diskReported, diskUsed, diskTotal, diskInventory)}
        </Stack>
        <Flow shrinkable gap={1} className="mt-1.5 text-[11px] text-muted-foreground">
          {peakNode ? (<><span className="shrink-0">{t("peakLoad")}</span><span className="truncate font-medium text-foreground/85" title={peakNode.name}>{peakNode.name}</span><span className="tnum shrink-0 font-medium text-foreground">({peakNode.metrics!.cpu.toFixed(1)}%)</span></>) : <span className="truncate">{t("noOnlineLoad")}</span>}
        </Flow>
      </KpiTile>

      {hasCostTile && costSummary && (
        <KpiTile {...shell} wide icon={<IconWallet className="size-3.5 text-online" />} title={isTerminal ? "[ASSETS]" : t("billingTitle")}
          badge={<span title={fxHint} className="inline-flex cursor-help items-center gap-1 rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium text-muted-foreground">{fxState.source === "live" && <span className="size-1.5 rounded-full bg-online" />}{targetCurrency}</span>}>
          <Flow split align="baseline" className="mt-1.5">
            <div className="tnum text-lg font-semibold tracking-tight text-online">{t("remPrefix")} {shortMoney(costSummary.remaining, targetCurrency)}</div>
            {costSummary.expiringSoon > 0 && <span className="tnum shrink-0 rounded bg-warn/15 px-1.5 py-0.5 text-[10px] font-medium text-warn">{costSummary.expiringSoon} {t("expiringCountSuffix")}</span>}
          </Flow>
          <Flow wrap gap={0} className="tnum mt-1.5 gap-x-2 gap-y-0.5 text-[10.5px] text-muted-foreground">
            <span>{isEn ? "Yr" : isJa ? "年額" : "年费"} {shortMoney(costSummary.annual, targetCurrency)}</span>
            <span className="opacity-45">·</span><span>{t("monthlyPrefix")} {shortMoney(costSummary.monthly, targetCurrency)}</span>
            <span className="opacity-45">·</span><span>{isEn ? "Day" : isJa ? "日額" : "日均"} {shortMoney(costSummary.daily, targetCurrency)}</span>
          </Flow>
        </KpiTile>
      )}</section>
  )
  return overview
})
