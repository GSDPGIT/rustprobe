import { expect, it, vi } from "vitest"
import { useWindowedRow } from "./useWindowedRow"

// Reuse a row's hook state across renders and deliver intersections manually.
const child: EventTarget = new EventTarget()
const row: EventTarget = Object.assign(new EventTarget(), { contains: (target: unknown) => target === child })
const state: boolean[] = []
let slot = 0
vi.mock("@/lib/lifetime", () => ({
  useRef: () => ({ current: row }),
  useEffect: (run: () => void) => run(),
  useState(initial: boolean) {
    const index = slot++
    state[index] ??= initial
    return [state[index], (next: boolean) => { state[index] = next }]
  },
}))

function mount() {
  state.length = 0
  let count = 0
  let intersect: (near: boolean) => void
  const render = function RowHarness() {
    slot = 0
    return useWindowedRow<HTMLElement>(false, (_, visit) => {
      intersect = near => visit(near, 44)
      return () => {}
    }, () => { count++ })
  }
  return { render, intersect: (near: boolean) => intersect(near), activations: () => count }
}

it("retains offscreen row contents until focus leaves the whole row", () => {
  const { render, intersect } = mount()
  expect(render().mounted).toBe(false)
  intersect(true)
  render().rowProps.onFocusIn()
  intersect(false)
  expect(render().mounted).toBe(true)
  render().rowProps.onFocusOut({ relatedTarget: child } as FocusEvent)
  expect(render().mounted).toBe(true)
  render().rowProps.onFocusOut({ relatedTarget: null } as FocusEvent)
  expect(render().mounted).toBe(false)
})

it("allows keyboard entry through an offscreen slot without consuming child actions or Tab", () => {
  const { render, activations } = mount()
  const { rowProps } = render()
  expect(rowProps.tabIndex).toBe(0)
  rowProps.onFocusIn()
  expect(render().mounted).toBe(true)
  const press = (key: string, target = row) => {
    let prevented = false
    render().rowProps.onKeyDown({
      key, target, currentTarget: row, preventDefault: () => { prevented = true },
    } as KeyboardEvent)
    return prevented
  }
  expect(press("Tab")).toBe(false)
  expect(press("Enter", child)).toBe(false)
  expect(activations()).toBe(0)
  expect(press("Enter")).toBe(true)
  expect(press(" ")).toBe(true)
  expect(activations()).toBe(2)
})
