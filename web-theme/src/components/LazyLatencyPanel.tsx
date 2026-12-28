import { useTimeRange } from "@/components/TimeRange"
import { Action, Box, Flow } from "@/components/Layout"
import { WidgetFailure } from "./WidgetFailure"
import { fetchNodeHistory } from "@/lib/fleetClient"
import { lazyWidget, useRef, useSeries, useState } from "@/lib/lifetime"
import { useI18n } from "@/lib/i18n"

const useChart = lazyWidget(() => import("@/components/TelemetryPlots"))

export function LazyLatencyPanel({ nodeId }: { nodeId: number }) {
  const { en: isEn, ja: isJa, t } = useI18n()
  const { hours, picker: timeChoices } = useTimeRange()
  const [Widget, warm, failed] = useChart(true)
  const key = `${nodeId}@${hours}`
  const [attempt, setAttempt] = useState(0)
  const refresh = useRef("")
  function retry() {
    refresh.current = key
    setAttempt(v => v + 1)
  }
  const { data, loading, err } = useSeries(`${key}/${attempt}`, () => {
    const force = refresh.current === key
    refresh.current = ""
    return fetchNodeHistory(nodeId, hours, "ping", 480, force)
  }, true)
  const ready = !loading && !err && !!data?.ping.length && !!Widget
  const canRetry = !failed && !loading && (!data?.ping.length || !!data.unavailableProbes?.length)
  const picker = (
    <Flow inline wrap align="stretch" gap={0} className="rounded-md bg-muted/70 p-0.5 text-[11px]" onClick={(ev) => ev.stopPropagation()}>
      {timeChoices("inline", isEn ? "en" : isJa ? "ja" : undefined, true)}
      {canRetry && <Action className="px-2 text-brand underline" onClick={retry}>{t("spRetryLoad")}</Action>}
    </Flow>
  )

  const panel = (
    <Box className="pt-1" onClick={(ev) => ev.stopPropagation()}>
      {!ready && picker}
      {failed ? <WidgetFailure retry={warm} />
        : err ? <div role="alert" className="rounded-lg border border-danger/30 bg-danger/[0.04] py-6 text-center text-xs text-danger">{isEn ? `Chart failed: ${err}` : isJa ? `読み込み失敗: ${err}` : `延迟图表加载失败：${err}`}</div>
        : loading || !Widget ? (
        <Flow gap={0} className="h-[220px] justify-center rounded-lg border border-border/60 bg-card/60 text-xs text-muted-foreground">
          <span className="mr-2 size-2 rounded-full bg-brand dot-pulse" />
          {isEn ? "Loading latency & packet-loss chart..." : isJa ? "遅延・パケットロスグラフを読み込み中…" : "正在加载延迟与丢包图…"}
        </Flow>
      ) : data ? (
          <Widget ping={data.ping} probes={data.probes} loss={data.loss} unavailableProbes={data.unavailableProbes}
            probeMeta={data.probe_meta} hours={hours} compact embedded headerExtra={picker} onRefresh={retry} />
        ) : null}
    </Box>
  )
  return panel
}
