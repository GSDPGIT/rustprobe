import { useCallback, useMemo, useState } from "react"
import { assignment, withArrivals } from "./fleetHelpers.ts"

export function useAssignment<T extends { id: number }>(
  rows: T[],
  initial: () => number[],
  autoJoin?: boolean,
) {
  const [state, setState] = useState(() => assignment(initial(), autoJoin === undefined ? undefined : rows))
  const current = useMemo(() => withArrivals(state, rows, Boolean(autoJoin)), [state, rows, autoJoin])
  if (current !== state) setState(current)
  const { chosen, base } = current

  const ids = useMemo(() => {
    const active: number[] = []
    for (const row of rows) {
      if (chosen.has(row.id)) active.push(row.id)
    }
    return active
  }, [rows, chosen])

  const toggle = useCallback((subset: T[], on: boolean) => {
    setState((prev) => {
      const next = new Set(prev.chosen)
      for (const { id } of subset) {
        if (on) next.add(id)
        else next.delete(id)
      }
      return { ...prev, chosen: next }
    })
  }, [])
  const select = (items: number[]) => setState((prev) => ({ ...prev, chosen: new Set(items) }))
  return { base, chosen, ids, toggle, select }
}
