import type { FocusProbesMap, PublicPushCheck } from "@/lib/fleetClient"
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks"
import { slotObserver, watchFullDocument } from "../../../web-shared/viewport"
import { StudioNodeCard } from "@/components/StudioNodeCard"

const observeSlot = slotObserver(56)

export type Density = "compact" | "standard" | "comfortable"

export function densityOf(value: string): Density {
  return value === "compact" || value === "comfortable" ? value : "standard"
}

export function useCardWindow(count: number) {
  const large = count > 36 && typeof IntersectionObserver !== "undefined"
  const [full, setFull] = useState(false)
  useEffect(() => {
    if (large) return watchFullDocument(setFull)
    setFull(false)
  }, [large])
  return large && !full
}

type Card = Parameters<typeof StudioNodeCard>[0]
type GridOptions = {
  view: Omit<Card, "node" | "focusProbes" | "pushChecks">
  windowed: boolean
  density: Density
  probes: FocusProbesMap
  pushByNode: Map<number, PublicPushCheck[]>
}

type Slot = { node: Card["node"]; options: GridOptions; eager: boolean }

export function TelemetryCard({ node, options, eager }: Slot) {
  const { view, density, windowed } = options
  const [near, setNear] = useState(eager)
  const [focused, setFocused] = useState(false)
  const geometry = view.skin.id + density
  const measured = useRef<{ key: string; height: number }>()
  const mounted = !windowed || near || focused

  const watch = useCallback((slot: HTMLDivElement | null) => {
    if (!slot || !windowed) return
    return observeSlot(slot, (visible, height) => {
      if (!visible && slot.firstElementChild && height > 0) measured.current = { key: geometry, height }
      setNear(visible)
    })
  }, [windowed, geometry])

  useLayoutEffect(() => {
    if (!focused) return
    const el = document.activeElement
    if (el?.getAttribute("data-node-slot") === String(node.id)) {
      el.querySelector("article")?.focus({ preventScroll: true })
    }
  }, [focused, node.id])

  const size = measured.current?.key === geometry
    ? measured.current.height
    : view.skin.gridMode === "grid-1" ? 210 : 420

  // Keep a searchable, tabbable node name and its measured grid footprint.
  // Focus pins an open card, including its share button, even after scrolling.
  return <div ref={watch} className="flex min-w-0" data-node-slot={node.id}
    onFocusIn={() => setFocused(true)}
    onFocusOut={event => {
      if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setFocused(false)
    }}
    role={mounted ? undefined : "button"} tabIndex={mounted ? -1 : 0}
    onClick={mounted ? undefined : () => view.onOpen(node.id)}
    style={mounted ? undefined : { minHeight: size }}>
    {mounted ? <StudioNodeCard {...view} node={node}
      focusProbes={options.probes[node.id]} pushChecks={options.pushByNode.get(node.id)} /> : node.name}
  </div>
}
