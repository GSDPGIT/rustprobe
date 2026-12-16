import { useTimeRange } from "@/components/TimeRange"
import { Flow } from "@/components/Layout"
import { fetchNodeHistory } from "@/lib/fleetClient"
import { lazyWidget, useSeries } from "@/lib/lifetime"
import { useI18n } from "@/lib/i18n"

const useChart = lazyWidget(() => import("@/components/TelemetryPlots"))

export function LazyLatencyPanel({ nodeId }: { nodeId: number }) {
  const { en: isEn, ja: isJa } = useI18n()
  const { hours, picker: timeChoices } = useTimeRange()
  const [Widget] = useChart(true)
  const { data, loading, err } = useSeries(
    `${nodeId}@${hours}`, () => fetchNodeHistory(nodeId, hours, "ping", 480), true,
  )
  const picker = (
    <Flow inline align="stretch" gap={0} className="rounded-md bg-muted/70 p-0.5 text-[11px]" onClick={(ev) => ev.stopPropagation()}>
      {timeChoices("inline", isEn ? "en" : isJa ? "ja" : undefined)}
    </Flow>
  )

  return (
    <div className="pt-1" onClick={(ev) => ev.stopPropagation()}>
      {loading || !Widget ? (
        <Flow gap={0} className="h-[220px] justify-center rounded-lg border border-border/60 bg-card/60 text-xs text-muted-foreground">
          <span className="mr-2 size-2 rounded-full bg-brand dot-pulse" />
          {isEn ? "Loading latency & packet-loss chart..." : isJa ? "遅延・パケットロスグラフを読み込み中…" : "正在加载延迟与丢包图…"}
        </Flow>
      ) : err ? (
        <div className="rounded-lg border border-danger/30 bg-danger/[0.04] py-6 text-center text-xs text-danger">
          {isEn ? `Chart failed: ${err}` : isJa ? `読み込み失敗: ${err}` : `延迟图表加载失败：${err}`}
        </div>
      ) : data && Widget ? (
        <Widget
          ping={data.ping}
          probes={data.probes}
          loss={data.loss}
          probeMeta={data.probe_meta}
          hours={hours}
          compact
          embedded
          headerExtra={picker}
        />
      ) : null}
    </div>
  )
}
