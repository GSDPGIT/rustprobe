import type { FormEvent, ReactNode } from "react"
import { Command, Segments } from "@/components/FieldKit"
import {
  Badge,
  Button,
  Cluster,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Modal,
  Stack,
  Toolbar,
} from "@/components/ui"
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
  <Toolbar align="start" gap={3}>
    <div className="min-w-0 flex-1">
      <Cluster>{icon}<h3 className="text-sm font-medium">{title}</h3>{badge}</Cluster>
      {description && <div className="mt-1 text-xs leading-relaxed text-muted-foreground">{description}</div>}
    </div>
    {action && <div className="shrink-0">{action}</div>}
  </Toolbar>
)

export const EmptyBox = ({ children, className = "" }: { children: ReactNode; className?: string }) => (
  <div className={`rounded-xl border border-dashed py-6 text-center text-xs text-muted-foreground ${className}`}>{children}</div>
)

export const FormModal = ({ title, description, submitLabel, saving = false, maxWidth = "sm:max-w-lg", scrollable = false, onClose, onSubmit, children }: {
  title: ReactNode; description?: ReactNode; submitLabel: string; saving?: boolean; maxWidth?: string; scrollable?: boolean
  onClose: () => void; onSubmit: (e: FormEvent) => void; children: ReactNode
}) => (
  <Modal
    onClose={onClose}
    preventAutoFocus
    className={`${scrollable ? "max-h-[calc(100dvh-2rem)] overflow-y-auto" : ""} ${maxWidth}`}
  >
    <DialogHeader><DialogTitle>{title}</DialogTitle>{description && <DialogDescription>{description}</DialogDescription>}</DialogHeader>
    <form noValidate onSubmit={onSubmit} className="space-y-4">
      {children}
      <DialogFooter className="border-t pt-4">
        <Button type="button" variant="ghost" onClick={onClose}>取消</Button>
        <Button type="submit" disabled={saving}>{saving ? "保存中…" : submitLabel}</Button>
      </DialogFooter>
    </form>
  </Modal>
)

export const CommandPanel = ({ title, platform, onPlatformChange, platformLabel = "目标平台", platformOptions, hint, command, placeholder, commandClass = "", actions }: {
  title?: ReactNode; platform: CommandPlatform; onPlatformChange: (next: CommandPlatform) => void; platformLabel?: string
  platformOptions: { key: CommandPlatform; label: string }[]; hint?: ReactNode; command: string; placeholder?: string; commandClass?: string; actions?: ReactNode
}) => (
  <Stack space={2.5}>
    <Toolbar>
      {title ? <h3 className="text-sm font-medium">{title}</h3> : hint && <p className="text-xs leading-relaxed text-muted-foreground">{hint}</p>}
      <Segments label={platformLabel} options={platformOptions} value={platform} onPick={onPlatformChange} />
    </Toolbar>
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
