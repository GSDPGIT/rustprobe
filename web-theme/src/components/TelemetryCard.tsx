import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks"
import { viewportObserver, watchFullDocument } from "../../../web-shared/viewport"
import { StudioNodeCard } from "@/components/StudioNodeCard"

export type Density = "compact" | "standard" | "comfortable"

export function densityOf(value: string): Density {
  return value === "compact" || value === "comfortable" ? value : "standard"
}

const observe = viewportObserver(320)

export function useCardWindow(count: number) {
  const large = count > 36 && typeof IntersectionObserver !== "undefined"
  const [full, setFull] = useState(false)
  useEffect(() => {
    if (large) return watchFullDocument(setFull)
    setFull(false)
  }, [large])
  return large && !full
}

type CardProps = Parameters<typeof StudioNodeCard>[0] & {
  windowed: boolean
  eager: boolean
  density: Density
}

export function TelemetryCard({ windowed, eager, density, ...card }: CardProps) {
  const host = useRef<HTMLDivElement>(null)
  const [near, setNear] = useState(eager)
  const [focused, setFocused] = useState(false)
  const geometry = card.skin.id + density
  const measured = useRef<{ key: string; height: number }>()
  const mounted = !windowed || near || focused

  useLayoutEffect(() => {
    if (!windowed || !host.current) return
    return observe(host.current, entry => {
      if (!entry.isIntersecting && entry.target.firstElementChild && entry.boundingClientRect.height > 0) {
        measured.current = { key: geometry, height: entry.boundingClientRect.height }
      }
      setNear(entry.isIntersecting)
    })
  }, [windowed, geometry])

  useLayoutEffect(() => {
    const el = host.current
    if (mounted && el && el === document.activeElement) {
      el.querySelector("article")?.focus({ preventScroll: true })
    }
  }, [mounted])

  const size = measured.current?.key === geometry
    ? measured.current.height
    : card.skin.gridMode === "grid-1" ? 210 : 420

  // Keep a searchable, tabbable node name and its measured grid footprint.
  // Focus pins an open card, including its share button, even after scrolling.
  return <div ref={host} className="flex min-w-0" data-node-slot={card.node.id}
    onFocusIn={() => setFocused(true)}
    onFocusOut={event => {
      if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setFocused(false)
    }}
    role={mounted ? undefined : "button"} tabIndex={mounted ? -1 : 0}
    onClick={mounted ? undefined : () => card.onOpen(card.node.id)}
    style={mounted ? undefined : { minHeight: size }}>
    {mounted ? <StudioNodeCard {...card} /> : card.node.name}
  </div>
}
