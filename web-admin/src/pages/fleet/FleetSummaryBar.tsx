import { Flow, Tiles } from "@/components/ui/layout"
import { Card } from "@/components/ui"
import { useMemo, type ReactNode } from "react"
import { Activity, AlertTriangle, Share2, Wallet } from "lucide-react"

import { copy } from "@/components/QuickControls"
import type { FxRates, Node } from "@/lib/controlClient"
import { bytes, estimateMonthlySpend, monthlyCharges, rate } from "@/lib/displayUnits"
import type { summarizeFleet } from "@/pages/fleet/FleetRow"

type SummaryProps = {
  label: string
  action: ReactNode
  title?: string
  value: ReactNode
  detail: ReactNode
  detailTitle?: string
  truncate?: boolean
}

const SummaryCard = ({ label, action, title, value, detail, detailTitle, truncate }: SummaryProps) => (
  <Card className="gap-1.5 px-4 py-3.5" title={title}>
    <Flow split gap={0} className="text-xs text-muted-foreground">
      <span>{label}</span>{action}
    </Flow>
    {value}
    <div className={truncate ? "tnum truncate text-xs text-muted-foreground" : "tnum text-xs text-muted-foreground"} title={detailTitle}>
      {detail}
    </div>
  </Card>
)

type SummaryInput = {
  nodes: Node[]; site: string; fxRates: FxRates | null
  stats: ReturnType<typeof summarizeFleet>
}
const mutedDot = <span className="text-muted-foreground">·</span>
const subtleDot = <span className="text-sm font-normal text-muted-foreground">·</span>

export function FleetSummaryBar({ nodes, site, fxRates, stats }: SummaryInput) {
  const charges = useMemo(() => monthlyCharges(nodes), [nodes])
  const spend = useMemo(
    () => estimateMonthlySpend(charges, "CNY", fxRates?.rates, fxRates?.source),
    [charges, fxRates],
  )
  const badgeMarkdown = `![Fleet Status](${site.replace(/\/$/, "")}/api/badge/summary.svg)`
  const hasIssue = stats.alerts > 0 || stats.expiring > 0

  const copyBadge = () => copy(badgeMarkdown, "已复制全站状态 SVG 徽章 Markdown")
  const cards: SummaryProps[] = [
    {
      label: "在线节点",
      action: (
        <button type="button" onClick={copyBadge} title="复制全站状态 SVG 徽章 Markdown"
          className="inline-flex items-center gap-1 rounded px-1 py-0.5 text-[11px] hover:bg-muted hover:text-foreground">
          <Share2 className="size-3" /> 徽章
        </button>
      ),
      value: (
        <div className="tnum text-lg font-semibold tracking-tight">
          {nodes.length - stats.offline} <span className="text-sm font-normal text-muted-foreground">/ {nodes.length}</span>
        </div>
      ),
      detail: <>公开 {nodes.length - stats.private} · 私有 {stats.private}
        {stats.muted > 0 && <span className="text-cyan-600 dark:text-cyan-400"> · 维护 {stats.muted}</span>}
      </>,
    },
    {
      label: "实时总速率",
      action: <Activity className="size-3.5 opacity-70" />,
      value: (
        <Flow wrap align="baseline" gap={0} className="tnum gap-x-2.5 gap-y-0.5 text-sm font-semibold">
          <span>↑ {rate(stats.txRate)}</span>
          {mutedDot}
          <span>↓ {rate(stats.rxRate)}</span>
        </Flow>
      ),
      truncate: true,
      detail: <>本月 ↑ {bytes(stats.monthTx)} · ↓ {bytes(stats.monthRx)}</>,
    },
    {
      label: "异常与到期预警",
      action: <AlertTriangle className={`size-3.5 ${hasIssue ? "text-near" : "opacity-60"}`} />,
      value: (
        <Flow align="baseline" gap={3} className="tnum text-lg font-semibold tracking-tight">
          <span className={stats.alerts > 0 ? "text-over" : ""}>{stats.alerts} 异常</span>
          {subtleDot}
          <span className={stats.expiring > 0 ? "text-near" : ""}>{stats.expiring} 到期</span>
        </Flow>
      ),
      detail: hasIssue ? `${stats.expiryDays} 天内到期自动汇总提醒` : "全站节点负载与账单正常",
    },
    {
      label: "月度总支出估算",
      title: spend.rateHint,
      action: <Wallet className="size-3.5 opacity-70" />,
      value: (
        <div className="tnum truncate text-lg font-semibold tracking-tight"
          title={spend.rateHint ? `${spend.totalText}（${spend.rateHint}）` : spend.totalText}>
          {spend.totalText}
        </div>
      ),
      truncate: true,
      detail: spend.breakdownText,
      detailTitle: spend.breakdownText,
    },
  ]
  return <Tiles gap={3} className="lg:grid-cols-4">{cards.map(card => <SummaryCard key={card.label} {...card} />)}</Tiles>
}
