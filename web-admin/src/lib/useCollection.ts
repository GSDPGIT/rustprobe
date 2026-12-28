import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { showFailure } from "./useDialogSave.ts"

// Settings, account and editor collections use the same latest-request
// policy. An optimistic edit also invalidates outdated in-flight reads.
export function useResource<T>(load: () => Promise<T>, enabled = true, settled?: () => void) {
  type Snapshot = { data: T | null; error: Error | null; resolved?: typeof load }
  const [{ data, error, resolved }, publish] = useState<Snapshot>({ data: null, error: null })
  const revision = useRef(0)
  const invalidate = useCallback(() => { revision.current++ }, [])
  const refresh = useCallback(() => {
    const request = ++revision.current
    const finish = (next: React.SetStateAction<Snapshot>) => {
      if (request !== revision.current) return
      publish(next)
      settled?.()
    }
    return load().then(
      data => finish({ data, error: null, resolved: load }),
      (error: Error) => finish(previous => ({ ...previous, error, resolved: load })),
    )
  }, [load, settled])

  useEffect(() => {
    if (enabled) void refresh()
    return invalidate
  }, [enabled, refresh, invalidate])

  function replace(next: React.SetStateAction<typeof data>) {
    invalidate()
    publish(previous => {
      const data = typeof next === "function"
        ? (next as (old: T | null) => T | null)(previous.data)
        : next
      return Object.is(data, previous.data) ? previous : { ...previous, data }
    })
  }
  return { data, error, refresh, replace, pending: enabled && resolved !== load }
}

export function useLoadFailure(error: Error | null, quiet: boolean, prefix?: string) {
  useEffect(() => {
    if (error && !quiet) showFailure(prefix ? prefix + error.message : error)
  }, [error, quiet, prefix])
}

export function useCollection<T>(load: () => Promise<T[]>, quiet = false, options?: { enabled?: boolean; settled?: () => void }) {
  const { data, error, refresh, replace } = useResource(load, options?.enabled, options?.settled)
  useLoadFailure(error, quiet)
  const items = useMemo(() => data ?? [], [data])
  return { rows: error ? items : data, items, refresh, replace, error }
}
