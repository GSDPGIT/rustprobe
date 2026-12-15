import type { ReactNode } from "react"
import { Flow } from "@/components/ui/layout"
import { savedNotice, showFailure } from "@/lib/useDialogSave"

function clipboardFallback(text: string) {
  const write = (event: ClipboardEvent) => {
    event.clipboardData?.setData("text/plain", text)
    event.preventDefault()
  }
  document.addEventListener("copy", write)
  try {
    return document.execCommand("copy")
  } finally {
    document.removeEventListener("copy", write)
  }
}

export const copy = (text: string, done = "已复制", after?: () => void, failure = "复制失败") => {
  const success = () => savedNotice(done, after)
  const reject = () => showFailure(failure)
  if (navigator.clipboard) void navigator.clipboard.writeText(text).then(success, reject)
  else if (clipboardFallback(text)) success()
  else reject()
}

export type SinglePick<K extends string> = { value: K; onPick: (key: K) => void }
export type SegmentProps<K extends string> = SinglePick<K> & {
  label: string; options: readonly { key: K; label: ReactNode }[]
}

const segmentStyle = (active: boolean) => `rounded-md px-3 py-1 text-sm transition-colors ${active ? "bg-background font-medium shadow-sm" : "text-foreground/65 hover:text-foreground"}`
export const Segments = <K extends string>({ label, options, value, onPick }: SegmentProps<K>) => (
  <Flow wrap role="group" aria-label={label} align="stretch" gap={0.5} className="w-fit max-w-full rounded-lg bg-muted p-0.5">
    {options.map(({ key, label: caption }) => (
      <button key={key} type="button" aria-pressed={value === key} onClick={() => onPick(key)} className={segmentStyle(value === key)}>
        {caption}
      </button>
    ))}
  </Flow>
)
