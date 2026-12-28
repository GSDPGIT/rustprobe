import { useCallback, useEffect, useRef, useState } from "preact/hooks"
import { onWindow } from "../../../web-shared/viewport"

export { useCallback, useEffect, useId, useMemo, useRef, useState } from "preact/hooks"

export const useOnMount = (start: () => void | (() => void)) => useEffect(start, [])

export function observeSize(box: Element | null, onResize: () => void) {
  onResize()
  if (!box || typeof ResizeObserver === "undefined") return
  const observer = new ResizeObserver(onResize)
  observer.observe(box)
  return () => { observer.disconnect() }
}

// Cache the module, not component state. Each consumer can also warm it on intent.
export function lazyWidget<T>(load: () => Promise<{ default: T }>) {
  const state = observable<{ widget: T | null; failed: boolean }>({ widget: null, failed: false })
  let pending = false
  // Keep successful imports shared, but release a failed attempt. One
  // explicit retry updates every mounted consumer, including expanded rows.
  async function warm() {
    if (pending || state.current().widget !== null) return
    pending = true
    if (state.current().failed) state.publish({ widget: null, failed: false })
    let widget: T | null
    try {
      widget = (await load()).default ?? null
    } catch {
      widget = null
    } finally {
      pending = false
    }
    state.publish({ widget, failed: widget === null })
  }
  return function useWidget(visible = false) {
    const { widget, failed } = state.useSnapshot()
    useEffect(() => { if (visible) void warm() }, [visible])
    return [widget, warm, failed] as const
  }
}

export function observable<T>(initial: T) {
  let value = initial
  const current = () => value
  const listeners = new Set<() => void>()
  function subscribe(refresh: () => void) {
    listeners.add(refresh)
    return () => { listeners.delete(refresh) }
  }
  function publish(next: T) {
    value = next
    listeners.forEach(notify => notify())
    return value
  }
  function useSnapshot() {
    const [snapshot, update] = useState(current)
    useOnMount(() => {
      const sync = () => update(current)
      sync()
      return subscribe(sync)
    })
    return snapshot
  }
  return { current, subscribe, publish, useSnapshot }
}

export function useShortcut(key: string, handle: (event: KeyboardEvent) => void, enabled = true) {
  useEffect(() => enabled ? onWindow("keydown", event => {
    if (event.key === key) handle(event)
  }) : undefined, [enabled, key, handle])
}

export const useEscape = (close: () => void) => useShortcut("Escape", close)

export function useSearchText() {
  const [query, setQuery] = useState<string>("")
  return { query, setQuery, term: query.trim().toLowerCase() }
}

export function useHoverKey() {
  const [key, setKey] = useState<number | null>(null)
  const enter = (id: number) => () => setKey(id)
  const leave = () => setKey(null)
  const leaveIf = (id: number) => () => setKey(value => value === id ? null : value)
  return { key, enter, leave, leaveIf }
}

export function poll(period: number, read: (background: boolean) => void, invalidate: () => void) {
  read(false)
  const timer = window.setInterval(() => read(true), period)
  const stop = () => {
    invalidate()
    window.clearInterval(timer)
  }
  return stop
}

// Status coalesces outstanding reads, whereas changing a matrix window
// supersedes the previous result. Neither may publish after disposal.
export function usePolling<T>(period: number, read: () => Promise<T>, deps: unknown[], options?: {
  singleFlight?: boolean
  reset?: () => void
}) {
  const flight = useRef<Promise<T> | null>(null)
  const [state, set] = useState({ data: null as T | null, lastSuccess: null as Date | null, loading: true, err: "" })
  const refresh = useCallback((quiet = false) => {
    if (options?.singleFlight && flight.current) return
    if (!quiet || !options?.singleFlight) {
      set(previous => ({
        ...previous,
        loading: !quiet || previous.loading,
        err: options?.singleFlight ? previous.err : "",
      }))
    }
    const request = flight.current = read()
    void request.then(data => {
      if (flight.current === request) set({ data, lastSuccess: new Date(), loading: false, err: "" })
    }).catch(reason => {
      if (flight.current !== request) return
      const err = reason instanceof Error && reason.message ? reason.message : "刷新失败"
      set(previous => ({ ...previous, loading: false, err }))
    }).finally(() => {
      if (flight.current === request) flight.current = null
    })
  }, deps)
  useEffect(function startPolling() {
    options?.reset?.()
    return poll(period, refresh, () => { flight.current = null })
  }, [refresh, period])
  return [state, refresh] as const
}

// A completed request belongs only to the render that started it.
export function useCurrent(start: (live: () => boolean) => void | (() => void), deps: unknown[]) {
  useEffect(function trackCurrent() {
    let stale = false
    const release = start(() => !stale)
    const dispose = () => {
      stale = true
      release?.()
    }
    return dispose
  }, deps)
}

// Ignore stale replies without aborting shared requests. A warm result can
// be rendered immediately; an error belongs only to the selected series.
export function useSeries<T>(key: string, read: () => Promise<T>, active: boolean, warm?: () => T | null) {
  const cached = active && warm ? warm() : null
  const [result, update] = useState(() => ({ key: cached ? key : "", data: cached, err: "" }))
  useCurrent(live => {
    if (active) {
      const snapshot = warm?.()
      if (snapshot) update({ key, data: snapshot, err: "" })
      else read().then(
        data => live() && update({ key, data, err: "" }),
        error => live() && update({ key, data: null, err: error?.message ?? "" }),
      )
    }
  }, [key, active])
  const pending = key !== result.key
  return { data: pending ? cached : result.data, err: pending ? "" : result.err, loading: active && pending && cached === null }
}
