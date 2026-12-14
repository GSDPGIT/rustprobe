import { cn } from "@/lib/classNames"

type Tone = { fill: string; text: string }

function pickTone(pct: number): Tone {
  if (pct >= 90) return { fill: "bg-danger/28 dark:bg-danger/35", text: "text-danger" }
  if (pct >= 75) return { fill: "bg-warn/28 dark:bg-warn/35", text: "text-warn" }
  return { fill: "bg-brand/20 dark:bg-brand/28", text: "text-foreground/90" }
}

const clampPct = (v: number, ceiling = 100) => Math.max(0, Math.min(ceiling, v))

export interface MiniBarProps {
  pct: number | null
  secondaryPct?: number | null
  label?: string
  tooltip?: string
  className?: string
}

/** Inline GPU-composited progress bar used by compact list & fleet table cells. */
export function MiniBar({ pct, secondaryPct, label, tooltip, className }: MiniBarProps) {
  const primary = pct === null ? 0 : clampPct(pct)
  const extra = pct !== null && secondaryPct ? clampPct(secondaryPct, 100 - primary) : 0
  const tone = pickTone(primary)
  const caption = label ?? (pct === null ? "—" : `${pct.toFixed(1)}%`)

  return (
    <div
      title={tooltip}
      className={cn(
        "relative h-5 w-full overflow-hidden rounded-md bg-bar-track ring-1 ring-inset ring-border/50",
        className,
      )}
    >
      {extra > 0 && (
        <div
          className="absolute inset-0 origin-left bg-brand/10 dark:bg-brand/14 transition-transform duration-300 ease-out will-change-transform"
          style={{ transform: `scaleX(${(primary + extra) / 100})` }}
        />
      )}
      <div
        className={cn(
          "absolute inset-0 origin-left transition-transform duration-300 ease-out will-change-transform",
          tone.fill,
        )}
        style={{ transform: `scaleX(${primary / 100})` }}
      />
      <span
        className={cn(
          "tnum relative z-1 flex h-full items-center justify-between px-1.5 text-[11px] leading-none font-medium",
          tone.text,
        )}
      >
        <span className="truncate">{caption}</span>
      </span>
    </div>
  )
}
