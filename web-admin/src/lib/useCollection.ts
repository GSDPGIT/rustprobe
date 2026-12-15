import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"

// A refresh, optimistic edit or purge supersedes older responses. Keep the
// last successful list visible on error and ignore callbacks after unmount.
export function useCollection<T>(load: () => Promise<T[]>, quiet = false) {
  const [rows, setRows] = useState<T[] | null>(null)
  const revision = useRef(0)
  const invalidate = useCallback(() => { revision.current++ }, [])
  const refresh = useCallback(() => {
    const request = ++revision.current
    return load().then(next => {
      if (request === revision.current) setRows(next)
    }, (error: Error) => {
      if (request !== revision.current) return
      if (!quiet) toast.error(error.message)
      setRows(prev => prev ?? [])
    })
  }, [load, quiet])

  useEffect(() => {
    void refresh()
    return invalidate
  }, [refresh, invalidate])

  function replace(next: React.SetStateAction<typeof rows>) {
    invalidate()
    setRows(next)
  }
  return { rows, items: rows ?? [], refresh, replace }
}
