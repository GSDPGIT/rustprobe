import { Box } from "@/components/Layout"
import type { Node } from "@/lib/fleetClient"
import { baseOf, bytes, capacityPercent, compactBytes, FOREVER, monthUsage, percent } from "@/lib/readings"

type Tone = { fill: string; text: string }

function pickTone(pct: number): Tone {
  if (pct >= 90) return { fill: "bg-danger/28 dark:bg-danger/35", text: "text-danger" }
  if (pct >= 75) return { fill: "bg-warn/28 dark:bg-warn/35", text: "text-warn" }
  return { fill: "bg-brand/20 dark:bg-brand/28", text: "text-foreground/90" }
}

const clampPct = (v: number, ceiling = 100) => Math.max(0, Math.min(ceiling, v))

const track = "relative h-5 w-full overflow-hidden rounded-md bg-bar-track ring-1 ring-inset ring-border/50"
const layer = "absolute inset-0 origin-left transition-transform duration-300 ease-out will-change-transform"
const caption = "tnum relative z-1 flex h-full items-center justify-between px-1.5 text-[11px] leading-none font-medium"

const fill = (width: number, color: string) => (
  <div className={`${layer} ${color}`} style={{ transform: `scaleX(${width / 100})` }} />
)

/** Both layouts use the same measurements. Only precision, spacing and hints differ. */
export function resourceBars(node: Node, live: Node["metrics"], trafficHint?: string) {
  const compact = trafficHint !== undefined
  function bar(value: number | null, title?: string, extra = 0, label?: string) {
    const primary = clampPct(value ?? 0)
    const tone = pickTone(primary)
    const text = label ?? (value === null ? "—" : `${value.toFixed(compact ? 0 : 1)}%`)
    const barEl = (
      <Box title={title} className={track}>
        {extra > 0 && primary < 100 && fill(clampPct(primary + extra), "bg-brand/10 dark:bg-brand/14")}
        {fill(primary, tone.fill)}
        <span className={`${caption} ${tone.text}`}><span className="truncate">{text}</span></span>
      </Box>
    )
    return barEl
  }

  const used = monthUsage(node)
  const unitBase = baseOf(node)
  const cap = node.traffic_limit
  const limit = cap > 0 ? compactBytes(cap, unitBase) : FOREVER
  const cached = live?.mem_cached ? ` (+${bytes(live.mem_cached)})` : ""
  const memory = capacityPercent(live?.mem_used, live?.mem_total ?? 0)
  const disk = capacityPercent(live?.disk_used, live?.disk_total ?? 0)
  const bars = {
    cpu: bar(live?.cpu ?? null, compact ? `CPU (${node.cpu_cores}C)` : undefined),
    memory: bar(
      memory ?? null,
      live && memory !== undefined ? `${bytes(live.mem_used)}${cached} / ${bytes(live.mem_total)}` : undefined,
      live && memory !== undefined ? capacityPercent(live.mem_cached, live.mem_total) ?? 0 : 0,
    ),
    disk: bar(
      disk ?? null,
      compact && live && disk !== undefined ? `${bytes(live.disk_used)} / ${bytes(live.disk_total)}` : undefined,
    ),
    traffic: bar(cap > 0 ? percent(used, cap) : null, trafficHint, 0,
      `${compactBytes(used, unitBase)}${compact ? "/" : " / "}${limit}`),
  }
  return bars
}
