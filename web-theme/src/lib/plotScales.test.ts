import { expect, it } from "vitest"
import type { MetricPoint } from "./fleetClient"
import { clipWindow, prepareResources, RATE_FLOOR, withGaps } from "./plotScales"

function sample(ts: number): MetricPoint {
  return { ts, cpu: 0, mem_used: 0, disk_used: 0, net_rx: 0, net_tx: 8192 }
}

it("keeps original history and window-independent feature flags when zooming", () => {
  const points = [sample(1), sample(2), { ...sample(3), tcp: 0, disk_write: 4096, net_tx_max: 16384 }]
  const { rows, hasDiskIo, hasExtended } = prepareResources(points)
  expect(hasDiskIo).toBe(true)
  expect(hasExtended).toBe(true)
  expect(rows[2]).toMatchObject({
    ts: 3000, rxLift: RATE_FLOOR, txLift: 8192, txMaxLift: 16384, drLift: RATE_FLOOR, dwLift: 4096,
  })
  expect(clipWindow(rows, [1000, 2000])).toEqual(rows.slice(0, 2))
  expect(clipWindow(rows, [2000, 2500])).toBe(rows)
  const repeated = [rows[0], rows[1], rows[1], rows[2]]
  expect(clipWindow(repeated, [2000, 2000])).toEqual([rows[1], rows[1]])
  expect(clipWindow(rows, null)).toBe(rows)
  expect(points[0]).toEqual(sample(1))
})

it("places gaps between visible samples, never adding them to the hover rows", () => {
  const { rows, hasDiskIo, hasExtended } = prepareResources([1, 2, 3, 9, 10].map(sample))
  const visible = clipWindow(rows, [2000, 10000])
  expect(withGaps(visible)).toEqual([rows[1], rows[2], { ts: 6000, gap: true }, rows[3], rows[4]])
  expect(visible).toHaveLength(4)
  expect(hasDiskIo).toBe(false)
  expect(hasExtended).toBe(false)
})
