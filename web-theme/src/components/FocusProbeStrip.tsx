import { Flow, Stack } from "@/components/Layout"
import { useState } from "preact/hooks"
import type { FocusProbeItem, PublicPushCheck } from "@/lib/fleetClient"
import type { PlaceholderColor, ProbePlaceholderConfig } from "@/lib/appearanceSchema"
import { cn } from "@/lib/classNames"
import { useI18n } from "@/lib/i18n"

type StripBar = {
  ts: number | null
  ms: number | null
  ok: boolean
  msg?: string
}

type NormalizedStrip = {
  key: string
  title: string
  chain: string
  latestMs: number | null
  stale: boolean
  down: boolean
  failRate: number
  failLabel: string
  slots: number
  bars: StripBar[]
}

const HHMMSS = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
})

function toMsTs(ts: number): number {
  return ts > 0 && ts < 1e12 ? ts * 1000 : ts
}

/** Normal successful probes use green (<200ms) / amber (>=200ms) ONLY; red is reserved strictly for failures. */
function latencyToneText(ms: number | null, stale: boolean, down = false): string {
  if (down) return "text-danger"
  if (stale) return "text-warn"
  if (ms === null) return "text-online"
  return ms < 200 ? "text-online" : "text-warn"
}

function barToneFill(bar: StripBar): string {
  if (bar.ts === null) return "fill-muted-foreground/15"
  if (!bar.ok) return "fill-danger"
  if (bar.ms === null) return "fill-online/80"
  return bar.ms < 200 ? "fill-online" : "fill-warn"
}

const PLACEHOLDER_COLOR_STYLES: Record<
  PlaceholderColor,
  { dot: string; text: string; bar: string; badge: string }
> = {
  red: {
    dot: "bg-danger",
    text: "text-danger",
    bar: "fill-danger/85",
    badge: "bg-danger/10 text-danger",
  },
  green: {
    dot: "bg-online",
    text: "text-online",
    bar: "fill-online/85",
    badge: "bg-online/10 text-online",
  },
  amber: {
    dot: "bg-warn",
    text: "text-warn",
    bar: "fill-warn/85",
    badge: "bg-warn/12 text-warn",
  },
  blue: {
    dot: "bg-blue-500",
    text: "text-blue-600 dark:text-blue-400",
    bar: "fill-blue-500/85",
    badge: "bg-blue-500/12 text-blue-600 dark:text-blue-400",
  },
  cyan: {
    dot: "bg-cyan-500",
    text: "text-cyan-600 dark:text-cyan-400",
    bar: "fill-cyan-500/85",
    badge: "bg-cyan-500/12 text-cyan-600 dark:text-cyan-400",
  },
  violet: {
    dot: "bg-violet-500",
    text: "text-violet-600 dark:text-violet-400",
    bar: "fill-violet-500/85",
    badge: "bg-violet-500/12 text-violet-600 dark:text-violet-400",
  },
  muted: {
    dot: "bg-muted-foreground/60",
    text: "text-muted-foreground",
    bar: "fill-muted-foreground/35",
    badge: "bg-muted text-muted-foreground",
  },
}

const STRIP_VB_W = 300
const STRIP_VB_H = 18

function stripGeometry(slots: number) {
  const slotW = STRIP_VB_W / slots
  const gap = slotW * 0.3
  const barW = slotW - gap
  const rx = slots >= 45 ? 0.85 : 1.5
  return { slotW, gap, barW, rx }
}

function padBars(raw: StripBar[], slots: number): StripBar[] {
  const sliced = raw.slice(-slots)
  if (sliced.length >= slots) return sliced
  const padCount = slots - sliced.length
  const empty: StripBar[] = Array.from({ length: padCount }, () => ({ ts: null, ms: null, ok: true }))
  return [...empty, ...sliced]
}

function SingleProbeStrip({ strip, isEn }: { strip: NormalizedStrip; isEn: boolean }) {
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null)

  const maxMs = strip.bars.reduce((hi, b) => (b.ok && b.ms !== null ? Math.max(hi, b.ms) : hi), 0)
  const scaleCeil = Math.max(maxMs, 100)
  const hovered = hoveredIdx !== null ? strip.bars[hoveredIdx] : null
  const alignClass =
    hoveredIdx === null
      ? "left-1/2 -translate-x-1/2"
      : hoveredIdx < strip.slots * 0.28
        ? "left-0"
        : hoveredIdx > strip.slots * 0.72
          ? "right-0"
          : "left-1/2 -translate-x-1/2"

  return (
    <Stack
      space={1} className="relative"
      onPointerLeave={() => setHoveredIdx(null)}
    >
      {/* Floating crisp tooltip right above strip; pointer-events-none so card remains 100% clickable */}
      {hovered && hovered.ts !== null && (
        <div
          className={cn(
            "pointer-events-none absolute bottom-full z-20 mb-1.5 max-w-[230px] rounded-lg border border-border/80 bg-popover px-2.5 py-1.5 text-[10.5px] shadow-lg backdrop-blur-xs",
            alignClass,
          )}
        >
          <Flow split gap={2.5} className="tnum whitespace-nowrap">
            <span className="text-muted-foreground">{HHMMSS.format(toMsTs(hovered.ts))}</span>
            <span className={cn("font-semibold", hovered.ok ? latencyToneText(hovered.ms, false) : "text-danger")}>
              {hovered.ok ? (hovered.ms !== null ? `${Math.round(hovered.ms)} ms` : (isEn ? "OK" : "正常")) : (isEn ? "Failed" : "请求失败")}
            </span>
          </Flow>
          {hovered.msg && (
            <div className="mt-0.5 truncate text-[10px] text-muted-foreground">{hovered.msg}</div>
          )}
          {strip.chain && (
            <div className="mt-0.5 truncate border-t border-border/50 pt-0.5 text-[9.5px] text-muted-foreground/90">
              {strip.chain}
            </div>
          )}
        </div>
      )}

      {/* Header row: Title + latest ms on left, failure/loss rate on right */}
      <Flow split className="tnum text-[10.5px]">
        <Flow shrinkable gap={1.5}>
          <span
            className={cn(
              "size-1.5 shrink-0 rounded-full",
              strip.down || strip.failRate >= 50
                ? "bg-danger"
                : strip.stale || strip.failRate > 0
                  ? "bg-warn"
                  : "bg-online",
            )}
          />
          <span className="truncate font-medium text-foreground/90" title={strip.chain ? `${strip.title} · ${strip.chain}` : strip.title}>
            {strip.title}
          </span>
          <span className={cn("shrink-0 font-semibold", latencyToneText(strip.latestMs, strip.stale, strip.down))}>
            {strip.down
              ? (isEn ? "Fail" : "失败")
              : strip.stale
                ? (isEn ? "Stale" : "已过期")
                : strip.latestMs !== null
                  ? `${Math.round(strip.latestMs)} ms`
                  : strip.bars.some((b) => b.ts !== null && b.ok)
                    ? (isEn ? "OK" : "正常")
                    : "—"}
          </span>
        </Flow>
        <span
          className={cn(
            "shrink-0 font-medium",
            strip.failRate <= 0
              ? "text-online"
              : strip.failRate < 10
                ? "text-warn"
                : "text-danger",
          )}
        >
          {strip.failLabel} {strip.failRate.toFixed(1)}%
        </span>
      </Flow>

      {/* Anti-aliased SVG vector strip: exact proportional bar & gap widths across all widths & Windows DPI */}
      <svg
        viewBox={`0 0 ${STRIP_VB_W} ${STRIP_VB_H}`}
        preserveAspectRatio="none"
        shape-rendering="geometricPrecision"
        className="block h-[18px] w-full"
        role="img"
        aria-label={`${strip.title} 探测状态条`}
      >
        {(() => {
          const { slotW, gap, barW, rx } = stripGeometry(strip.slots)
          return strip.bars.map((bar, idx) => {
            const isEmpty = bar.ts === null
            const hRatio = isEmpty
              ? 0.24
              : !bar.ok
                ? 1
                : bar.ms !== null
                  ? Math.min(1, Math.max(0.36, bar.ms / scaleCeil))
                  : 0.62
            const barH = STRIP_VB_H * hRatio
            const x = idx * slotW + gap / 2
            const y = STRIP_VB_H - barH
            const active = hoveredIdx === idx && !isEmpty
            return (
              <g key={idx} onPointerEnter={() => !isEmpty && setHoveredIdx(idx)}>
                <rect x={idx * slotW} y={0} width={slotW} height={STRIP_VB_H} fill="transparent" />
                <rect
                  x={x}
                  y={y}
                  width={barW}
                  height={barH}
                  rx={rx}
                  className={cn(
                    "transition-opacity duration-100",
                    barToneFill(bar),
                    active ? "opacity-100" : isEmpty ? "opacity-55" : "opacity-85",
                  )}
                />
              </g>
            )
          })
        })()}
      </svg>
    </Stack>
  )
}

function PlaceholderProbeStrip({
  title,
  label,
  color,
  slots,
}: {
  title: string
  label: string
  color: PlaceholderColor
  slots: number
}) {
  const tone = PLACEHOLDER_COLOR_STYLES[color] ?? PLACEHOLDER_COLOR_STYLES.red
  const safeTitle = title.trim() || "OpenAI 响应"
  const safeLabel = label.trim() || "关闭"

  return (
    <Stack space={1} title={`${safeTitle} · ${safeLabel}`}>
      <Flow split className="tnum text-[10.5px]">
        <Flow shrinkable gap={1.5}>
          <span className={cn("size-1.5 shrink-0 rounded-full", tone.dot)} />
          <span className="truncate font-medium text-foreground/90">{safeTitle}</span>
        </Flow>
        <span className={cn("shrink-0 rounded px-1.5 py-px text-[9.5px] font-medium", tone.badge)}>
          {safeLabel}
        </span>
      </Flow>

      <svg
        viewBox={`0 0 ${STRIP_VB_W} ${STRIP_VB_H}`}
        preserveAspectRatio="none"
        shape-rendering="geometricPrecision"
        className="block h-[18px] w-full"
        role="img"
        aria-label={`${safeTitle} ${safeLabel}`}
      >
        {(() => {
          const { slotW, gap, barW, rx } = stripGeometry(slots)
          const barH = STRIP_VB_H * 0.72
          const y = STRIP_VB_H - barH
          return Array.from({ length: slots }, (_, idx) => (
            <rect
              key={idx}
              x={idx * slotW + gap / 2}
              y={y}
              width={barW}
              height={barH}
              rx={rx}
              className={tone.bar}
            />
          ))
        })()}
      </svg>
    </Stack>
  )
}

/**
 * Home card focus probe micro-bar strip (Item 1) + uniform placeholder strip ("假卡片").
 * Renders bound E2E push checks first, then pinned ping probes, using a unified
 * customizable bar slot count (12–60, default 24) capped at 2 compact strips.
 * When a node has neither pushChecks nor focusProbes and `placeholder.probe_placeholder_enabled`
 * is true, renders a clean uniform placeholder bar strip without failure tooltips.
 */
export function FocusProbeStrip({
  pushChecks,
  focusProbes,
  slots = 24,
  pushSlots,
  placeholder,
  className,
}: {
  pushChecks?: PublicPushCheck[]
  focusProbes?: FocusProbeItem[]
  slots?: number
  pushSlots?: number
  placeholder?: ProbePlaceholderConfig
  className?: string
}) {
  const { lang } = useI18n()
  const isEn = lang.startsWith("en")
  const barSlots = Math.min(60, Math.max(12, Math.round(Number.isFinite(slots) ? slots : 24)))
  const pushBarSlots = Math.min(
    60,
    Math.max(12, Math.round(Number.isFinite(pushSlots) ? (pushSlots as number) : barSlots)),
  )
  const strips: NormalizedStrip[] = []

  if (pushChecks && pushChecks.length > 0) {
    for (const pm of pushChecks) {
      if (strips.length >= 2) break
      const samples = Array.isArray(pm.samples) ? pm.samples : []
      const failCount = samples.filter((s) => !s.ok).length
      const isDown = pm.last_status === "fail" || pm.last_status === "down"
      const computedFailRate =
        pm.fail_rate_1h != null && Number.isFinite(pm.fail_rate_1h)
          ? pm.fail_rate_1h
          : samples.length > 0
            ? (failCount / samples.length) * 100
            : isDown
              ? 100
              : 0
      strips.push({
        key: `push-${pm.id}`,
        title: pm.name,
        chain: pm.chain || "",
        latestMs: isDown ? null : pm.last_ping_ms,
        stale: !isDown && (pm.stale || pm.last_status === "pending"),
        down: isDown,
        failRate: computedFailRate,
        failLabel: isEn ? "Fail" : "请求失败率",
        slots: pushBarSlots,
        bars: padBars(
          samples.map((s) => ({ ts: s.ts, ms: s.ping_ms, ok: s.ok, msg: s.msg })),
          pushBarSlots,
        ),
      })
    }
  }

  if (focusProbes && focusProbes.length > 0) {
    for (const fp of focusProbes) {
      if (strips.length >= 2) break
      const bars = Array.isArray(fp.bars) ? fp.bars : []
      const lastBar = bars.length > 0 ? bars[bars.length - 1] : null
      const latestFailed = lastBar !== null && !lastBar.ok
      strips.push({
        key: `ping-${fp.task_id}`,
        title: fp.name,
        chain: fp.chain || "",
        latestMs: latestFailed ? null : fp.latest_ms,
        stale: false,
        down: latestFailed,
        failRate: Number.isFinite(fp.fail_rate) ? fp.fail_rate : 0,
        failLabel: fp.kind === "http" ? (isEn ? "Fail" : "请求失败率") : (isEn ? "Loss" : "丢包率"),
        slots: barSlots,
        bars: padBars(
          bars.map((b) => ({ ts: b.ts, ms: b.ms, ok: b.ok })),
          barSlots,
        ),
      })
    }
  }

  const hasNodeProbe = Boolean(focusProbes && focusProbes.length > 0)
  const showPlaceholder = !hasNodeProbe && Boolean(placeholder?.probe_placeholder_enabled) && strips.length < 2

  if (strips.length === 0 && !showPlaceholder) return null

  return (
    <div className={cn("space-y-2", className ?? "mt-3 border-t border-border/70 pt-2.5")}>
      {strips.map((strip) => (
        <SingleProbeStrip key={strip.key} strip={strip} isEn={isEn} />
      ))}
      {showPlaceholder && placeholder && (
        <PlaceholderProbeStrip
          title={placeholder.probe_placeholder_title}
          label={placeholder.probe_placeholder_label}
          color={placeholder.probe_placeholder_color}
          slots={barSlots}
        />
      )}
    </div>
  )
}
