import type { MatrixCell, MatrixTask, Node } from "@/lib/fleetClient"
import { cn } from "@/lib/classNames"
import { type ComponentChildren, Action, Flow, Inline } from "./Layout"
import { CountryFlag } from "./NodeSignals"
import { isInMaintenance } from "@/lib/readings"
import { IconRefresh } from "./Glyphs"

export const CYAN_PILL = "bg-[oklch(0.68_0.14_205/0.14)] text-[oklch(0.46_0.13_210)] dark:text-[oklch(0.78_0.13_205)] ring-[oklch(0.68_0.14_205/0.28)]"
const tones = {
  timeout: "bg-danger/16 text-danger ring-danger/30",
  bad: "bg-danger/14 text-danger ring-danger/28",
  warn: "bg-warn/15 text-warn ring-warn/30",
  fair: CYAN_PILL,
  good: "bg-online/14 text-online ring-online/28",
}

export function quality(cell?: MatrixCell) {
  if (!cell || cell.latest === null || cell.latest < 0 || cell.loss >= 100) return "timeout"
  if (cell.latest >= 220 || cell.loss >= 10) return "bad"
  if (cell.latest >= 120 || cell.loss >= 3) return "warn"
  return cell.latest >= 50 ? "fair" : "good"
}
export const cellStyle = (cell?: MatrixCell) => tones[quality(cell)]

type InteractiveRow = { open: (id: number) => void; warm?: () => void }

// The two modes share task order, row keys and the sticky identity column.
// Only the full probe page exposes detail links and extra summary cells.
export function matrixRow(node: Node, tasks: MatrixTask[], cells?: Record<string, MatrixCell>, detail?: InteractiveRow, ...summary: ComponentChildren[]) {
  const open = detail?.open
  const dot = detail && (isInMaintenance(node) ? "bg-maint" : node.online ? "bg-online" : "bg-danger")
  const heading = detail
    ? "sticky left-0 z-1 cursor-pointer bg-card/95 px-3.5 py-2.5 font-medium text-foreground backdrop-blur-xs hover:text-brand"
    : "sticky left-0 z-1 bg-card/95 px-3.5 py-2 font-medium text-foreground"
  return <tr key={node.id} className={detail ? "transition-colors hover:bg-accent/40" : "hover:bg-accent/30"}>
    <td onPointerEnter={detail?.warm} onClick={open && (() => open(node.id))} className={heading}>
      <Flow>
        {dot && <span className={cn("size-2 shrink-0 rounded-full", dot)} />}
        <CountryFlag code={node.country} />
        <span className={detail ? "max-w-32 truncate sm:max-w-44" : "max-w-44 truncate"} title={detail && node.name}>{node.name}</span>
      </Flow>
    </td>
    {summary}
    {matrixCells(node, tasks, cells, open)}
  </tr>
}

// Render directly in each row: large matrices need no component instance per measurement.
export function matrixCells(node: Node, tasks: MatrixTask[], cells?: Record<string, MatrixCell>, open?: (id: number) => void) {
  return tasks.map(task => {
    const c = cells?.[task.id]
    const ok = c && c.latest !== null && c.latest >= 0 && c.loss < 100
    const value = c && <>
      <span>{ok ? `${Math.round(c.latest!)} ms` : "超时"}</span>
      {ok && c.jitter != null && (!open || c.jitter >= 0) && <span className="text-[10px] opacity-75">±{Math.round(c.jitter)}</span>}
      {open && ok && c.loss >= 0.05 && <span className="text-[10px] font-semibold opacity-90">· {c.loss.toFixed(1)}%</span>}
    </>
    const title = c && open ? (ok ?
      `${node.name} → ${task.name} (${task.kind.toUpperCase()})\n最新: ${c.latest} ms · 均值: ${c.avg ?? "—"} ms${c.jitter != null ? ` · 抖动: ±${c.jitter} ms` : ""} · 丢包: ${c.loss.toFixed(1)}%` :
      `${node.name} → ${task.name}\n探测超时或节点离线 (丢包 ${c.loss.toFixed(0)}%)`) : undefined
    return <td key={task.id} className="p-1.5 text-center">
      {!c ? <span className="text-muted-foreground/45">—</span> : open
        ? <Flow onClick={() => open(node.id)} title={title} numeric gap={1}
            className={cn("mx-auto cursor-pointer justify-center rounded-md px-2 py-1.5 font-medium ring-1 ring-inset transition-transform hover:scale-[1.02]", cellStyle(c))}>{value}</Flow>
        : <Inline numeric className={cn("justify-center rounded-md px-2 py-1 font-medium ring-1 ring-inset", cellStyle(c))}>{value}</Inline>}
    </td>
  })
}

type RefreshProps = { compact?: boolean; title: string; loading: boolean; onClick: () => void }
export const Refresh = ({ compact, loading, ...props }: RefreshProps) => (
  <Action layout={compact ? "iconSm" : "icon"} {...props} className="rounded-lg border bg-card text-muted-foreground transition-colors hover:text-foreground">
    <IconRefresh className={cn("size-3.5", loading && "animate-spin")} />
  </Action>
)
