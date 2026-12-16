import type { FocusProbesMap, PublicPushCheck } from "@/lib/fleetClient"
import { Component } from "preact"
import { useEffect, useState } from "preact/hooks"
import { slotObserver, watchFullDocument } from "../../../web-shared/viewport"
import { StudioNodeCard, type Card } from "@/components/StudioNodeCard"

const pendingSlotUpdates: (() => void)[] = []
let slotFlushScheduled = false
const flushSlotUpdates = () => {
  slotFlushScheduled = false
  const batch = pendingSlotUpdates.splice(0)
  for (const apply of batch) apply()
}
const batchSlotUpdates = (apply: () => void) => {
  pendingSlotUpdates.push(apply)
  if (!slotFlushScheduled) {
    slotFlushScheduled = true
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(flushSlotUpdates)
    else queueMicrotask(flushSlotUpdates)
  }
}

const observeSlot = slotObserver(84, batchSlotUpdates)

export type Density = "compact" | "standard" | "comfortable"

export const densityOf = (value: string): Density =>
  value === "compact" || value === "comfortable" ? value : "standard"

export function useCardWindow(count: number) {
  const large = count > 36 && typeof IntersectionObserver !== "undefined"
  const [full, setFull] = useState(false)
  useEffect(() => {
    if (large) return watchFullDocument(setFull)
    setFull(false)
  }, [large])
  return large && !full
}

type GridOptions = {
  view: Omit<Card, "node" | "focusProbes" | "pushChecks">
  windowed: boolean
  geometry: string
  probes: FocusProbesMap
  pushByNode: Map<number, PublicPushCheck[]>
}

type Slot = { node: Card["node"]; options: GridOptions; eager: boolean }

type Visibility = { near: boolean; focused: boolean }

// A large fleet has one slot per node but very few mounted cards. Keep the
// observer stable over ordinary data updates and skip empty-to-empty events.
export class TelemetryCard extends Component<Slot, Visibility> {
  state = { near: this.props.eager, focused: false }
  private measured?: { geometry: string; height: number }

  private watch = (slot: HTMLDivElement | null) => {
    if (!slot) return
    let last = this.state.near
    return observeSlot(slot, (near, height) => {
      if (!near && slot.firstElementChild && height > 0) this.measured = { geometry: this.props.options.geometry, height }
      if (last === near) return
      last = near
      this.setState({ near })
    })
  }

  shouldComponentUpdate({ node, options }: Slot, next: Visibility) {
    return next.near || next.focused || this.state.near || this.state.focused
      || !options.windowed || !this.props.options.windowed
      || options.geometry !== this.props.options.geometry || node.name !== this.props.node.name
  }

  componentDidUpdate(_: Slot, previous: Visibility) {
    if (previous.focused || !this.state.focused) return
    const el = document.activeElement
    if (el?.getAttribute("data-node-slot") === String(this.props.node.id)) {
      el.querySelector("article")?.focus({ preventScroll: true })
    }
  }

  private enterFocus = () => {
    if (!this.state.focused) this.setState({ focused: true })
  }

  private leaveFocus = (event: FocusEvent) => {
    const target = event.currentTarget as HTMLElement | null
    if (target && !target.contains(event.relatedTarget as Node | null) && this.state.focused) {
      this.setState({ focused: false })
    }
  }

  private openDormant = () => {
    this.props.options.view.onOpen(this.props.node.id)
  }

  render({ node, options }: Slot, { near, focused }: Visibility) {
    const { view, windowed } = options
    const mounted = !windowed || near || focused
    const minHeight = this.measured?.geometry === options.geometry
      ? this.measured.height : view.skin.gridMode === "grid-1" ? 210 : 420

    // A focused card (including its share button) stays mounted off screen.
    return <div ref={windowed ? this.watch : undefined} className="flex min-w-0" data-node-slot={node.id}
      onFocusIn={this.enterFocus}
      onFocusOut={this.leaveFocus}
      role={mounted ? undefined : "button"} tabIndex={mounted ? -1 : 0}
      onClick={mounted ? undefined : this.openDormant}
      style={mounted ? { contain: "layout style" } : { minHeight, contain: "layout style" }}>
      {mounted ? <StudioNodeCard {...view} node={node}
        focusProbes={options.probes[node.id]} pushChecks={options.pushByNode.get(node.id)} /> : node.name}
    </div>
  }
}
