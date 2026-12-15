import { useMemo, type ReactNode } from "react"
import { Activity, AlertTriangle, Share2, Wallet } from "lucide-react"

import { copy } from "@/components/FieldKit"
import { Flow, Card, Tiles } from "@/components/ui"
import type { FxRates, Node } from "@/lib/controlClient"
import { bytes, estimateMonthlySpend, monthlyCharges, rate } from "@/lib/displayUnits"
import { type FleetThresholds, isNodeHighLoad, quotaToneClass } from "@/pages/fleet/FleetRow"

function SummaryCard({ label, action, title, children }: {
  label: string
  action: ReactNode
  title?: string
  children: ReactNode
}) {
  return (
    <Card className="gap-1.5 px-4 py-3.5" title={title}>
      <Flow split gap={0} className="text-xs text-muted-foreground">
        <span>{label}</span>
        {action}
      </Flow>
      {children}
    </Card>
  )
}

export function FleetSummaryBar({ nodes, site, fxRates, thresholds }: {
  nodes: Node[]
  site: string
  fxRates: FxRates | null
  thresholds: FleetThresholds
}) {
  const charges = useMemo(() => monthlyCharges(nodes), [nodes])
  const spend = useMemo(
    () => estimateMonthlySpend(charges, "CNY", fxRates?.rates, fxRates?.source),
    [charges, fxRates],
  )
  const stats = useMemo(() => {
    const sum = {
      online: 0,
      pub: 0,
      muted: 0,
      rxRate: 0,
      txRate: 0,
      monthRx: 0,
      monthTx: 0,
      alerts: 0,
      expiring: 0,
    }
    const { nowSec, warnAt, expiryDays } = thresholds
    for (const node of nodes) {
      if (node.online) {
        sum.online++
        sum.rxRate += node.metrics?.net_rx ?? 0
        sum.txRate += node.metrics?.net_tx ?? 0
      }
      if (node.public) sum.pub++
      sum.monthRx += node.month_rx
      sum.monthTx += node.month_tx
      if (node.expires_in !== null && node.expires_in <= expiryDays) sum.expiring++
      if ((node.mute_until ?? 0) > nowSec) sum.muted++
      else if (!node.online || quotaToneClass(node, warnAt) || isNodeHighLoad(node, thresholds)) {
        sum.alerts++
      }
    }
    return sum
  }, [nodes, thresholds])

  const badgeMarkdown = `![Fleet Status](${site.replace(/\/$/, "")}/api/badge/summary.svg)`
  const hasIssue = stats.alerts > 0 || stats.expiring > 0

  return (
    <Tiles gap={3} className="lg:grid-cols-4">
      <SummaryCard label="在线节点" action={
        <button
          type="button"
          onClick={() => copy(badgeMarkdown, "已复制全站状态 SVG 徽章 Markdown")}
          title="复制全站状态 SVG 徽章 Markdown"
          className="inline-flex items-center gap-1 rounded px-1 py-0.5 text-[11px] hover:bg-muted hover:text-foreground"
        >
          <Share2 className="size-3" /> 徽章
        </button>
      }>
        <div className="tnum text-lg font-semibold tracking-tight">
          {stats.online} <span className="text-sm font-normal text-muted-foreground">/ {nodes.length}</span>
        </div>
        <div className="tnum text-xs text-muted-foreground">
          公开 {stats.pub} · 私有 {nodes.length - stats.pub}
          {stats.muted > 0 && <span className="text-cyan-600 dark:text-cyan-400"> · 维护 {stats.muted}</span>}
        </div>
      </SummaryCard>
      <SummaryCard label="实时总速率" action={<Activity className="size-3.5 opacity-70" />}>
        <Flow wrap align="baseline" gap={0} className="tnum gap-x-2.5 gap-y-0.5 text-sm font-semibold">
          <span>↑ {rate(stats.txRate)}</span>
          <span className="text-muted-foreground">·</span>
          <span>↓ {rate(stats.rxRate)}</span>
        </Flow>
        <div className="tnum truncate text-xs text-muted-foreground">
          本月 ↑ {bytes(stats.monthTx)} · ↓ {bytes(stats.monthRx)}
        </div>
      </SummaryCard>
      <SummaryCard label="异常与到期预警" action={<AlertTriangle className={`size-3.5 ${hasIssue ? "text-near" : "opacity-60"}`} />}>
        <Flow align="baseline" gap={3} className="tnum text-lg font-semibold tracking-tight">
          <span className={stats.alerts > 0 ? "text-over" : ""}>{stats.alerts} 异常</span>
          <span className="text-sm font-normal text-muted-foreground">·</span>
          <span className={stats.expiring > 0 ? "text-near" : ""}>{stats.expiring} 到期</span>
        </Flow>
        <div className="tnum text-xs text-muted-foreground">
          {hasIssue ? `${thresholds.expiryDays} 天内到期自动汇总提醒` : "全站节点负载与账单正常"}
        </div>
      </SummaryCard>
      <SummaryCard label="月度总支出估算" title={spend.rateHint} action={<Wallet className="size-3.5 opacity-70" />}>
        <div
          className="tnum truncate text-lg font-semibold tracking-tight"
          title={spend.rateHint ? `${spend.totalText}（${spend.rateHint}）` : spend.totalText}
        >
          {spend.totalText}
        </div>
        <div className="tnum truncate text-xs text-muted-foreground" title={spend.breakdownText}>
          {spend.breakdownText}
        </div>
      </SummaryCard>
    </Tiles>
  )
}
