import { useEffect, useState } from "preact/hooks"
import { onWindow } from "../../../web-shared/viewport"

export function useEscape(close: () => void) {
  useEffect(() => onWindow("keydown", e => {
    if (e.key === "Escape") close()
  }), [close])
}

export function useRefresh(period: number, read: (background: boolean) => void, invalidate: () => void, deps: unknown[]) {
  useEffect(() => {
    read(false)
    const timer = window.setInterval(() => read(true), period)
    return () => {
      invalidate()
      window.clearInterval(timer)
    }
  }, deps)
}

// Ignore stale replies without aborting shared requests. A warm result can
// be rendered immediately; an error belongs only to the selected series.
export function useSeries<T>(key: string, read: () => Promise<T>, active: boolean, warm?: () => T | null) {
  const cached = active && warm ? warm() : null
  const [result, update] = useState(() => ({ key: cached ? key : "", data: cached, err: "" }))
  useEffect(() => {
    if (!active) return
    const snapshot = warm?.()
    if (snapshot) {
      update({ key, data: snapshot, err: "" })
      return
    }
    let current = true
    read().then(data => {
      if (current) update({ key, data, err: "" })
    }, (error: Error) => {
      if (current) update({ key, data: null, err: error?.message ?? "" })
    })
    return () => { current = false }
  }, [key, active])
  const pending = key !== result.key
  return { data: pending ? cached : result.data, err: pending ? "" : result.err, loading: active && pending && cached === null }
}
