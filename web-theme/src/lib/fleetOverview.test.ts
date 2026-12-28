import { expect, it } from "vitest"
import type { Node } from "./fleetClient"
import { sample, speedHistory, speedSeriesKey } from "./fleetClient"
import { summarize } from "../components/FleetOverview"

function machine(id: number, online: boolean, measured: boolean): Node {
  return {
    id, online, cpu_cores: 2, mem_total: 1024, disk_total: 4096,
    total_rx: 10, total_tx: 20, day_rx: 4, day_tx: 3, month_rx: 6, month_tx: 7,
    metrics: measured ? {
      cpu: 10, mem_used: 512, mem_total: 1024, disk_used: 0, disk_total: 4096,
      net_rx: 50, net_tx: 200,
    } : null,
  } as Node
}

it("pairs used bytes only with reporting capacity and retains full inventory", () => {
  const first = machine(1, true, true)
  first.metrics!.disk_total = 3072
  const result = summarize([first, machine(2, false, true), machine(3, true, false)])
  expect(result.memTotal).toBe(1024)
  expect(result.memUsed).toBe(512)
  expect(result.diskTotal).toBe(3072)
  expect(result.diskUsed).toBe(0)
  expect(result.memReported).toBe(1)
  expect(result.diskReported).toBe(1)
  expect(result.memInventory).toBe(3072)
  expect(result.diskInventory).toBe(12288)
  expect(result.coresTotal).toBe(6)
  expect(result.online).toBe(2)
  expect(result.allTimeBytes).toBe(90)
  expect(result.peakNode).toBe(first)
})

it("counts missing memory and disk independently across a 500-node fleet", () => {
  const nodes = Array.from({ length: 500 }, (_, i) => {
    const n = machine(i, true, true)
    if (i % 2 === 0) n.metrics!.mem_total = 0
    if (i % 5 === 0) n.metrics!.disk_used = NaN
    return n
  })
  const result = summarize(nodes)
  expect(result.memUsed).toBe(250 * 512)
  expect(result.memTotal).toBe(250 * 1024)
  expect(result.memReported).toBe(250)
  expect(result.diskTotal).toBe(400 * 4096)
  expect(result.diskUsed).toBe(0)
  expect(result.diskReported).toBe(400)
})

it("keeps entirely offline fleets distinct from live zero use", () => {
  for (const nodes of [[], [machine(1, false, true), machine(2, true, false)]]) {
    const result = summarize(nodes)
    expect(result.memReported).toBe(0)
    expect(result.diskReported).toBe(0)
    expect(result.memTotal).toBe(0)
    expect(result.diskTotal).toBe(0)
    expect(result.peakNode).toBeNull()
    expect(result.currentIo).toBeNull()
  }
})

it("reports a measured zero with coverage but never counts missing or invalid samples", () => {
  const idle = machine(1, true, true)
  idle.metrics!.net_rx = idle.metrics!.net_tx = 0
  const invalid = machine(4, true, true)
  invalid.metrics!.net_tx = NaN
  const result = summarize([idle, machine(2, true, false), machine(3, false, true), invalid])
  expect(result.currentIo).toEqual({ rx: 0, tx: 0 })
  expect(result.networkReported).toBe(1)
})

it("breaks only the group and regional sparklines that lose all samples", () => {
  const previous = new Map(speedHistory)
  speedHistory.clear()
  try {
    const east = { ...machine(1, true, true), group: "east", country: "JP" }
    const west = { ...machine(2, true, true), group: "west", country: "US" }
    const key = speedSeriesKey("group", "east")
    const region = speedSeriesKey("region", "JP")
    sample([east, west])
    sample([{ ...east, online: false }, west])
    expect(speedHistory.has(key)).toBe(false)
    expect(speedHistory.has(region)).toBe(false)
    expect(speedHistory.get(null)).toEqual([{ rx: 100, tx: 400 }, { rx: 50, tx: 200 }])
    sample([{ ...east, metrics: null }, west])
    expect(speedHistory.get(speedSeriesKey("group", "west"))).toHaveLength(3)
    sample([east, west])
    expect(speedHistory.get(key)).toEqual([{ rx: 50, tx: 200 }])
    sample([{ ...east, metrics: null }])
    expect(speedHistory.size).toBe(0)
    sample([{ ...east, metrics: { ...east.metrics!, net_rx: 0, net_tx: 0 } }])
    expect(speedHistory.get(null)).toEqual([{ rx: 0, tx: 0 }])
  } finally {
    speedHistory.clear()
    previous.forEach((value, key) => speedHistory.set(key, value))
  }
})
