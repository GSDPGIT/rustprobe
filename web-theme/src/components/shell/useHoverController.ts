import { useCallback, useEffect, useRef, useState } from "preact/hooks"
import type { ComponentType } from "preact"
import { fetchNodeHistory, peekNodeHistory, type Node } from "@/lib/fleetClient"
import type { HoverPanoramaConfig, TargetCurrency } from "@/lib/appearanceSchema"
import {
  computeHoverPopoverLayout,
  HOVER_BRIDGE_GRACE_MS,
  HOVER_OPEN_DELAY_MS,
  isHeadingTowardPopover,
  snapshotRect,
  type CardRectSnapshot,
  type HoverPopoverLayout,
} from "@/lib/hoverIntent"

export type HoverPanoramaProps = {
  node: Node
  layout: HoverPopoverLayout
  hoverConfig: HoverPanoramaConfig
  targetCurrency: TargetCurrency
  popoverRef: { current: HTMLDivElement | null }
  onEnter: () => void
  onLeave: (relatedTarget: EventTarget | null) => void
  onClose: () => void
  onOpenDetail: (id: number) => void
}

let chunkPromise: Promise<ComponentType<HoverPanoramaProps>> | null = null
function loadHoverChunk() {
  chunkPromise ??= import("@/components/HoverPanorama").then((m) => m.HoverPanorama)
  return chunkPromise
}

export interface HoverPreviewState {
  nodeId: number
  cardRect: CardRectSnapshot
  layout: HoverPopoverLayout
}

export function useHoverController({
  enabled,
  needsHistory,
  series,
  onlineIdsKey,
  suspended,
}: {
  enabled: boolean
  needsHistory: boolean
  series: "all" | "metrics" | "ping"
  onlineIdsKey: string
  suspended: boolean
}) {
  const [HoverComp, setHoverComp] = useState<ComponentType<HoverPanoramaProps> | null>(null)
  const [preview, setPreview] = useState<HoverPreviewState | null>(null)
  const popoverElRef = useRef<HTMLDivElement | null>(null)

  const ctx = useRef({
    pendingId: null as number | null,
    openId: null as number | null,
    openState: null as HoverPreviewState | null,
    cardEl: null as HTMLElement | null,
    insidePopover: false,
    bridging: false,
    dismissedId: null as number | null,
    deferred: null as { node: Node; el: HTMLElement; y: number } | null,
    lastY: 0,
    lastTouchMs: 0,
    openTimer: null as number | null,
    bridgeTimer: null as number | null,
  })

  const clearTimers = useCallback(() => {
    const c = ctx.current
    if (c.openTimer !== null) {
      window.clearTimeout(c.openTimer)
      c.openTimer = null
    }
    if (c.bridgeTimer !== null) {
      window.clearTimeout(c.bridgeTimer)
      c.bridgeTimer = null
    }
  }, [])

  const close = useCallback(
    (remember = false) => {
      clearTimers()
      const c = ctx.current
      if (remember && !c.insidePopover && c.openId !== null) c.dismissedId = c.openId
      else if (!remember) c.dismissedId = null
      c.pendingId = null
      c.openId = null
      c.openState = null
      c.cardEl = null
      c.insidePopover = false
      c.bridging = false
      c.deferred = null
      setPreview(null)
    },
    [clearTimers],
  )

  const dismiss = useCallback(() => close(true), [close])

  useEffect(() => {
    if (enabled && !suspended) void loadHoverChunk().then((Comp) => setHoverComp(() => Comp))
  }, [enabled, suspended])

  useEffect(() => {
    if (!enabled || !needsHistory || suspended || !onlineIdsKey) return
    let stopped = false
    const ids = onlineIdsKey.split(",").map(Number).filter(Number.isFinite)
    const timer = window.setTimeout(() => {
      let idx = 0
      const runWorker = async () => {
        while (!stopped && idx < ids.length) {
          const id = ids[idx++]
          if (!peekNodeHistory(id, 24, series, 480)) {
            await fetchNodeHistory(id, 24, series, 480).catch(() => {})
          }
        }
      }
      for (let w = 0; w < Math.min(3, ids.length); w++) void runWorker()
    }, 180)
    return () => {
      stopped = true
      window.clearTimeout(timer)
    }
  }, [enabled, needsHistory, series, onlineIdsKey, suspended])

  useEffect(() => {
    if (suspended || !enabled) close()
  }, [suspended, enabled, close])

  const scheduleOpen = useCallback(
    (node: Node, el: HTMLElement, y: number) => {
      clearTimers()
      const c = ctx.current
      c.bridging = false
      c.deferred = null
      if (c.openId !== null && c.openId !== node.id) {
        c.openId = null
        c.openState = null
        c.cardEl = null
        setPreview(null)
      }
      c.pendingId = node.id
      if (!HoverComp) void loadHoverChunk().then((Comp) => setHoverComp(() => Comp))
      if (needsHistory && !peekNodeHistory(node.id, 24, series, 480)) {
        void fetchNodeHistory(node.id, 24, series, 480).catch(() => {})
      }

      c.openTimer = window.setTimeout(() => {
        c.openTimer = null
        if (c.insidePopover || c.pendingId !== node.id || !el.isConnected) return
        const cardRect = snapshotRect(el.getBoundingClientRect())
        const layout = computeHoverPopoverLayout(
          cardRect,
          c.lastY || y,
          window.innerWidth,
          window.innerHeight,
          needsHistory,
        )
        c.pendingId = null
        c.openId = node.id
        c.cardEl = el
        const next = { nodeId: node.id, cardRect, layout }
        c.openState = next
        setPreview(next)
      }, HOVER_OPEN_DELAY_MS)
    },
    [clearTimers, needsHistory, series, HoverComp],
  )

  const onCardEnter = useCallback(
    (node: Node, el: HTMLElement, y: number) => {
      const c = ctx.current
      c.lastY = y
      if (!enabled || suspended || Date.now() - c.lastTouchMs < 1000) return
      if (c.insidePopover || c.dismissedId === node.id) return

      if (c.bridging) {
        if (node.id === c.openId) {
          if (c.bridgeTimer !== null) {
            window.clearTimeout(c.bridgeTimer)
            c.bridgeTimer = null
          }
          c.bridging = false
          c.deferred = null
          c.cardEl = el
        } else {
          c.deferred = { node, el, y }
        }
        return
      }
      if (c.openId === node.id) {
        c.cardEl = el
        return
      }
      if (c.pendingId !== node.id) scheduleOpen(node, el, y)
    },
    [enabled, suspended, scheduleOpen],
  )

  const onCardLeave = useCallback(
    (nodeId: number, x: number, y: number, related: EventTarget | null) => {
      const c = ctx.current
      if (c.dismissedId === nodeId) c.dismissedId = null
      if (c.deferred?.node.id === nodeId) c.deferred = null
      if (c.insidePopover) return

      if (c.pendingId === nodeId) {
        if (c.openTimer !== null) {
          window.clearTimeout(c.openTimer)
          c.openTimer = null
        }
        c.pendingId = null
      }
      if (c.openId !== nodeId) return

      if (popoverElRef.current && related instanceof globalThis.Node && popoverElRef.current.contains(related)) {
        c.insidePopover = true
        if (c.bridgeTimer !== null) {
          window.clearTimeout(c.bridgeTimer)
          c.bridgeTimer = null
        }
        c.bridging = false
        c.deferred = null
        return
      }

      const cur = c.openState
      const popRect = popoverElRef.current?.getBoundingClientRect()
      if (cur && popRect && isHeadingTowardPopover(cur.cardRect, popRect, cur.layout.placement, x, y)) {
        c.bridging = true
        if (c.bridgeTimer !== null) window.clearTimeout(c.bridgeTimer)
        c.bridgeTimer = window.setTimeout(() => {
          c.bridgeTimer = null
          c.bridging = false
          if (c.insidePopover) return
          const queued = c.deferred
          c.deferred = null
          c.openId = null
          c.openState = null
          c.cardEl = null
          setPreview(null)
          if (queued && queued.el.isConnected) scheduleOpen(queued.node, queued.el, queued.y)
        }, HOVER_BRIDGE_GRACE_MS)
        return
      }

      c.openId = null
      c.openState = null
      c.cardEl = null
      c.bridging = false
      c.deferred = null
      setPreview(null)
    },
    [scheduleOpen],
  )

  const onPopoverEnter = useCallback(() => {
    const c = ctx.current
    c.insidePopover = true
    c.bridging = false
    c.deferred = null
    c.pendingId = null
    clearTimers()
  }, [clearTimers])

  const onPopoverLeave = useCallback(
    (related: EventTarget | null) => {
      const c = ctx.current
      c.insidePopover = false
      if (c.cardEl && related instanceof globalThis.Node && c.cardEl.contains(related)) return
      close()
    },
    [close],
  )

  useEffect(() => {
    const onTouch = () => {
      ctx.current.lastTouchMs = Date.now()
    }
    const onScroll = () => {
      if (ctx.current.openId !== null || ctx.current.pendingId !== null) close()
    }
    const onDrop = () => close()
    window.addEventListener("touchstart", onTouch, { passive: true })
    window.addEventListener("scroll", onScroll, { passive: true })
    window.addEventListener("resize", onDrop, { passive: true })
    window.addEventListener("blur", onDrop)
    return () => {
      window.removeEventListener("touchstart", onTouch)
      window.removeEventListener("scroll", onScroll)
      window.removeEventListener("resize", onDrop)
      window.removeEventListener("blur", onDrop)
      clearTimers()
    }
  }, [close, clearTimers])

  return {
    HoverComp,
    preview,
    popoverElRef,
    onCardEnter,
    onCardLeave,
    onPopoverEnter,
    onPopoverLeave,
    dismiss,
  }
}
