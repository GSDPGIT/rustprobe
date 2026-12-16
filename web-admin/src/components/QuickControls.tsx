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

type ChoiceStyle = { base: string; on: string; off: string }

// Choice lists share keyboard behavior and styling, but a route, a tab
// and a pressed toggle convey different information to assistive clients.
export function choiceButton(
  style: ChoiceStyle, key: string | number, selected: boolean, select: () => void,
  caption: ReactNode, mode?: "page" | "tab" | "pressed",
) {
  const current = mode === "page" ? (selected ? "page" : undefined) : mode === "tab" ? selected : undefined
  return <button key={key} type={mode === "page" ? undefined : "button"} onClick={select} aria-current={current}
    aria-pressed={mode === "pressed" ? selected : undefined}
    className={style.base + " " + (selected ? style.on : style.off)}>{caption}</button>
}

const segmentStyle = {
  base: "rounded-md px-3 py-1 text-sm transition-colors",
  on: "bg-background font-medium shadow-sm",
  off: "text-foreground/65 hover:text-foreground",
}
export const Segments = <K extends string>({ label, options, value, onPick }: SegmentProps<K>) => (
  <Flow wrap role="group" aria-label={label} align="stretch" gap={0.5} className="w-fit max-w-full rounded-lg bg-muted p-0.5">
    {options.map(({ key, label: caption }) =>
      choiceButton(segmentStyle, key, value === key, () => onPick(key), caption, "pressed")
    )}
  </Flow>
)
