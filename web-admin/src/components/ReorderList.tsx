import { useEffect, useMemo, useRef, useState, type ComponentProps, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from "react"
import { flushSync } from "react-dom"
import { GripVertical } from "lucide-react"
import { toast } from "sonner"
import { api, keepOrder } from "@/lib/controlClient"

function flipRows(tbody: HTMLTableSectionElement | null, mutate: () => void) {
  if (!tbody || matchMedia("(prefers-reduced-motion: reduce)").matches) return flushSync(mutate)
  const prevTop = new Map<HTMLTableRowElement, number>()
  for (const tr of tbody.rows) {
    if (!tr.cells.length) continue
    prevTop.set(tr, tr.getBoundingClientRect().top)
    for (const anim of tr.getAnimations()) if (anim.id === "slide") anim.cancel()
  }
  flushSync(mutate)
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
  const snapshotRef = useRef<number[]>([])
  const tbodyRef = useRef<HTMLTableSectionElement | null>(null)
  const ptrRef = useRef({ id: 0, x: 0, y: 0, originY: 0 })
  const saveChain = useRef<Promise<unknown>>(Promise.resolve())

  const order = useMemo(() => keepOrder(draftOrder, items), [draftOrder, items])
  const currentIds = () => order.map((x) => x.id)

  if (activeId === null && draftOrder.length && order.every((row, i) => items[i] === row)) {
    setDraftOrder([])
  }

  function persistOrder(nextIds: number[]) {
    snapshotRef.current = nextIds
    const write = () => api(`/${endpoint}/order`, { method: "PUT", body: JSON.stringify({ ids: nextIds }) })
    const done = saveChain.current.then(write).then(
      () => {
        reload()
        return true
      },
      (err: Error) => {
        setDraftOrder([])
        reload()
        toast.error(err.message)
        return false
      },
    )
    saveChain.current = done
    return done
  }

  function shiftRow(id: number, destIndex: number) {
    const ids = currentIds()
    const srcIndex = ids.indexOf(id)
    if (srcIndex < 0 || destIndex < 0 || destIndex >= ids.length || srcIndex === destIndex) return
    ids.splice(destIndex, 0, ...ids.splice(srcIndex, 1))
    flipRows(tbodyRef.current, () => setDraftOrder(ids))
    return ids
  }

  function abortDrag() {
    setActiveId(null)
    if (snapshotRef.current.length) flipRows(tbodyRef.current, () => setDraftOrder(snapshotRef.current))
  }

  function finishDrag(nextIds: number[]) {
    setActiveId(null)
    const before = snapshotRef.current
    const held = new Set(before)
    if (!before.length || nextIds.filter((id) => held.has(id)).join() === before.join()) return
    void persistOrder(nextIds).then((ok) => ok && toast.success("默认排序已更新", { id: "order-saved", duration: 2000 }))
  }

  function arrange(nextIds: number[], tbody: HTMLTableSectionElement | null) {
    flipRows(tbody, () => setDraftOrder(nextIds))
    return persistOrder(nextIds)
  }

  useEffect(() => {
    const tbody = tbodyRef.current
    if (activeId === null || !tbody) return
    const p = ptrRef.current

    const withinTable = () => {
      const rect = tbody.parentElement!.getBoundingClientRect()
      return p.x >= rect.left && p.x <= rect.right && p.y >= rect.top && p.y <= rect.bottom
    }

    const syncHit = () => {
      if (!withinTable()) return
      const rows = tbody.rows
      if (!rows.length) return
      const relY = p.y - rows[0].offsetParent!.getBoundingClientRect().top
      const source = tbody.querySelector<HTMLTableRowElement>(`tr[data-id="${activeId}"]`)
      if (!source) return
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
      const srcH = rows[src].offsetHeight
      if (dst > src ? relY < dstRow.offsetTop + dstRow.offsetHeight - srcH : relY >= dstRow.offsetTop + srcH) return
      shiftRow(activeId, dst)
    }

    const onPtr = (ev: PointerEvent) => {
      if (ev.pointerId !== p.id) return
      p.x = ev.clientX
      p.y = ev.clientY
      if (ev.type === "pointermove" && ev.buttons) syncHit()
      else if (ev.type === "pointerup" && withinTable()) finishDrag(currentIds())
      else abortDrag()
    }
    const onEsc = (ev: KeyboardEvent) => ev.key === "Escape" && abortDrag()
    const ptrEvents = ["pointermove", "pointerup", "pointercancel"] as const
    for (const kind of ptrEvents) document.addEventListener(kind, onPtr)
    document.addEventListener("keydown", onEsc)
    addEventListener("scroll", syncHit)
    return () => {
      for (const kind of ptrEvents) document.removeEventListener(kind, onPtr)
      document.removeEventListener("keydown", onEsc)
      removeEventListener("scroll", syncHit)
    }
  })

  useEffect(() => {
    if (activeId === null) return
    const html = document.documentElement
    html.dataset.dragging = ""
    let prevTime = 0
    let rafId = 0
    const tick = (ts: number) => {
      const band = Math.min(120, innerHeight / 4)
      const { y, originY } = ptrRef.current
      const depth = y > originY ? Math.max(0, y - innerHeight + band) : -Math.max(0, band - y)
      const speed = Math.max(-1, Math.min(1, depth / band)) * 900
      scrollBy(0, (speed * Math.min(32, prevTime && ts - prevTime)) / 1000)
      prevTime = ts
      rafId = requestAnimationFrame(tick)
    }
    rafId = requestAnimationFrame(tick)
    return () => {
      cancelAnimationFrame(rafId)
      delete html.dataset.dragging
    }
  }, [activeId])

  return {
    order,
    arrange,
    row: (id: number) => ({
      "data-id": id,
      "data-dragging": activeId === id || undefined,
      className: `relative z-1 bg-card transition-opacity data-[dragging]:z-0 data-[dragging]:opacity-40 ${
        activeId === null ? "" : "hover:bg-card"
      }`,
    }),
    handle: (id: number) => ({
      onPointerDown: (ev: ReactPointerEvent<HTMLButtonElement>) => {
        if (activeId !== null || ev.button !== 0) return
        snapshotRef.current = currentIds()
        tbodyRef.current = ev.currentTarget.closest("tbody")!
        tbodyRef.current.setPointerCapture(ev.pointerId)
        ptrRef.current = { id: ev.pointerId, x: ev.clientX, y: ev.clientY, originY: ev.clientY }
        setActiveId(id)
      },
      onKeyDown: (ev: ReactKeyboardEvent) => {
        const step = ev.key === "ArrowUp" ? -1 : ev.key === "ArrowDown" ? 1 : 0
        if (!step) return
        ev.preventDefault()
        snapshotRef.current = currentIds()
        tbodyRef.current = ev.currentTarget.closest("tbody")
        const moved = shiftRow(id, currentIds().indexOf(id) + step)
        if (moved) finishDrag(moved)
      },
    }),
  }
}

export function DragHandle({
  name,
  disabled,
  title = "拖动排序",
  ...rest
}: ComponentProps<"button"> & { name: string }) {
  return (
    <button
      type="button"
      aria-disabled={disabled}
      title={title}
      aria-label={`拖动 ${name} 排序`}
      className="cursor-grab touch-none rounded p-1 text-muted-foreground select-none hover:bg-muted hover:text-foreground active:cursor-grabbing aria-disabled:cursor-default aria-disabled:opacity-40 aria-disabled:hover:bg-transparent pointer-coarse:p-2"
      {...rest}
    >
      <GripVertical className="size-4" />
    </button>
  )
}
