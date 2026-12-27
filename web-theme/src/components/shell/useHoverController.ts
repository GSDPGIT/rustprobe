import { disposeTogether, onWindow } from "../../../../web-shared/viewport"
import { useCallback, useEffect, useRef, useState, useMemo } from "preact/hooks"
import { lazyWidget, useCurrent } from "@/lib/lifetime"
import { fetchNodeHistory, peekNodeHistory, type Node } from "@/lib/fleetClient"
import { computeHoverPopoverLayout, HOVER_BRIDGE_GRACE_MS, HOVER_OPEN_DELAY_MS, isHeadingTowardPopover, snapshotRect, type CardRectSnapshot, type HoverPopoverLayout } from "@/lib/hoverIntent"

const usePopover = lazyWidget(() => import("@/components/HoverPanorama"))

export interface HoverPreviewState { nodeId: number; cardRect: CardRectSnapshot; layout: HoverPopoverLayout }

export function useHoverController({ enabled, needsHistory, series, onlineIdsKey, visibleNodes, suspended }: {
  enabled: boolean; needsHistory: boolean; series: "all" | "metrics" | "ping"; onlineIdsKey: string; suspended: boolean
  visibleNodes: readonly Node[]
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

  const { cancelOpen, cancelBridge, clearTimers, hide } = useMemo(() => {
    const state = ctx.current
    const cancel = (timer: "openTimer" | "bridgeTimer") => {
      const token = state[timer]
      if (token !== null) window.clearTimeout(token)
      state[timer] = null
    }
    const cancelOpen = () => {
      cancel("openTimer")
      state.pendingId = null
    }
    const cancelBridge = () => {
      cancel("bridgeTimer")
      state.deferred = null
    }
    const hide = () => {
      state.openState = state.cardEl = null
      setPreview(null)
    }
    return { cancelOpen, cancelBridge, clearTimers: disposeTogether(cancelOpen, cancelBridge), hide }
  }, [ctx, setPreview])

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
    const ids = onlineIdsKey.split(",").map(Number).filter(Number.isFinite).slice(0, 12)
    if (!ids.length) return
    let idleHandle: number | null = null
    const startWorkers = () => {
      if (!live()) return
      let idx = 0
      const runWorker = async () => {
        while (live() && idx < ids.length) {
          const id = ids[idx++]
          if (!peekNodeHistory(id, 24, series, 480)) {
            await fetchNodeHistory(id, 24, series, 480).catch(() => {})
          }
        }
      }
      for (let w = 0; w < Math.min(2, ids.length); w++) void runWorker()
    }
    const timer = window.setTimeout(() => {
      const ric = (window as Window & { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number }).requestIdleCallback
      if (typeof ric === "function") idleHandle = ric(startWorkers, { timeout: 1200 })
      else startWorkers()
    }, 240)
    const cleanup = () => {
      window.clearTimeout(timer)
      const cic = (window as Window & { cancelIdleCallback?: (id: number) => void }).cancelIdleCallback
      if (idleHandle !== null && typeof cic === "function") cic(idleHandle)
    }
    return cleanup
  }, [enabled, needsHistory, series, onlineIdsKey, suspended])

  // Filtering can remove the card without firing mouseleave. Hide the
  // preview in this render and release its pointer state and timers.
  const hoveredNode = enabled && !suspended && preview
    ? visibleNodes.find(node => node.id === preview.nodeId) ?? null : null
  useEffect(() => {
    const state = ctx.current
    if (suspended || !enabled || (preview && !hoveredNode && state.openState === preview)) close()
    else if (state.pendingId !== null && !visibleNodes.some(node => node.id === state.pendingId)) cancelOpen()
  }, [suspended, enabled, preview, hoveredNode, visibleNodes, close, cancelOpen])

  const hoverLoadedRef = useRef(false)
  hoverLoadedRef.current = Boolean(HoverComp)

  const scheduleOpen = useCallback(
    (node: Node, el: HTMLElement, y: number) => {
      clearTimers()
      const c = ctx.current
      if (c.openState && c.openState.nodeId !== node.id) hide()
      c.pendingId = node.id
      if (!hoverLoadedRef.current) warm()
      if (needsHistory && !peekNodeHistory(node.id, 24, series, 480)) {
        void fetchNodeHistory(node.id, 24, series, 480).catch(() => {})
      }

      c.openTimer = window.setTimeout(() => {
        c.openTimer = null
        if (c.pendingId !== node.id) return
        c.pendingId = null
        if (c.insidePopover || !el.isConnected) return
        const cardRect = snapshotRect(el.getBoundingClientRect())
        const layout = computeHoverPopoverLayout(
          cardRect,
          c.lastY || y,
          window.innerWidth,
          window.innerHeight,
          needsHistory,
        )
        c.cardEl = el
        const next = { nodeId: node.id, cardRect, layout }
        c.openState = next
        setPreview(next)
      }, HOVER_OPEN_DELAY_MS)
    },
    [clearTimers, needsHistory, series, warm, hide],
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
      } else { cancelBridge(); hide() }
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
      if (!c.cardEl || !(related instanceof globalThis.Node) || !c.cardEl.contains(related)) close()
    },
    [close],
  )

  useEffect(function bindViewportListeners() {
    const onTouch = () => {
      ctx.current.lastTouchMs = Date.now()
    }
    const onScroll = (event: Event) => {
      const panel = popoverElRef.current
      if (panel && event.target instanceof globalThis.Node && panel.contains(event.target)) return
      if (ctx.current.openState || ctx.current.pendingId !== null) close()
    }
    const onDrop = () => close()
    const passive = { passive: true }
    return disposeTogether(
      onWindow("touchstart", onTouch, passive),
      onWindow("scroll", onScroll, { passive: true, capture: true }),
      onWindow("resize", onDrop, passive),
      onWindow("blur", onDrop),
      clearTimers,
    )
  }, [close, clearTimers])

  const controller = { HoverComp, preview, hoveredNode, popoverElRef, onCardEnter, onCardLeave, onPopoverEnter, onPopoverLeave, dismiss }
  return controller
}
