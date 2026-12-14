import { useEffect, useRef, useState } from "preact/hooks"
import type { FocusProbeItem, Node, PublicPushCheck } from "@/lib/fleetClient"
import type { LayoutId, ProbePlaceholderConfig, SlaStyle, TargetCurrency } from "@/lib/appearanceSchema"
import { resolveStudioSkin } from "@/lib/studioSkins"
import { StudioNodeCard } from "@/components/StudioNodeCard"

export type TelemetryCardProps = {
  node: Node
  layout?: LayoutId
  isDark?: boolean
  showBilling: boolean
  showCardRoutes?: boolean
  showCardUnlocks?: boolean
  showSla?: boolean
  slaStyle?: SlaStyle
  slaStripBars?: number
  targetCurrency: TargetCurrency
  focusProbes?: FocusProbeItem[]
  pushChecks?: PublicPushCheck[]
  probeStripBars?: number
  pushStripBars?: number
  probePlaceholder?: ProbePlaceholderConfig
  onOpen: (id: number) => void
  onShare: (node: Node) => void
  onWarmDetail: () => void
  onHoverEnter?: (node: Node, el: HTMLElement, clientY: number) => void
  onHoverLeave?: (nodeId: number, clientX: number, clientY: number, relatedTarget: EventTarget | null) => void
}

/**
 * Viewport-culled RustProbe telemetry card shell.
 * All active and legacy layout identifiers resolve onto the curated Studio skin engine,
 * eliminating the deprecated 1,168-line pre-Studio card renderer while keeping saved settings valid.
 */
export function TelemetryCard({
  node,
  layout = "s317",
  isDark = false,
  showBilling,
  showCardRoutes = false,
  showCardUnlocks = false,
  showSla = true,
  slaStripBars = 30,
  targetCurrency,
  focusProbes,
  pushChecks,
  probeStripBars,
  pushStripBars,
  probePlaceholder,
  onOpen,
  onShare,
  onWarmDetail,
  onHoverEnter,
  onHoverLeave,
}: TelemetryCardProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const [inView, setInView] = useState(true)

  useEffect(() => {
    const el = hostRef.current
    if (!el || typeof IntersectionObserver === "undefined") return
    const observer = new IntersectionObserver(
      (entries) => setInView(entries[entries.length - 1].isIntersecting),
      { rootMargin: "50% 0px" },
    )
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  const frozenRef = useRef(node)
  if (inView) frozenRef.current = node
  const snapshot = inView ? node : frozenRef.current
  const skin = resolveStudioSkin(layout, isDark) ?? resolveStudioSkin("s317", isDark)!

  return (
    <div ref={hostRef} className="flex min-w-0">
      <StudioNodeCard
        node={snapshot}
        skin={skin}
        showBilling={showBilling}
        showCardRoutes={showCardRoutes}
        showCardUnlocks={showCardUnlocks}
        showSla={showSla}
        slaStripBars={slaStripBars}
        targetCurrency={targetCurrency}
        focusProbes={focusProbes}
        pushChecks={pushChecks}
        probeStripBars={probeStripBars}
        pushStripBars={pushStripBars}
        probePlaceholder={probePlaceholder}
        onOpen={onOpen}
        onShare={onShare}
        onWarmDetail={onWarmDetail}
        onHoverEnter={onHoverEnter}
        onHoverLeave={onHoverLeave}
      />
    </div>
  )
}
