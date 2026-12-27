import { expect, it, vi } from "vitest"
import { readDetailSelection, useDashboardRoute } from "../PublicDashboard"
import { checkDetailRoute } from "../components/LinkHealthStrip"
import { selectPushTarget } from "../components/detail/HistoryPane"

let route: unknown
let mounted = false
vi.mock("@/lib/lifetime", async importOriginal => ({
  ...await importOriginal<typeof import("@/lib/lifetime")>(),
  useCallback: (fn: unknown) => fn,
  useOnMount(start: () => void) {
    if (!mounted) start()
    mounted = true
  },
  useState(init: () => unknown) {
    route ??= init()
    return [route, (next: unknown) => { route = typeof next === "function" ? next(route) : next }]
  },
}))

function RouteHarness() {
  return useDashboardRoute()
}

it("restores each visit's selected check and tab on Back without adding steps for chart changes", () => {
  route = undefined
  mounted = false
  const location = { pathname: "/" }
  const entries: { path: string; state: unknown }[] = []
  const history = {
    state: null as unknown,
    pushState(state: unknown, _: string, path: string) {
      entries.push({ path, state })
      this.state = state
      location.pathname = path
    },
    replaceState(state: unknown) {
      this.state = state
      entries[entries.length - 1].state = state
    },
  }
  const events = new EventTarget()
  vi.stubGlobal("window", Object.assign(events, { scrollTo: () => {} }))
  vi.stubGlobal("location", location)
  vi.stubGlobal("history", history)
  try {
    const [, , open] = RouteHarness()
    const checks = [{ node_id: 23, id: 801 }, { node_id: 23, id: 802 }]
    const destination = checkDetailRoute(checks[1])
    if (!destination) throw new Error("Expected an actionable check")
    open(...destination)
    expect(selectPushTarget(checks, RouteHarness()[3].checkId)).toEqual(checks[1])
    open(null)
    open(23, "e2e", 801)
    RouteHarness()[4]({ tab: "ping", checkId: 801 })
    open(null)
    expect(entries).toHaveLength(4)
    const visit = (index: number) => {
      location.pathname = entries[index].path
      history.state = entries[index].state
      events.dispatchEvent(new Event("popstate"))
      return RouteHarness()[3]
    }
    expect(visit(2)).toEqual({ tab: "ping", checkId: 801 })
    expect(visit(1)).toEqual({ tab: "all", checkId: null })
    expect(visit(0)).toEqual({ tab: "e2e", checkId: 802 })
    expect(visit(2)).toEqual({ tab: "ping", checkId: 801 })
  } finally {
    vi.unstubAllGlobals()
  }
})

it("ignores unrelated history state and selects only checks still on this node", () => {
  const state = { rustprobeDetail: { nodeId: 23, tab: "e2e", checkId: 802 } }
  expect(checkDetailRoute({ node_id: null, id: 802 })).toEqual(null)
  expect(readDetailSelection(24, state)).toEqual({ tab: "all", checkId: null })
  expect(readDetailSelection(23, null)).toEqual({ tab: "all", checkId: null })
  expect(readDetailSelection(23, { rustprobeDetail: { nodeId: 23, tab: "unknown", checkId: "802" } }))
    .toEqual({ tab: "all", checkId: null })
  expect(selectPushTarget([{ id: 804 }], 802)).toEqual({ id: 804 })
  expect(selectPushTarget([], 802)).toEqual(null)
})
