import { expect, it } from "vitest"
import type { Node } from "./fleetClient"
import { nextFleetSort, sortFleet, type FleetSort } from "./readings"

const nodes = Array.from({ length: 500 }, (_, i) => ({
  id: i + 1, name: `node-${String(i + 1).padStart(3, "0")}`, online: true,
  expires_in: 500 - i, metrics: { cpu: (i + 1) / 5, net_rx: 500 - i, net_tx: 0 },
} as Node))
const initial: FleetSort = { sortBy: "default", asc: false }
const sorted = ({ sortBy, asc }: FleetSort, list = nodes) => sortFleet(list, sortBy, asc ? 1 : -1, "CNY")

it("replaces a CPU column sort with network speed and restores the original order", () => {
  const cpu = nextFleetSort(initial, "cpu")
  expect(sorted(cpu)[0]).toBe(nodes[499])
  const speed = nextFleetSort(cpu, "speed")
  expect(sorted(speed)[0]).toBe(nodes[0])
  expect(sorted(nextFleetSort(speed, "default"))).toBe(nodes)
  expect(nodes[0].id).toBe(1)
})

it("uses the same direction for the selected field and its rows after filtering", () => {
  const subset = nodes.filter(node => node.id % 3 === 0)
  const name = nextFleetSort(initial, "name")
  expect(sorted(name, subset)[0].id).toBe(3)
  const reversed = nextFleetSort(name, "name")
  expect(sorted(reversed, subset)[0].id).toBe(498)
  expect(sorted(reversed, [])).toEqual([])
  const expiry = nextFleetSort(reversed, "expiry")
  expect(expiry.asc).toBe(true)
  expect(sorted(expiry, subset)[0].id).toBe(498)
  expect(sorted(nextFleetSort(expiry, "expiry"), subset)[0].id).toBe(3)
})
