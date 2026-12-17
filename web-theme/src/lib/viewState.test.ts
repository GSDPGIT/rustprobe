import { expect, it, vi } from "vitest"
import { readPref, savePref } from "../PublicDashboard"
import { api, bucketBy } from "./fleetClient"
import { applyWsFrame, type Node } from "./wsMerge"
import { buildSlaSamples } from "./telemetryBars"
import { sanitizeCustomCss } from "./appearanceSchema"

it("survives denied access to the storage property, before getItem or setItem", () => {
  for (const key of ["localStorage", "sessionStorage"] as const) {
    const original = Object.getOwnPropertyDescriptor(globalThis, key)
    Object.defineProperty(globalThis, key, {
      configurable: true,
      get() { throw new Error("denied") },
    })
    try {
      expect(readPref(key, "view_mode")).toBe("")
      expect(() => savePref(key, "view_mode", "grid")).not.toThrow()
    } finally {
      if (original) Object.defineProperty(globalThis, key, original)
      else Reflect.deleteProperty(globalThis, key)
    }
  }
})

it("keeps encounter order, skips unbound checks and preserves unknown regions", () => {
  const values = ["HK", "", "HK", "JP", null] as const
  expect([...bucketBy(values, (key) => key)]).toEqual([
    ["HK", ["HK", "HK"]], ["", [""]], ["JP", ["JP"]],
  ])
})

it("ages offline nodes on empty deltas using hub time without mutating snapshots", () => {
  const down = { id: 1, online: false, last_seen: 100, last_seen_ago: 20 } as Node
  const fresh = { ...down, id: 2, last_seen: 0, last_seen_ago: null }
  const up = { ...down, id: 3, online: true }
  const { nodes } = applyWsFrame([down, fresh, up], { type: "delta", ts: 240 })
  expect(nodes[0].last_seen_ago).toBe(140)
  expect(down.last_seen_ago).toBe(20)
  expect(nodes[1]).toBe(fresh)
  expect(nodes[2]).toBe(up)
  expect(applyWsFrame(nodes, { type: "delta", ts: 95 }).nodes[0].last_seen_ago).toBe(0)
})

it("selects recent SLA days and keeps today's outage even at non-default widths", () => {
  const days = [...Array.from({ length: 28 }, (_, i) => i + 70), 255, 0]
  for (const count of [7, 15, 29, 30, 31, 60]) {
    const bars = buildSlaSamples(days, count, 100)
    expect(bars).toHaveLength(count)
    expect(bars.at(-1)?.sla).toBe(0)
    expect(bars[0].sla).toBe(days[Math.max(30 - count, 0)])
    expect(bars.some((bar) => bar.sla === -1)).toBe(true)
  }
})

it("reports timeouts on the first poll instead of nesting retries inside polling", async () => {
  const fetch = vi.fn().mockRejectedValue(new DOMException("timed out", "TimeoutError"))
  vi.stubGlobal("fetch", fetch)
  try {
    await expect(api("/status-pages/test", 0)).rejects.toMatchObject({ status: 0 })
    expect(fetch).toHaveBeenCalledTimes(1)
  } finally {
    vi.unstubAllGlobals()
  }
})

it("strips image-set, @namespace, bad-string newline escapes and url-bearing CSS functions", () => {
  const dirty = [
    '.x { content: "unclosed\n}@import "https://evil.test/escape.css";',
    '@namespace x url("http://evil.test");',
    '@import "https://evil.test/{a}";',
    'body { background-image: image-set("http://evil.test/a.png" 1x); }',
    '.b { background: -webkit-image-set(url("http://evil.test/b.png") 1x); }',
    '.c { background: src("http://evil.test/c.png"); }',
    '.d { background: image("http://evil.test/d.png"); }',
    '.e { background: cross-fade(url("http://evil.test/e.png"), red); }',
    '.ok { background: url("https://cdn.example.com/bg.webp"); }',
  ].join("\n")
  const clean = sanitizeCustomCss(dirty)
  expect(clean).not.toContain("evil.test")
  expect(clean).not.toContain("image-set")
  expect(clean).not.toContain("@namespace")
  expect(clean).not.toContain("@import")
  expect(clean).toContain('url("https://cdn.example.com/bg.webp")')
})
