import { useEffect, useRef, useState } from "@/lib/lifetime"
import type { slotObserver } from "../../../web-shared/viewport"

export function useWindowedRow<T extends HTMLElement>(
  eager: boolean, observer: ReturnType<typeof slotObserver> | null, activate: () => void,
) {
  const [near, setNear] = useState(eager || !observer)
  const [focused, setFocused] = useState(false)
  const ref = useRef<T | null>(null)
  useEffect(() => {
    if (!observer) { setNear(true); return }
    if (ref.current) return observer(ref.current, visible => setNear(visible))
  }, [observer])

  // Keep the same focusable element and actions when swapping its contents.
  // An intersection update may arrive after a focused row has moved off screen.
  const rowProps = {
    ref,
    tabIndex: 0,
    onFocusIn: () => setFocused(true),
    onFocusOut: (event: FocusEvent) => {
      if (!ref.current?.contains(event.relatedTarget as Node | null)) setFocused(false)
    },
    onClick: activate,
    onKeyDown: (event: KeyboardEvent) => {
      if (event.target !== event.currentTarget || (event.key !== "Enter" && event.key !== " ")) return
      event.preventDefault()
      activate()
    },
  }
  return { mounted: !observer || near || focused, rowProps }
}
