import { Copy, Pencil, Trash2 } from "lucide-react"
import { Badge, Button, FlexItem, Flow, Stack } from "@/components/ui"
import type { ReactNode } from "react"
import { copy, Command, Segments } from "@/components/FieldKit"
import type { CommandPlatform } from "@/lib/agentCommands"

export type StatusTone = "ok" | "warn" | "err" | "info" | "cyan" | "violet" | "muted"

const TONE_MAP: Record<StatusTone, string> = {
  ok: "border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  warn: "border-near/40 bg-near/10 text-near", err: "border-over/40 bg-over/10 text-over",
  info: "border-sky-500/35 bg-sky-500/10 text-sky-700 dark:text-sky-300",
  cyan: "border-cyan-500/40 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300",
  violet: "border-violet-500/35 bg-violet-500/10 text-violet-700 dark:text-violet-300",
  muted: "border-border text-muted-foreground",
}

export const StatusTag = ({ tone, children, title, className = "" }: { tone: StatusTone; children: ReactNode; title?: string; className?: string }) => (
  <Badge variant="outline" title={title} className={`font-normal ${TONE_MAP[tone]} ${className}`}>{children}</Badge>
)

export const SectionHeader = ({ icon, title, badge, description, action }: { icon?: ReactNode; title: ReactNode; badge?: ReactNode; description?: ReactNode; action?: ReactNode }) => (
  <Flow wrap split align="start" gap={3}>
    <FlexItem grow>
      <Flow wrap>{icon}<h3 className="text-sm font-medium">{title}</h3>{badge}</Flow>
      {description && <div className="mt-1 text-xs leading-relaxed text-muted-foreground">{description}</div>}
    </FlexItem>
    {action && <div className="shrink-0">{action}</div>}
  </Flow>
)

export const EmptyBox = ({ children, className = "" }: { children: ReactNode; className?: string }) => (
  <div className={`rounded-xl border border-dashed py-6 text-center text-xs text-muted-foreground ${className}`}>{children}</div>
)

export const CopyCommand = ({ command, secondary }: { command: string; secondary?: boolean }) => (
  <Button size={secondary ? "sm" : "default"} variant={secondary ? "secondary" : "default"}
    onClick={() => copy(command)} disabled={!command}>
    <Copy className="size-4" /> {secondary ? "复制命令" : "复制"}
  </Button>
)

export const CommandPanel = ({ title, platform, onPlatformChange, platformLabel = "目标平台", windows = "Windows", hint, command, placeholder, commandClass = "", actions }: {
  title?: ReactNode; platform: CommandPlatform; onPlatformChange: (next: CommandPlatform) => void; platformLabel?: string
  windows?: string; hint?: ReactNode; command: string; placeholder?: string; commandClass?: string; actions?: ReactNode
}) => (
  <Stack space={2.5}>
    <Flow wrap split>
      {title ? <h3 className="text-sm font-medium">{title}</h3> : hint && <p className="text-xs leading-relaxed text-muted-foreground">{hint}</p>}
      <Segments label={platformLabel} options={[{ key: "unix", label: "Linux / macOS / BSD" }, { key: "windows", label: windows }]} value={platform} onPick={onPlatformChange} />
    </Flow>
    {title && hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    <Command className={`${commandClass} ${command ? "" : "text-muted-foreground"}`}>{command || placeholder}</Command>
    {actions}
  </Stack>
)

export function downloadBlobFile(filename: string, content: string, mime: string) {
  const href = URL.createObjectURL(new Blob([content], { type: mime })), link = document.createElement("a")
  link.href = href; link.download = filename; document.body.append(link); link.click(); link.remove()
  setTimeout(() => URL.revokeObjectURL(href), 1000)
}

export const formatTs = (unixSec: number): string => new Date(unixSec * 1000).toLocaleString("zh-CN")

type Action = [title: string, click: () => void, label?: string]

export const RowActions = ({ edit, remove }: { edit: Action; remove: Action }) => <>
  <Button size="icon" variant="ghost" title={edit[0]} aria-label={edit[2]} onClick={edit[1]}>
    <Pencil className="size-3.5" />
  </Button>
  <Button size="icon" variant="ghost" title={remove[0]} aria-label={remove[2]} onClick={remove[1]}>
    <Trash2 className="size-3.5 text-destructive" />
  </Button>
</>
