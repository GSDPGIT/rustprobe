import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { showFailure } from "./useDialogSave.ts"

// Settings, account and editor collections use the same latest-request
// policy. An optimistic edit also invalidates outdated in-flight reads.
export function useResource<T>(load: () => Promise<T>, enabled = true) {
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState<Error | null>(null)
  const revision = useRef(0)
  const invalidate = useCallback(() => { revision.current++ }, [])
  const refresh = useCallback(() => {
    const request = ++revision.current
    return load().then(next => {
      if (request !== revision.current) return
      setData(next)
      setError(null)
    }, (err: Error) => {
      if (request === revision.current) setError(err)
    })
  }, [load])

  useEffect(() => {
    if (enabled) void refresh()
    return invalidate
  }, [enabled, refresh, invalidate])

  function replace(next: React.SetStateAction<typeof data>) {
    invalidate()
    setData(next)
  }
  return { data, error, refresh, replace }
}

export function useCollection<T>(load: () => Promise<T[]>, quiet = false) {
  const { data, error, refresh, replace } = useResource(load)
  useEffect(() => {
    if (error && !quiet) showFailure(error)
  }, [error, quiet])
  const items = useMemo(() => data ?? [], [data])
  return { rows: error ? items : data, items, refresh, replace }
}
