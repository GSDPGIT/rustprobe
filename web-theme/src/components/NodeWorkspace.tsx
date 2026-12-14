import { Cluster, Row, Split, Stack, Tiles, Toolbar } from "@/components/Layout"
import { useMemo } from "preact/hooks"
import type { Node, PublicPushCheck } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { CountryFlag, EdgeTelemetryPills, IpNativeBadge, RemarkPills, StatusBadge, TempBadge, WorkloadBadges } from "@/components/NodeSignals"
import { IconActivity, IconArrowLeft, IconCpu, IconGpu, IconHardDrive, IconServer, IconShare, OsIcon } from "@/components/Glyphs"
import { Meter } from "@/components/UsageGauge"
import { cn } from "@/lib/classNames"
import { baseOf, bytes, cpuName, cycle, expiresIn, FOREVER, money, monthlyCost, monthUsage, osName, pair, percent, rate, remainingValue, shortMoney, useLiveRates } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"
import { NodeHistoryPane, type DetailTab } from "./detail/HistoryPane"
import { DetailedUptimeStrip, hasHomelabTelemetry, hasNetSecurityTelemetry, HomelabAndSecurityGrid, RouteUnlockGrid, ServiceAndHardwarePanels } from "./detail/TelemetryPanels"

export { hasHomelabTelemetry, hasNetSecurityTelemetry, type DetailTab }

const StatMini = ({ label, value, level }: { label: string; value: string; level?: "warn" | "danger" | null }) => (
  <div className="rounded-md bg-muted/55 px-2 py-1">
    <div className="text-[10px] text-muted-foreground">{label}</div>
    <div className={cn("font-semibold", level === "danger" ? "text-danger" : level === "warn" ? "text-warn" : "text-foreground")}>{value}</div>
  </div>
)

export function NodeDetail(p: { node: Node; historyDays: number; showBilling: boolean; targetCurrency: TargetCurrency; publicPushChecks?: PublicPushCheck[]; initialTab?: DetailTab; onBack: () => void; onShare: (node: Node) => void }) {
  const { node, historyDays, showBilling, targetCurrency, publicPushChecks, initialTab, onBack, onShare } = p
  const { t } = useI18n()
  useLiveRates()

  const m = node.online ? node.metrics : null
  const base = baseOf(node)
  const used = monthUsage(node)
  const leftDays = expiresIn(node)
  const rem = remainingValue(node, targetCurrency)
  const monthly = monthlyCost(node, targetCurrency)
  const gpus = m?.gpus ?? []
  const nodePushes = useMemo(() => (publicPushChecks ?? []).filter((pm) => pm.node_id === node.id), [publicPushChecks, node.id])
  const billNote = rem !== null && rem > 0 ? `剩 ${shortMoney(rem, targetCurrency)} (${leftDays}天)` : monthly > 0 ? `月均 ${shortMoney(monthly, targetCurrency)}` : leftDays !== null ? `${leftDays}天后到期` : "长期有效"

  return (
    <Stack>
      <Toolbar gap={3} className="surface p-4">
        <Cluster shrinkable gap={2.5}>
          <button type="button" onClick={onBack} className="inline-flex items-center gap-1 rounded-lg border bg-muted/50 px-2.5 py-1.5 text-xs font-medium text-foreground transition-colors hover:bg-muted">
            <IconArrowLeft className="size-3.5" />{t("backToList")}
          </button>
          <CountryFlag code={node.country} className="h-4 w-6" />
          <h1 className="truncate text-base font-semibold tracking-tight text-foreground sm:text-lg" title={node.name}>{node.name}</h1>
          <StatusBadge node={node} /><IpNativeBadge node={node} compact />{m?.temp && <TempBadge temp={m.temp} />}<WorkloadBadges node={node} /><EdgeTelemetryPills node={node} />
          {node.agent_version && <span className="tnum rounded-md bg-muted px-2 py-0.5 text-[11px] text-muted-foreground">Agent v{node.agent_version}</span>}
        </Cluster>
        <Cluster gap={2.5}>
          <RemarkPills node={node} />
          <button type="button" onClick={() => onShare(node)} className="inline-flex items-center gap-1.5 rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground shadow-xs transition-opacity hover:opacity-92">
            <IconShare className="size-3.5" />{t("sharePoster")}
          </button>
        </Cluster>
      </Toolbar>

      <DetailedUptimeStrip bars={node.uptime_bars} sla={node.sla_30d} online={node.online} />

      <div className="grid gap-3.5 md:grid-cols-2 xl:grid-cols-4">
        <Stack space={3} className="surface flex flex-col justify-between p-4">
          <Stack space={1}>
            <Split gap={0} className="text-xs text-muted-foreground">
              <span className="inline-flex items-center gap-1.5 font-medium"><IconCpu className="size-3.5 text-brand" />{t("cpuCard")}</span>
              {node.virt && node.virt !== "none" && <span className="rounded bg-muted px-1.5 py-px text-[10px] font-medium uppercase text-foreground/80">{node.virt} · {node.arch}</span>}
            </Split>
            <div className="truncate text-xs font-semibold text-foreground" title={node.cpu_name}>{node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}核` : `${node.cpu_cores} 核处理器`}</div>
            <Row gap={1.5} className="text-[11px] text-muted-foreground"><OsIcon os={node.os} /><span className="truncate">{[osName(node.os), node.kernel].filter(Boolean).join(" · ") || "—"}</span></Row>
            {gpus.length > 0 && <Row gap={1.5} className="text-[11px] text-muted-foreground" title={gpus.map((g) => g.name).join(" / ")}><IconGpu className="size-3.5 shrink-0 text-[oklch(0.64_0.20_300)]" /><span className="truncate font-medium text-foreground/85">GPU: {gpus.map((g) => g.name).join(" · ")}</span></Row>}
          </Stack>
          <Stack space={2} className="border-t border-border/60 pt-2.5">
            <Meter label="实时 CPU" pct={m ? m.cpu : null} foot={m ? `Load: ${m.load.map((v) => v.toFixed(2)).join(" / ")}` : "—"} />
            <Tiles columns={3} gap={1.5} className="tnum text-[11px]">
              <StatMini label="Steal 超售" value={m?.cpu_steal !== undefined ? `${m.cpu_steal.toFixed(2)}%` : "—"} level={(m?.cpu_steal ?? 0) >= 5 ? "warn" : null} />
              <StatMini label="I/O Wait" value={m?.cpu_iowait !== undefined ? `${m.cpu_iowait.toFixed(2)}%` : "—"} level={(m?.cpu_iowait ?? 0) >= 10 ? "warn" : null} />
              <StatMini label="核心温度" value={m?.temp ? `${m.temp.toFixed(1)}°C` : "—"} level={(m?.temp ?? 0) >= 75 ? "danger" : null} />
            </Tiles>
          </Stack>
        </Stack>

        <Stack space={3} className="surface flex flex-col justify-between p-4">
          <Split gap={0} className="text-xs text-muted-foreground">
            <span className="inline-flex items-center gap-1.5 font-medium"><IconServer className="size-3.5 text-brand" />{t("memCard")}</span>
            <span className="tnum font-medium text-foreground">{bytes(node.mem_total)}</span>
          </Split>
          <Meter label="物理内存 (含缓存双段)" pct={m ? percent(m.mem_used, m.mem_total) : null} secondaryPct={m?.mem_cached ? percent(m.mem_cached, m.mem_total) : null} foot={m ? `已用 ${bytes(m.mem_used)}${m.mem_cached ? ` · 缓存 ${bytes(m.mem_cached)}` : ""}` : bytes(node.mem_total)} />
          <Stack space={2} className="border-t border-border/60 pt-2.5">
            <Meter label="Swap 交换分区" pct={node.swap_total > 0 && m ? percent(m.swap_used, m.swap_total) : null} empty={node.swap_total > 0 ? "—" : "未启用"} foot={node.swap_total > 0 ? (m ? pair(m.swap_used, node.swap_total) : bytes(node.swap_total)) : "0 B"} />
          </Stack>
        </Stack>

        <Stack space={3} className="surface flex flex-col justify-between p-4">
          <Split gap={0} className="text-xs text-muted-foreground">
            <span className="inline-flex items-center gap-1.5 font-medium"><IconHardDrive className="size-3.5 text-brand" />{t("diskCard")}</span>
            <span className="tnum font-medium text-foreground">{bytes(node.disk_total)}</span>
          </Split>
          <Tiles className="tnum rounded-lg bg-muted/50 px-2.5 py-1.5 text-[11px]">
            <div><span className="text-muted-foreground">读速率 </span><span className="font-semibold text-foreground">{m ? rate(m.disk_read ?? 0) : "—"}</span></div>
            <div><span className="text-muted-foreground">写速率 </span><span className="font-semibold text-foreground">{m ? rate(m.disk_write ?? 0) : "—"}</span></div>
          </Tiles>
          <Stack space={2} className="max-h-36 overflow-y-auto pr-0.5">
            {m?.disks?.length ? m.disks.map((d) => <Meter key={d.mount} label={`${d.mount} (${d.fs})`} pct={percent(d.used, d.total)} foot={pair(d.used, d.total)} />) : <Meter label="总存储空间" pct={m ? percent(m.disk_used, m.disk_total) : null} foot={m ? pair(m.disk_used, m.disk_total) : bytes(node.disk_total)} />}
          </Stack>
        </Stack>

        <Stack space={3} className="surface flex flex-col justify-between p-4">
          <Split gap={0} className="text-xs text-muted-foreground">
            <span className="inline-flex items-center gap-1.5 font-medium"><IconActivity className="size-3.5 text-online" />{t("netCard")}</span>
            {node.traffic_reset_day > 0 && <span className="tnum rounded bg-muted px-1.5 py-px text-[10px]">每月 {node.traffic_reset_day} 日重置</span>}
          </Split>
          <Meter label="当月套餐流量" pct={node.traffic_limit > 0 ? percent(used, node.traffic_limit) : null} empty={FOREVER} foot={node.traffic_limit > 0 ? pair(used, node.traffic_limit, base) : `${bytes(used, undefined, base)} / 无上限`} />
          <Stack space={1.5} className="tnum border-t border-border/60 pt-2 text-[11px]">
            <Split align="stretch" gap={0}><span className="text-muted-foreground">连接与进程</span><span className="font-medium text-foreground">{m ? `TCP ${m.tcp} · UDP ${m.udp} · ${m.procs} 进程` : "—"}</span></Split>
            <Split align="stretch" gap={0}><span className="text-muted-foreground">今日 / 总流量</span><span className="font-medium text-foreground">{bytes(node.day_rx + node.day_tx, undefined, base)} / {bytes(node.total_rx + node.total_tx, undefined, base)}</span></Split>
            {showBilling && <Toolbar gap={1} className="pt-0.5"><span className="text-muted-foreground">{node.price > 0 ? `${money(node.price, node.currency)}/${cycle(node.billing_cycle)}` : "免费节点"}</span><span className="font-semibold text-online">{billNote}</span></Toolbar>}
          </Stack>
        </Stack>
      </div>

      <HomelabAndSecurityGrid node={node} />
      <RouteUnlockGrid node={node} />
      <ServiceAndHardwarePanels node={node} />
      <NodeHistoryPane nodeId={node.id} historyDays={historyDays} memTotal={node.mem_total} swapTotal={node.swap_total} diskTotal={node.disk_total} nodePushChecks={nodePushes} initialTab={initialTab} />
    </Stack>
  )
}
