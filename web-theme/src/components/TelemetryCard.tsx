import type { FocusProbesMap, PublicPushCheck } from "@/lib/fleetClient"
import { Component } from "preact"
import { useEffect, useState } from "preact/hooks"
import { slotObserver, watchFullDocument } from "../../../web-shared/viewport"
import { StudioNodeCard, type Card } from "@/components/StudioNodeCard"

const observeSlot = slotObserver(84)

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

  render({ node, options }: Slot, { near, focused }: Visibility) {
    const { view, windowed } = options
    const mounted = !windowed || near || focused
    const minHeight = this.measured?.geometry === options.geometry
      ? this.measured.height : view.skin.gridMode === "grid-1" ? 210 : 420

    // A focused card (including its share button) stays mounted off screen.
    return <div ref={windowed ? this.watch : undefined} className="flex min-w-0" data-node-slot={node.id}
      onFocusIn={() => this.setState({ focused: true })}
      onFocusOut={event => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) this.setState({ focused: false })
      }}
      role={mounted ? undefined : "button"} tabIndex={mounted ? -1 : 0}
      onClick={mounted ? undefined : () => this.props.options.view.onOpen(node.id)}
      style={mounted ? undefined : { minHeight }}>
      {mounted ? <StudioNodeCard {...view} node={node}
        focusProbes={options.probes[node.id]} pushChecks={options.pushByNode.get(node.id)} /> : node.name}
    </div>
  }
}
