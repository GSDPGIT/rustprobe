import { Action, Flow } from "@/components/Layout"
import { useState } from "preact/hooks"
import { fetchNodeHistory } from "@/lib/fleetClient"
import { lazyWidget, useSeries } from "@/lib/lifetime"
import { cn } from "@/lib/classNames"
import { useI18n } from "@/lib/i18n"

const useChart = lazyWidget(() => import("@/components/TelemetryPlots").then(m => m.LatencyChart))

const WINDOW_PRESETS = [
  { hours: 1, zh: "1小时", en: "1h", ja: "1時間" },
  { hours: 6, zh: "6小时", en: "6h", ja: "6時間" },
  { hours: 24, zh: "1天", en: "1d", ja: "1日" },
  { hours: 168, zh: "7天", en: "7d", ja: "7日" },
] as const

export function LazyLatencyPanel({ nodeId }: { nodeId: number }) {
  const { lang } = useI18n()
  const isEn = lang.startsWith("en")
  const isJa = lang.startsWith("ja")
  const [hours, setHours] = useState(24)
  const [Widget] = useChart(true)
  const { data, loading, err } = useSeries(
    `${nodeId}@${hours}`, () => fetchNodeHistory(nodeId, hours, "ping", 480), true,
  )
  const picker = (
    <Flow inline align="stretch" gap={0} className="rounded-md bg-muted/70 p-0.5 text-[11px]" onClick={(ev) => ev.stopPropagation()}>
      {WINDOW_PRESETS.map((opt) => (
        <Action
          key={opt.hours}
          onClick={() => setHours(opt.hours)}
          className={cn(
            "rounded px-2 py-0.5 font-medium transition-colors",
            hours === opt.hours ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground",
          )}
        >
          {isEn ? opt.en : isJa ? opt.ja : opt.zh}
        </Action>
      ))}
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
