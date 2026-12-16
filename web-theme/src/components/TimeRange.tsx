import { useState } from "preact/hooks"
import { Action } from "./Layout"
import { cn } from "@/lib/classNames"

const presets = [
  { hours: 1, label: "1小时", en: "1h", ja: "1時間" },
  { hours: 6, label: "6小时", en: "6h", ja: "6時間" },
  { hours: 24, label: "1天", en: "1d", ja: "1日" },
  { hours: 168, label: "7天", en: "7d", ja: "7日" },
]

type WindowChoice = { hours: number; label: string; ja?: string; en?: string }
const formats = {
  full: "rounded-md px-2 py-1 text-[11px]",
  compact: "rounded-md px-2 py-0.5",
  inline: "rounded px-2 py-0.5",
}

export function useTimeRange(ranges: WindowChoice[] = presets) {
  const [hours, choose] = useState(() => ranges.some(r => r.hours === 24) ? 24 : ranges[0].hours)
  const picker = (format: keyof typeof formats, lang?: "en" | "ja", pressed = false) =>
    ranges.map(r => {
      const selected = hours === r.hours
      const tone = selected ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground"
      return <Action key={r.hours} aria-pressed={pressed ? selected : undefined} onClick={() => choose(r.hours)}
        className={cn(formats[format], "font-medium transition-colors", tone)}>{(lang && r[lang]) ?? r.label}</Action>
    })
  return { hours, picker }
}
