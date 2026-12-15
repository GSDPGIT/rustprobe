// Keep a small positive lead for incremental scrolling. A full extra row
// on both edges can mean two more rows of charts on a jump.
type Listener = (visible: boolean, height: number) => void
export function slotObserver(
  top: number,
  batch: (apply: () => void) => void = apply => apply(),
  bottom = top,
  targets = new Map<Element, Listener>(),
) {
  let observer: IntersectionObserver | undefined

  return (element: Element, visit: Listener) => {
    observer ??= new IntersectionObserver(entries => batch(() => {
      for (const { target, isIntersecting, boundingClientRect } of entries) {
        targets.get(target)?.(isIntersecting, boundingClientRect.height)
      }
    }), { rootMargin: `${top}px 0px ${bottom}px` })
    targets.set(element, visit)
    observer.observe(element)
    return () => {
      targets.delete(element)
      observer?.unobserve(element)
      if (!targets.size) {
        observer?.disconnect()
        observer = undefined
      }
    }
  }
}

// Printing while a find is in progress must not end the find session.
export function watchFullDocument(render: (full: boolean) => void) {
  let finding = false
  let printing = false
  const key = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") finding = true
    else if (e.key === "Escape") finding = false
    else return
    render(finding || printing)
  }
  const before = () => { printing = true; render(true) }
  const after = () => { printing = false; render(finding) }
  window.addEventListener("keydown", key)
  window.addEventListener("beforeprint", before)
  window.addEventListener("afterprint", after)
  return () => {
    window.removeEventListener("keydown", key)
    window.removeEventListener("beforeprint", before)
    window.removeEventListener("afterprint", after)
  }
}

// Install one clock or transport for the current foreground interval.
// Changing visibility or unmounting always disposes the previous instance.
export function whileVisible(start: () => () => void) {
  let stop: (() => void) | undefined
  function refresh() {
    stop?.()
    stop = document.visibilityState === "visible" ? start() : undefined
  }
  document.addEventListener("visibilitychange", refresh)
  refresh()
  return {
    refresh,
    dispose() {
      document.removeEventListener("visibilitychange", refresh)
      stop?.()
      stop = undefined
    },
  }
}
