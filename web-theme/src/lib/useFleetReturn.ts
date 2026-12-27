import { useCallback, useLayoutEffect, useRef } from "preact/hooks"

// Live readings may reorder or filter the fleet while its list is unmounted.
export function useFleetReturn(nodeId: number | null, openNode: (id: number | null) => void) {
  const origin = useRef<number | null>(null)
  const openFromList = useCallback((id: number) => {
    origin.current = id
    openNode(id)
  }, [openNode])
  const goHome = useCallback(() => {
    origin.current = null
    openNode(null)
  }, [openNode])

  useLayoutEffect(() => {
    const id = origin.current
    if (id === null || nodeId === id) return
    origin.current = null
    if (nodeId !== null) return
    const slot = document.querySelector<HTMLElement>(`[data-node-slot="${id}"]`)
    if (!slot) return
    slot.focus({ preventScroll: true })
    slot.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" })
  }, [nodeId])

  return { openFromList, goHome }
}
