import { disposeTogether, onWindow } from "../../../../web-shared/viewport"
import { useCallback, useEffect, useRef, useState } from "preact/hooks"
import { lazyWidget, useCurrent } from "@/lib/lifetime"
import { fetchNodeHistory, peekNodeHistory, type Node } from "@/lib/fleetClient"
import {
  computeHoverPopoverLayout,
  HOVER_BRIDGE_GRACE_MS,
  HOVER_OPEN_DELAY_MS,
  isHeadingTowardPopover,
  snapshotRect,
  type CardRectSnapshot,
  type HoverPopoverLayout,
} from "@/lib/hoverIntent"

export type HoverPanoramaProps = Parameters<typeof import("../HoverPanorama").HoverPanorama>[0]
const usePopover = lazyWidget(() => import("@/components/HoverPanorama").then(m => m.HoverPanorama))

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
  const [HoverComp, warm] = usePopover(enabled && !suspended)
  const [preview, setPreview] = useState<HoverPreviewState | null>(null)
  const popoverElRef = useRef<HTMLDivElement | null>(null)

  const ctx = useRef({
    pendingId: null as number | null,
    openState: null as HoverPreviewState | null,
    cardEl: null as HTMLElement | null,
    insidePopover: false,
    dismissedId: null as number | null,
    deferred: null as { node: Node; el: HTMLElement; y: number } | null,
    lastY: 0,
    lastTouchMs: 0,
    openTimer: null as number | null,
    bridgeTimer: null as number | null,
  })

  const cancelOpen = useCallback(() => {
    const c = ctx.current
    if (c.openTimer !== null) window.clearTimeout(c.openTimer)
    c.openTimer = c.pendingId = null
  }, [])

  const cancelBridge = useCallback(() => {
    const c = ctx.current
    if (c.bridgeTimer !== null) window.clearTimeout(c.bridgeTimer)
    c.bridgeTimer = c.deferred = null
  }, [])

  const clearTimers = useCallback(disposeTogether(cancelOpen, cancelBridge), [cancelOpen, cancelBridge])
  const hide = useCallback(() => {
    const c = ctx.current
    c.openState = c.cardEl = null
    setPreview(null)
  }, [])

  const close = useCallback(
    (remember = false) => {
      clearTimers()
      const c = ctx.current
      if (remember && !c.insidePopover && c.openState) c.dismissedId = c.openState.nodeId
      else if (!remember) c.dismissedId = null
      c.insidePopover = false
      hide()
    },
    [clearTimers, hide],
  )

  const dismiss = useCallback(() => close(true), [close])

  useCurrent(live => {
    if (!enabled || !needsHistory || suspended || !onlineIdsKey) return
    const ids = onlineIdsKey.split(",").map(Number).filter(Number.isFinite)
    const timer = window.setTimeout(() => {
      let idx = 0
      const runWorker = async () => {
        while (live() && idx < ids.length) {
          const id = ids[idx++]
          if (!peekNodeHistory(id, 24, series, 480)) {
            await fetchNodeHistory(id, 24, series, 480).catch(() => {})
          }
        }
      }
      for (let w = 0; w < Math.min(3, ids.length); w++) void runWorker()
    }, 180)
    return () => window.clearTimeout(timer)
  }, [enabled, needsHistory, series, onlineIdsKey, suspended])

  useEffect(() => {
    if (suspended || !enabled) close()
  }, [suspended, enabled, close])

  const scheduleOpen = useCallback(
    (node: Node, el: HTMLElement, y: number) => {
      clearTimers()
      const c = ctx.current
      if (c.openState && c.openState.nodeId !== node.id) hide()
      c.pendingId = node.id
      if (!HoverComp) warm()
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
        c.cardEl = el
        const next = { nodeId: node.id, cardRect, layout }
        c.openState = next
        setPreview(next)
      }, HOVER_OPEN_DELAY_MS)
    },
    [clearTimers, needsHistory, series, HoverComp, warm, hide],
  )

  const onCardEnter = useCallback(
    (node: Node, el: HTMLElement, y: number) => {
      const c = ctx.current
      c.lastY = y
      if (!enabled || suspended || Date.now() - c.lastTouchMs < 1000) return
      if (c.insidePopover || c.dismissedId === node.id) return

      if (node.id === c.openState?.nodeId) {
        cancelBridge()
        c.cardEl = el
      } else if (c.bridgeTimer !== null) c.deferred = { node, el, y }
      else if (c.pendingId !== node.id) scheduleOpen(node, el, y)
    },
    [enabled, suspended, scheduleOpen, cancelBridge],
  )

  const onCardLeave = useCallback(
    (nodeId: number, x: number, y: number, related: EventTarget | null) => {
      const c = ctx.current
      if (c.dismissedId === nodeId) c.dismissedId = null
      if (c.deferred?.node.id === nodeId) c.deferred = null
      if (c.insidePopover) return

      if (c.pendingId === nodeId) cancelOpen()
      const cur = c.openState
      if (cur?.nodeId !== nodeId) return

      const panel = popoverElRef.current
      if (panel && related instanceof globalThis.Node && panel.contains(related)) {
        c.insidePopover = true
        cancelBridge()
      } else if (panel && isHeadingTowardPopover(cur.cardRect, panel.getBoundingClientRect(), cur.layout.placement, x, y)) {
        if (c.bridgeTimer !== null) window.clearTimeout(c.bridgeTimer)
        c.bridgeTimer = window.setTimeout(() => {
          const queued = c.deferred
          c.bridgeTimer = c.deferred = null
          if (!c.insidePopover) {
            hide()
            if (queued?.el.isConnected) scheduleOpen(queued.node, queued.el, queued.y)
          }
        }, HOVER_BRIDGE_GRACE_MS)
      } else {
        cancelBridge()
        hide()
      }
    },
    [scheduleOpen, cancelOpen, cancelBridge, hide],
  )

  const onPopoverEnter = useCallback(() => {
    ctx.current.insidePopover = true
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
      if (ctx.current.openState || ctx.current.pendingId !== null) close()
    }
    const onDrop = () => close()
    const passive = { passive: true }
    return disposeTogether(
      onWindow("touchstart", onTouch, passive),
      onWindow("scroll", onScroll, passive),
      onWindow("resize", onDrop, passive),
      onWindow("blur", onDrop),
      clearTimers,
    )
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
