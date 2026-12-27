import { expect, it, vi } from "vitest"
import type { Node } from "@/lib/fleetClient"
import { HOVER_OPEN_DELAY_MS } from "@/lib/hoverIntent"
import { useHoverController, type HoverPreviewState } from "./useHoverController"

// Keep the controller's refs across renders without mounting the chart or
// starting history requests. Only the hover delay advances in these tests.
let preview: HoverPreviewState | null
let slot: number
const refs: { current: unknown }[] = []
vi.mock("preact/hooks", () => ({
  useState: () => [preview, (next: HoverPreviewState | null) => { preview = next }],
  useRef: (current: unknown) => refs[slot++] ??= { current },
  useCallback: (fn: unknown) => fn,
  useMemo: (fn: () => unknown) => fn(),
  useEffect: (effect: () => unknown) => effect(),
}))
vi.mock("@/lib/lifetime", () => ({ lazyWidget: () => () => [true, () => {}], useCurrent: () => {} }))
vi.mock("@/lib/fleetClient", () => ({ peekNodeHistory: () => null, fetchNodeHistory: async () => null }))
vi.mock("../../../../web-shared/viewport", () => ({
  onWindow: () => () => {},
  disposeTogether: (...callbacks: (() => void)[]) => () => callbacks.forEach(fn => fn()),
}))

const nodes = Array.from({ length: 500 }, (_, i) => ({ id: i + 1 } as Node))
const card = () => ({
  isConnected: true,
  getBoundingClientRect: () => ({ top: 120, left: 50, bottom: 300, right: 480, width: 430, height: 180 }),
}) as HTMLElement

const render = function HoverHarness(visibleNodes = nodes) {
  slot = 0
  return useHoverController({ enabled: true, suspended: false, needsHistory: false, onlineIdsKey: "", series: "ping", visibleNodes })
}

function withCards(check: () => void) {
  preview = null
  refs.length = 0
  vi.useFakeTimers()
  vi.stubGlobal("window", { innerWidth: 1440, innerHeight: 900, setTimeout, clearTimeout })
  try {
    check()
  } finally {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  }
}

it("drops a filtered preview without mouseleave and accepts another card", () => withCards(() => {
  render().onCardEnter(nodes[218], card(), 200)
  vi.advanceTimersByTime(HOVER_OPEN_DELAY_MS)
  const current = render()
  expect(current.preview?.nodeId).toBe(nodes[218].id)
  current.onPopoverEnter()
  const empty = render([])
  expect(render().preview).toBe(null)
  expect(empty.hoveredNode).toBe(null)
  render().onCardEnter(nodes[1], card(), 200)
  vi.advanceTimersByTime(HOVER_OPEN_DELAY_MS)
  expect(render().hoveredNode).toBe(nodes[1])
}))

it("allows another hover on the same node after its old card disappeared", () => withCards(() => {
  const detached = card()
  render().onCardEnter(nodes[218], detached, 200)
  Object.defineProperty(detached, "isConnected", { value: false })
  vi.advanceTimersByTime(HOVER_OPEN_DELAY_MS)
  expect(render().preview).toBe(null)
  render().onCardEnter(nodes[218], card(), 200)
  vi.advanceTimersByTime(HOVER_OPEN_DELAY_MS)
  expect(render().preview?.nodeId).toBe(nodes[218].id)
}))
