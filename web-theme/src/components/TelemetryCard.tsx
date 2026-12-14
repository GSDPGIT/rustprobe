import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks"
import { StudioNodeCard } from "@/components/StudioNodeCard"

export type Density = "compact" | "standard" | "comfortable"

export function densityOf(value: string): Density {
  return value === "compact" || value === "comfortable" ? value : "standard"
}

// One observer for the entire dashboard, including regional sub-grids.
type Listener = (entry: IntersectionObserverEntry) => void
const listeners = new Map<Element, Listener>()
let viewport: IntersectionObserver | undefined

function observe(element: Element, receive: Listener) {
  viewport ??= new IntersectionObserver(entries => {
    for (const entry of entries) listeners.get(entry.target)?.(entry)
  }, { rootMargin: "320px 0px" })
  listeners.set(element, receive)
  viewport.observe(element)
  return () => {
    listeners.delete(element)
    viewport?.unobserve(element)
    if (!listeners.size) {
      viewport?.disconnect()
      viewport = undefined
    }
  }
}

// A browser find or print needs the complete document, not just the visible cards.
export function useCardWindow(count: number) {
  const large = count > 36 && typeof IntersectionObserver !== "undefined"
  const [finding, setFinding] = useState(false)
  const [printing, setPrinting] = useState(false)
  useEffect(() => {
    if (!large) return
    const key = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") setFinding(true)
      if (event.key === "Escape") setFinding(false)
    }
    const before = () => setPrinting(true)
    const after = () => setPrinting(false)
    window.addEventListener("keydown", key)
    window.addEventListener("beforeprint", before)
    window.addEventListener("afterprint", after)
    return () => {
      window.removeEventListener("keydown", key)
      window.removeEventListener("beforeprint", before)
      window.removeEventListener("afterprint", after)
      setPrinting(false)
      setFinding(false)
    }
  }, [large])
  return large && !finding && !printing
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
