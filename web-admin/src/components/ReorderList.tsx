import { orderSaved, showFailure, useEffect, useMemo, useRef, useState } from "@/lib/editor"
import type { ComponentProps, KeyboardEvent as ButtonKey, PointerEvent as ButtonPointer } from "react"
import { flushSync as flushDom } from "react-dom"
import { GripVertical as DragGripIcon } from "lucide-react"
import { api, jsonInit, keepOrder, moveIdToRank } from "@/lib/fleetClient"

function flipRows(tbody: HTMLTableSectionElement | null, mutate: () => void) {
  if (!tbody || matchMedia("(prefers-reduced-motion: reduce)").matches) return flushDom(mutate)
  const prevTop = new Map<HTMLTableRowElement, number>()
  for (const tr of tbody.rows) {
    if (!tr.cells.length) continue
    prevTop.set(tr, tr.getBoundingClientRect().top)
    for (const anim of tr.getAnimations()) if (anim.id === "slide") anim.cancel()
  }
  flushDom(mutate)
  for (const [tr, y0] of prevTop) {
    const delta = y0 - tr.getBoundingClientRect().top
    if (delta) {
      tr.animate({ transform: [`translateY(${delta}px)`, "none"] }, { id: "slide", duration: 150, easing: "ease-out" })
    }
  }
}

export function useDragOrder<T extends { id: number }>(items: T[], endpoint: string, reload: () => void) {
  const [draftOrder, setDraftOrder] = useState<number[]>([])
  const [activeId, setActiveId] = useState<number | null>(null)
  const pointerRef = useRef<{
    id: number; x: number; y: number; originY: number
    tbody: HTMLTableSectionElement; before: number[]
  } | null>(null)
  const saveChainRef = useRef<Promise<unknown>>(Promise.resolve())

  const { order, ids } = useMemo(() => {
    const order = keepOrder(draftOrder, items)
    return { order, ids: order.map(row => row.id) }
  }, [draftOrder, items])

  if (activeId === null && draftOrder.length && order.every((row, i) => items[i] === row)) {
    setDraftOrder([])
  }

  function preview(next: number[], body: HTMLTableSectionElement | null) {
    flipRows(body, () => setDraftOrder(next))
  }

  // Pointer moves already have a preview. Menu, undo and keyboard
  // moves supply their table so we animate them before queuing the write.
  function arrange(ids: number[], body?: HTMLTableSectionElement | null) {
    if (body !== undefined) preview(ids, body)
    if (pointerRef.current) pointerRef.current.before = ids
    const pending = saveChainRef.current
      .then(() => api(`/${endpoint}/order`, jsonInit("PUT", { ids })))
      .then(() => true, error => { setDraftOrder([]); showFailure(error); return false })
      .finally(() => { reload() })
    saveChainRef.current = pending
    return pending
  }

  useEffect(function trackPointerDrag() {
    const p = pointerRef.current
    if (!p || activeId === null) return
    const { tbody } = p
    const end = (commit: boolean) => {
      if (pointerRef.current !== p) return
      setActiveId(null)
      pointerRef.current = null
      if (!commit) return preview(p.before, tbody)
      // Ignore nodes that arrived while the pointer was held.
      const original = new Set(p.before)
      let cursor = 0
      const moved = ids.some(id => original.has(id) && id !== p.before[cursor++])
      if (moved || cursor !== p.before.length) void arrange(ids).then(ok => ok && orderSaved())
    }

    const withinTable = () => {
      const { left, right, top, bottom } = tbody.parentElement!.getBoundingClientRect()
      return p.x >= left && p.x <= right && p.y >= top && p.y <= bottom
    }

    const syncHit = () => {
      if (!withinTable()) return
      const rows = tbody.rows
      const source = tbody.querySelector<HTMLTableRowElement>(`tr[data-id="${activeId}"]`)
      if (!source) return
      const relY = p.y - source.offsetParent!.getBoundingClientRect().top
      const src = source.sectionRowIndex
      // Physical rows remain in document order, including virtual spacers.
      let dst = 0
      let end = rows.length
      while (dst < end) {
        const mid = (dst + end) >>> 1
        if (rows[mid].offsetTop + rows[mid].offsetHeight <= relY) dst = mid + 1
        else end = mid
      }
      if (src === dst || dst === rows.length || relY < rows[dst].offsetTop) return
      const dstRow = rows[dst]
      const srcH = source.offsetHeight
      if (dst > src ? relY < dstRow.offsetTop + dstRow.offsetHeight - srcH : relY >= dstRow.offsetTop + srcH) return
      const next = moveIdToRank(ids, activeId, dst + 1)
      if (next) preview(next, tbody)
    }

    const onPtr = (ev: PointerEvent) => {
      if (ev.pointerId !== p.id) return
      p.x = ev.clientX
      p.y = ev.clientY
      if (ev.type === "pointermove" && ev.buttons) syncHit()
      else end(ev.type === "pointerup" && withinTable())
    }
    const onEsc = (ev: KeyboardEvent) => ev.key === "Escape" && end(false)
    const events = new AbortController()
    const { signal } = events
    for (const kind of ["pointermove", "pointerup", "pointercancel"] as const) {
      document.addEventListener(kind, onPtr, { signal })
    }
    document.addEventListener("keydown", onEsc, { signal })
    addEventListener("scroll", syncHit, { signal })
    return () => events.abort()
  })

  useEffect(function driveAutoScroll() {
    const p = pointerRef.current
    if (!p || activeId === null) return
    const html = document.documentElement
    html.dataset.dragging = ""
    let prevTime = 0
    let rafId = 0
    const tick = (ts: number) => {
      const band = Math.min(120, innerHeight / 4)
      const { y, originY } = p
      const depth = y > originY ? Math.max(0, y - innerHeight + band) : -Math.max(0, band - y)
      const speed = Math.max(-1, Math.min(1, depth / band)) * 900
      scrollBy(0, (speed * Math.min(32, prevTime && ts - prevTime)) / 1000)
      prevTime = ts
      rafId = requestAnimationFrame(tick)
    }
    rafId = requestAnimationFrame(tick)
    return () => { cancelAnimationFrame(rafId); delete html.dataset.dragging }
  }, [activeId])

  function move(id: number, rank: number, body: HTMLTableSectionElement | null, announceRank = true) {
    const next = moveIdToRank(ids, id, rank)
    if (!next) return
    pointerRef.current = null
    setActiveId(null)
    void arrange(next, body).then(ok => ok && orderSaved(announceRank ? next.indexOf(id) + 1 : undefined))
  }

  const rowClass = `relative z-1 bg-card transition-opacity data-[dragging]:z-0 data-[dragging]:opacity-40${activeId === null ? "" : " hover:bg-card"}`
  const handle = (id: number, blocked?: () => void) => ({
    onPointerDown: (ev: ButtonPointer<HTMLButtonElement>) => {
      if (activeId !== null || ev.button !== 0) return
      if (blocked) return blocked()
      const tbody = ev.currentTarget.closest("tbody")
      if (!tbody) return
      tbody.setPointerCapture(ev.pointerId)
      pointerRef.current = { id: ev.pointerId, x: ev.clientX, y: ev.clientY, originY: ev.clientY, tbody, before: ids }
      setActiveId(id)
    },
    onKeyDown: (ev: ButtonKey<HTMLButtonElement>) => {
      const step = ev.key === "ArrowUp" ? -1 : ev.key === "ArrowDown" ? 1 : 0
      if (!step) return
      ev.preventDefault()
      if (blocked) return blocked()
      move(id, ids.indexOf(id) + step + 1, ev.currentTarget.closest("tbody"), false)
    },
  })
  const row = (id: number) => ({ "data-id": id, "data-dragging": activeId === id || undefined, className: rowClass })
  return { order, ids, activeId, rowClass, row, handle, move, arrange }
}

// All row handles use the same icon and touch target, including on remount.
const grip = {
  type: "button" as const,
  className: "cursor-grab touch-none rounded p-1 text-muted-foreground select-none hover:bg-muted hover:text-foreground active:cursor-grabbing aria-disabled:cursor-default aria-disabled:opacity-40 aria-disabled:hover:bg-transparent pointer-coarse:p-2",
  children: <DragGripIcon className="size-4" />,
}

type GripProps = ComponentProps<"button"> & { name: string }
export function DragHandle({ name, disabled, title = "拖动排序", ...attrs }: GripProps) {
  const label = `拖动 ${name} 排序`
  return <button {...grip} aria-disabled={disabled} aria-label={label} title={title} {...attrs} />
}
