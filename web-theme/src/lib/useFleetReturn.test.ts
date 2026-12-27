import { expect, it, vi } from "vitest"
import { useFleetReturn } from "./useFleetReturn"

const origin = { current: null as number | null }
vi.mock("preact/hooks", () => ({
  useRef: () => origin,
  useCallback: (fn: unknown) => fn,
  useLayoutEffect: (apply: () => void) => apply(),
}))

function mount() {
  origin.current = null
  let current: number | null = null
  const ids = Array.from({ length: 500 }, (_, index) => index + 1)
  const focused: number[] = [], scrolled: number[] = []
  vi.stubGlobal("document", {
    querySelector(selector: string) {
      const id = ids.find(value => selector === `[data-node-slot="${value}"]`)
      if (id === undefined) return null
      return {
        focus: () => focused.push(id),
        scrollIntoView: () => scrolled.push(id),
      }
    },
  })
  const navigate = (id: number | null) => { current = id }
  const render = function FleetReturnHarness() {
    return useFleetReturn(current, navigate)
  }
  return { ids, focused, scrolled, render, navigate }
}

it("restores the originating node exactly once after a live reordering", () => {
  const { ids, focused, scrolled, render, navigate } = mount()
  try {
    render().openFromList(219)
    render()
    ids.reverse()
    navigate(null)
    render()
    render()
    expect(focused).toEqual([219])
    expect(scrolled).toEqual([219])
  } finally {
    vi.unstubAllGlobals()
  }
})

it("does not steal focus on Home, direct visits or later updates after a filtered return", () => {
  const { ids, focused, scrolled, render, navigate } = mount()
  try {
    navigate(23)
    render()
    navigate(null)
    render().openFromList(25)
    render().goHome()
    render().openFromList(500)
    render()
    ids.pop()
    navigate(null)
    render()
    ids.push(500)
    render()
    expect(focused).toEqual([])
    expect(scrolled).toEqual([])
  } finally {
    vi.unstubAllGlobals()
  }
})
