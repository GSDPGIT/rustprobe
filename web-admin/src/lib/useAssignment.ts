import { useCallback, useMemo, useState } from "react"
import { assignment, changeSelection, matchingIds, withArrivals } from "./fleetHelpers.ts"

// Manual selection retains off-page ids and insertion order. Assignment
// additionally tracks arrivals and the original set for diff-based saves.
export function useSelection(initial?: () => number[]) {
  const [chosen, setChosen] = useState(() => new Set(initial?.()))
  const toggle = useCallback((rows: Parameters<typeof changeSelection>[1], on: boolean) => {
    setChosen(prev => changeSelection(prev, rows, on))
  }, [])
  return { chosen, toggle, replace: (ids?: number[]) => setChosen(new Set(ids)) }
}

export function useAssignment<T extends { id: number }>(
  rows: T[],
  initial: () => number[],
  autoJoin?: boolean,
) {
  const [state, setState] = useState(() => assignment(initial(), autoJoin === undefined ? undefined : rows))
  const current = useMemo(() => withArrivals(state, rows, Boolean(autoJoin)), [state, rows, autoJoin])
  if (current !== state) setState(current)
  const { chosen, base } = current

  const ids = useMemo(() => matchingIds(rows, chosen, true), [rows, chosen])

  const toggle = useCallback((subset: T[], on: boolean) => {
    setState((prev) => {
      const chosen = changeSelection(prev.chosen, subset, on)
      return chosen === prev.chosen ? prev : { ...prev, chosen }
    })
  }, [])
  const select = (items: number[]) => setState((prev) => ({ ...prev, chosen: new Set(items) }))
  return { base, chosen, ids, toggle, select }
}
