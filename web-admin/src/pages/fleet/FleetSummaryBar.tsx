import { useMemo, type ReactNode } from "react"
import { Activity, AlertTriangle, Share2, Wallet } from "lucide-react"

import { copy } from "@/components/FieldKit"
import { Card, Cluster, Row, Split, Tiles } from "@/components/ui"
import type { FxRates, Node } from "@/lib/controlClient"
import { bytes, estimateMonthlySpend, rate } from "@/lib/displayUnits"
import { type FleetThresholds, isNodeHighLoad, quotaToneClass } from "@/pages/fleet/FleetRow"

interface KpiCardSpec {
  id: string
  label: string
  right: ReactNode
  main: ReactNode
  sub: ReactNode
  cardTitle?: string
}

export function FleetSummaryBar({
  nodes,
  site,
  fxRates,
  thresholds,
}: {
  nodes: Node[]
  site: string
  fxRates: FxRates | null
  thresholds: FleetThresholds
}) {
  const stats = useMemo(() => {
    let online = 0
    let pub = 0
    let muted = 0
    let rxRate = 0
    let txRate = 0
    let monthRx = 0
    let monthTx = 0
    let alerts = 0
    let expiring = 0

    for (const item of nodes) {
      if (item.online) {
        online += 1
        if (item.metrics) {
          rxRate += item.metrics.net_rx
          txRate += item.metrics.net_tx
        }
      }
      if (item.public) pub += 1
      const inMaintenance = (item.mute_until ?? 0) > thresholds.nowSec
      if (inMaintenance) muted += 1
      monthRx += item.month_rx
      monthTx += item.month_tx
      const needsAttention =
        !inMaintenance &&
        (!item.online ||
          quotaToneClass(item, thresholds.warnAt) !== "" ||
          isNodeHighLoad(item, thresholds.cpuWarn, thresholds.memWarn, thresholds.diskWarn))
      if (needsAttention) alerts += 1
      if (item.expires_in !== null && item.expires_in <= thresholds.expiryDays) expiring += 1
    }

    return {
      online,
      pub,
      priv: nodes.length - pub,
      muted,
      rxRate,
      txRate,
      monthRx,
      monthTx,
      alerts,
      expiring,
      spend: estimateMonthlySpend(nodes, "CNY", fxRates?.rates, fxRates?.source),
    }
  }, [nodes, fxRates, thresholds])

  const badgeMarkdown = `![Fleet Status](${site.replace(/\/$/, "")}/api/badge/summary.svg)`
  const hasIssue = stats.alerts > 0 || stats.expiring > 0

  const cards: KpiCardSpec[] = [
    {
      id: "online",
      label: "在线节点",
      right: (
        <button
          type="button"
          onClick={() => copy(badgeMarkdown, "已复制全站状态 SVG 徽章 Markdown")}
          title="复制全站状态 SVG 徽章 Markdown"
          className="inline-flex items-center gap-1 rounded px-1 py-0.5 text-[11px] hover:bg-muted hover:text-foreground"
        >
          <Share2 className="size-3" /> 徽章
        </button>
      ),
      main: (
        <div className="tnum text-lg font-semibold tracking-tight">
          {stats.online} <span className="text-sm font-normal text-muted-foreground">/ {nodes.length}</span>
        </div>
      ),
      sub: (
        <div className="tnum text-xs text-muted-foreground">
          公开 {stats.pub} · 私有 {stats.priv}
          {stats.muted > 0 && <span className="text-cyan-600 dark:text-cyan-400"> · 维护 {stats.muted}</span>}
        </div>
      ),
    },
    {
      id: "throughput",
      label: "实时总速率",
      right: <Activity className="size-3.5 opacity-70" />,
      main: (
        <Cluster align="baseline" gap={0} className="tnum gap-x-2.5 gap-y-0.5 text-sm font-semibold">
          <span>↑ {rate(stats.txRate)}</span>
          <span className="text-muted-foreground">·</span>
          <span>↓ {rate(stats.rxRate)}</span>
        </Cluster>
      ),
      sub: (
        <div className="tnum truncate text-xs text-muted-foreground">
          本月 ↑ {bytes(stats.monthTx)} · ↓ {bytes(stats.monthRx)}
        </div>
      ),
    },
    {
      id: "alerts",
      label: "异常与到期预警",
      right: <AlertTriangle className={`size-3.5 ${hasIssue ? "text-near" : "opacity-60"}`} />,
      main: (
        <Row align="baseline" gap={3} className="tnum text-lg font-semibold tracking-tight">
          <span className={stats.alerts > 0 ? "text-over" : ""}>{stats.alerts} 异常</span>
          <span className="text-sm font-normal text-muted-foreground">·</span>
          <span className={stats.expiring > 0 ? "text-near" : ""}>{stats.expiring} 到期</span>
        </Row>
      ),
      sub: (
        <div className="tnum text-xs text-muted-foreground">
          {hasIssue ? `${thresholds.expiryDays} 天内到期自动汇总提醒` : "全站节点负载与账单正常"}
        </div>
      ),
    },
    {
      id: "spend",
      label: "月度总支出估算",
      cardTitle: stats.spend.rateHint,
      right: <Wallet className="size-3.5 opacity-70" />,
      main: (
        <div
          className="tnum truncate text-lg font-semibold tracking-tight"
          title={stats.spend.rateHint ? `${stats.spend.totalText}（${stats.spend.rateHint}）` : stats.spend.totalText}
        >
          {stats.spend.totalText}
        </div>
      ),
      sub: (
        <div className="tnum truncate text-xs text-muted-foreground" title={stats.spend.breakdownText}>
          {stats.spend.breakdownText}
        </div>
      ),
    },
  ]

  return (
    <Tiles gap={3} className="lg:grid-cols-4">
      {cards.map((c) => (
        <Card key={c.id} className="gap-1.5 px-4 py-3.5" title={c.cardTitle}>
          <Split gap={0} className="text-xs text-muted-foreground">
            <span>{c.label}</span>
            {c.right}
          </Split>
          {c.main}
          {c.sub}
        </Card>
      ))}
    </Tiles>
  )
}
