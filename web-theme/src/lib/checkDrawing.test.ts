import { expect, it } from "vitest"
import { buildCurveAndArea } from "../components/charts/plotKit"
import { checkDrawing, clipWindow, findNearest, withGaps } from "./plotScales"

function sample(ts: number, val: number | null, ok = val !== null) {
  return { ts, ok, val }
}

it("bounds a dense response curve by pixel count without hiding extrema or inventing outages", () => {
  const rows = Array.from({ length: 180_000 }, (_, i) => sample(i, 5))
  rows[60].val = 800
  rows[70].val = 0
  const { points, failedXs } = checkDrawing(rows, 2, ts => ts / 1000, 180, false)
  expect(points.length).toBeLessThanOrEqual(720)
  expect(points.slice(0, 4)).toEqual([rows[0], rows[60], rows[70], rows[999]])
  expect(points.at(-1)).toBe(rows.at(-1))
  expect(points.some(row => "gap" in row)).toBe(false)
  expect(failedXs).toEqual([])
  expect(findNearest(rows, 81, 2)).toBe(rows[81])
  const zoom = clipWindow(rows, [80, 90])
  expect(checkDrawing(zoom, 2, ts => ts - 80, 180, false).points).toEqual(rows.slice(80, 91))
})

it("keeps the exact failure count while coalescing overlapping markers at original positions", () => {
  const rows = Array.from({ length: 180_000 }, (_, i) => sample(i, null))
  const { points, failureCount, failedXs } = checkDrawing(rows, 2, ts => ts / 1000 + 0.012, 180, false)
  expect(failureCount).toBe(rows.length)
  expect(failedXs.length).toBeLessThanOrEqual(181)
  expect(failedXs[0]).toBe(0.012)
  expect(points).toHaveLength(0)
})

it("respects missing latency, failed samples and long silence within one pixel", () => {
  const rows = Array.from({ length: 1000 }, (_, i) => sample(i < 700 ? i : i + 40, 40))
  rows[100] = sample(100, null, true)
  rows[250].val = 0
  rows[350] = sample(350, null)
  rows[500].val = 500
  const { points, failedXs, failureCount } = checkDrawing(rows, 2, () => 0, 1, false)
  const kept = [rows[0], rows[250], rows[500], rows.at(-1)]
  expect(points.map(row => "gap" in row ? null : row)).toEqual([kept[0], null, kept[1], null, kept[2], null, kept[3]])
  expect(failedXs).toEqual([0])
  expect(failureCount).toBe(1)
  expect(checkDrawing(rows, 2, () => 0, 1, true).points).toEqual(kept)
})

it("does not bridge rapid alternating failures or change sparse histories", () => {
  const rows = Array.from({ length: 10_000 }, (_, i) => sample(i, i % 2 ? null : i))
  const { points, failedXs, failureCount } = checkDrawing(rows, 2, ts => ts / 100, 100, false)
  expect(failureCount).toBe(5000)
  expect(failedXs).toHaveLength(100)
  expect(points.length).toBeLessThanOrEqual(800)
  expect(points.every((row, i) => i % 2 === 1 ? "gap" in row : "val" in row)).toBe(true)
  const sparse = [rows[0], rows[1], rows[100], rows[110]]
  expect(checkDrawing(sparse, 2, ts => ts, 180, false).points).toEqual(withGaps(sparse, 2))
  expect(checkDrawing(sparse, 2, ts => ts, 180, true).points).toEqual(sparse)
})

it("breaks both SVG paths at each outage and preserves isolated readings as dots", () => {
  const rows = Array.from({ length: 20_000 }, (_, i) => sample(i < 14000 ? i : i + 1000, i % 5 + 1))
  rows[5000] = sample(5000, null)
  rows[5001] = sample(5001, 200)
  rows[5002] = sample(5002, null)
  const xOf = (ts: number) => ts / 50
  for (const bridge of [false, true]) {
    const { points } = checkDrawing(rows, 2, xOf, 420, bridge)
    const geo = buildCurveAndArea(points, xOf, row => "val" in row ? row.val : null, 240, true, bridge)
    expect(geo.line.match(/M/g)).toHaveLength(bridge ? 1 : 3)
    expect(geo.area.match(/Z/g)).toHaveLength(bridge ? 1 : 3)
    expect(geo.dots).toEqual(bridge ? [] : [{ x: xOf(5001), y: 200 }])
    expect(geo.line).not.toMatch(/NaN|Infinity/)
  }
})
