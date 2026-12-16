import { createElement } from "react"
import { Flow } from "@/components/ui/layout"
import { ActionMenu } from "@/components/ui/AnchorPanel"
import { Badge } from "@/components/ui"
import type { ComponentProps, ReactNode } from "react"
import { buttonProps } from "@/components/ui/ActionButton"
import { Wrench } from "lucide-react"

export type PillTone = "ok" | "warn" | "crit" | "info" | "neutral"

const TONE_CLS: Record<PillTone, string> = {
  ok: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  warn: "border-near/40 bg-near/10 text-near",
  crit: "border-over/40 bg-over/10 text-over",
  info: "border-cyan-500/40 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300",
  neutral: "border-border text-muted-foreground",
}

export const MUTE_WINDOWS: readonly { hours: number; label: string }[] = [
  { hours: 1, label: "维护 1 小时" }, { hours: 4, label: "维护 4 小时" }, { hours: 24, label: "维护 24 小时" }, { hours: 0, label: "取消维护" },
]

export const levelTextClass = (val: number, warn = 80, crit = 92, bold = false): string =>
  val >= crit ? `text-over${bold ? " font-medium" : ""}` : val >= warn ? `text-near${bold ? " font-medium" : ""}` : ""

export const levelBarClass = (val: number, warn = 80, crit = 92): string =>
  val >= crit ? "bg-over" : val >= warn ? "bg-near" : "bg-primary"

export const StatusPill = ({ tone = "neutral", mono = false, className = "", title, children }: {
  tone?: PillTone; mono?: boolean; className?: string; title?: string; children: ReactNode
}) => (
  <Badge variant="outline" title={title} className={`px-1.5 py-0 text-[10px] font-normal ${mono ? "font-mono" : ""} ${TONE_CLS[tone]} ${className}`.trim()}>{children}</Badge>
)

export const UsageBar = ({ percent, warn = 80, crit = 92, barColor }: { percent: number; warn?: number; crit?: number; barColor?: string }) => {
  const clamped = Math.max(0, Math.min(100, percent))
  return <div className="h-1.5 overflow-hidden rounded-full bg-muted"><div className={`h-full rounded-full transition-all ${barColor ?? levelBarClass(clamped, warn, crit)}`} style={{ width: `${clamped}%` }} /></div>
}

export const SectionHeader = ({ icon, title, right }: { icon?: ReactNode; title: ReactNode; right?: ReactNode }) => (
  <Flow split><h3 className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">{icon}{title}</h3>{right}</Flow>
)

type InfoProps = Pick<React.ComponentProps<"div">, "title" | "className" | "key" | "children">
export const InfoCard = (props: InfoProps) => infoCard(props)
export function infoCard({ className = "", ...rest }: InfoProps, ...slots: ReactNode[]) {
  const style = `rounded-lg border bg-muted/20 p-3 text-xs ${className}`.trim()
  return createElement("div", { className: style, ...rest }, ...slots)
}

export const MuteMenuPopover = ({ includeCancel = true, align = "end", side, widthClass = "w-36", onSelect, trigger }: {
  includeCancel?: boolean; align?: "start" | "center" | "end"
  side?: "top" | "bottom" | "left" | "right"; widthClass?: string; onSelect: (hours: number) => void; trigger: ComponentProps<typeof ActionMenu>["trigger"]
}) => (
  <ActionMenu trigger={trigger} onSelect={onSelect} align={align} side={side} className={`${widthClass} p-1`}>
    {(choose) => MUTE_WINDOWS.map(({ hours, label }) => hours > 0 || includeCancel ? (
      <button key={hours} type="button" onClick={() => choose(hours)} className="flex w-full items-center rounded-sm px-2.5 py-1.5 text-left text-xs hover:bg-accent">{label}</button>
    ) : null)}
  </ActionMenu>
)

const muteTrigger = (muted: boolean) => ({
    ...buttonProps({ variant: "ghost", size: "icon", className: muted ? "text-cyan-600 dark:text-cyan-400" : "" }),
    type: "button" as const,
    title: muted ? "维护静默中（点击调整或取消）" : "设置计划维护静默窗口",
    "aria-label": "设置计划维护静默窗口",
    children: <Wrench />,
  })

const mute = muteTrigger(false)
const unmute = muteTrigger(true)
export const RowMuteButton = ({ muted, onPick }: { muted: boolean; onPick: (hours: number) => void }) => (
  <MuteMenuPopover includeCancel={muted} onSelect={onPick} trigger={muted ? unmute : mute} />
)
