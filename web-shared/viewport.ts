export function onWindow<K extends keyof WindowEventMap>(
  name: K, handle: (event: WindowEventMap[K]) => void, options?: AddEventListenerOptions,
) {
  window.addEventListener(name, handle, options)
  return () => window.removeEventListener(name, handle, options)
}

export const disposeTogether = (...cleanups: (() => void)[]) => () => cleanups.forEach(stop => stop())

// Keep a small positive lead for incremental scrolling. A full extra row
// on both edges can mean two more rows of charts on a jump.
type Listener = (visible: boolean, height: number) => void
export function slotObserver(
  top: number,
  batch: (apply: () => void) => void = apply => apply(),
  bottom = top,
  targets = new Map<Element, Listener>(),
  start?: () => () => void,
  forget?: (row: Element) => void,
) {
  let observer: IntersectionObserver | undefined
  let detach: (() => void) | undefined

  return (element: Element, visit: Listener) => {
    observer ??= new IntersectionObserver(entries => batch(() => {
      for (const { target, isIntersecting, boundingClientRect } of entries) {
        targets.get(target)?.(isIntersecting, boundingClientRect.height)
      }
    }), { rootMargin: `${top}px 0px ${bottom}px` })
    if (!targets.size) detach = start?.()
    targets.set(element, visit)
    observer.observe(element)
    const unobserve = () => {
      targets.delete(element)
      forget?.(element)
      observer?.unobserve(element)
      if (!targets.size) {
        observer?.disconnect()
        observer = undefined
        detach?.()
        detach = undefined
      }
    }
    return unobserve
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
  return disposeTogether(
    onWindow("keydown", key),
    onWindow("beforeprint", before),
    onWindow("afterprint", after),
  )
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
  const controller = {
    refresh,
    dispose() {
      document.removeEventListener("visibilitychange", refresh)
      stop?.()
      stop = undefined
    },
  }
  controller.refresh()
  return controller
}
