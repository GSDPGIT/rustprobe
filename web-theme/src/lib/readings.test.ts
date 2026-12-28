import { createElement } from "preact"
import { it, describe, expect } from "vitest"
import { frameReader, type Metrics } from "./wsMerge"
import { classifyMatrixTask, computeDegradationHighlights, computeNodeHealth, computeRowAverage, sortMatrixNodes } from "@/components/ProbeMatrix"
import { readStatusSlug } from "../PublicDashboard"
import { carrierName, collectEdgePills, hasDnsCrossRegionUnlock, ipNativeStatus, isCrossRegionUnlock, routePillClass, unlockShortLabel } from "../components/NodeSignals"
import { selectTopStripChecks } from "../components/LinkHealthStrip"
import { smartTone } from "../components/detail/TelemetryPanels"
import { hasHomelabTelemetry, hasNetSecurityTelemetry } from "../components/NodeWorkspace"
import { formatIncidentTimestamp, incidentSeverityMeta, incidentStatusMeta } from "../components/StatusPage"
import themeManifest from "../../theme.json"
import type { NodeDelta, WsFrame } from "./wsMerge"
import { applyWsFrame, groupsOf, incidentBody, isIncidentActive, normalizeFocusProbes, safeNodes, sample, speedHistory, speedSeriesKey, type Incident, type Node } from "./fleetClient"
import { axisBytes, axisTop, clampZoomRange, computeSeriesStats, despike, inferIntervalSec, percentile, quarters, RATE_FLOOR, rateAxis, timeTicks, windows, withGaps } from "./plotScales"
import { DEFAULT_CONFIG, getStudioSkin, hasAnyHoverSection, isStudioSkin, isValidWallpaperUrl, LAYOUTS, LEGACY_SKIN_MAP, MAX_CUSTOM_CSS_LEN, normalizeConfig, PALETTES_BY_LAYOUT, sanitizeCustomCss, STUDIO_SKINS, type LayoutId, type LegacyLayoutId, type PaletteId, type PlaceholderColor, type SkinId } from "./appearanceSchema"
import { applyRatesPayload, baseOf, bytes, compactBytes, convertCurrency, countryDisplayName, cpuName, cycle, cycleMonths, deployed, escapeCsvCell, fleetBilling, fleetParts, getRatesMeta, isInMaintenance, money, monthUsage, monthlyCost, muteRemainingText, osName, pair, percent, powerHoursText, remainingValue, shortMoney, sinceSeen, splitRemarks, trafficResetCountdown, uptime } from "./readings"
import { computeHoverPopoverLayout, isHeadingTowardPopover } from "./hoverIntent"
import { getLang, normalizeLang, setLang, t } from "./i18n"
import { mountCoverage, diskRate } from "./readings"
import { memo } from "./renderCache"
import { buildSlaSamples, focusReading, latencyGradientFor, normalizeLatencySamples, pushReading, slaBarStyle, cardFailureLabel } from "./telemetryBars"

describe("byte & traffic helpers", () => {
  it("formats binary & decimal sizes cleanly without sub-byte drift", () => {
    const cases: [number, string, number?][] = [
      [0, "0 B"], [0.5, "0 B"], [-10, "0 B"], [1023, "1023 B"], [1024, "1.00 KB"],
      [10 * 1024, "10.0 KB"], [100 * 1024, "100 KB"], [1e12, "1.00 TB", 1000],
    ]
    for (const [val, out, base] of cases) expect(bytes(val, undefined, base)).toBe(out)
    expect([compactBytes(1536), baseOf({ traffic_base: 1000 }), baseOf({})]).toEqual(["1.5K", 1000, 1024])
  })

  it("shares unit on pair() only when magnitudes align", () => {
    expect([pair(300 * 1024 ** 2, 900 * 1024 ** 2), pair(300 * 1024 ** 2, 3 * 1024 ** 3)]).toEqual([
      "300.00 / 900.00 MB", "300 MB / 3.00 GB",
    ])
  })

  it("evaluates billing traffic modes and explicit overrides", () => {
    const modeCases: [Record<string, unknown>, number][] = [
      [{ month_rx: 100, month_tx: 250, traffic_mode: "sum" }, 350],
      [{ month_rx: 100, month_tx: 250, traffic_mode: "max" }, 250],
      [{ month_rx: 100, month_tx: 250, traffic_mode: "up" }, 250],
      [{ month_rx: 100, month_tx: 250, traffic_mode: "down" }, 100],
      [{ month_used: 999, month_rx: 100, month_tx: 250, traffic_mode: "sum" }, 999],
    ]
    for (const [sample, expected] of modeCases) expect(monthUsage(sample as Node)).toBe(expected)
  })
})

describe("remark tags & hardware formatters", () => {
  it("tokenizes public_remark on pipe and dot separators", () => {
    expect([splitRemarks("CN2 GIA | DMIT · 三网直连"), splitRemarks("  BGP 优化 |  | 10Gbps  "), splitRemarks(""), splitRemarks(undefined)])
      .toEqual([["CN2 GIA", "DMIT", "三网直连"], ["BGP 优化", "10Gbps"], [], []])
  })

  it("strips vendor noise from OS/CPU labels and computes uptime/percent", () => {
    expect([
      osName("Debian GNU/Linux 13 (trixie)"),
      cpuName("Intel(R) Xeon(R) CPU E5-2680 8-Core Processor"),
      uptime(2 * 86400 + 5 * 3600),
      percent(150, 100),
    ]).toEqual(["Debian 13", "Intel Xeon E5-2680", "2 天 5 时", 150])
  })
})

const annualPlan = { price: 120, currency: "CNY", billing_cycle: "yearly" }
function twoSubscriptions() {
  const annual = { ...annualPlan, expires_at: "2027-06-01", expires_in: 182.5 }
  const monthly = { price: 30, currency: "CNY", billing_cycle: "monthly", expires_at: "2026-12-05", expires_in: 5 }
  const charges = fleetBilling([annual as Node, monthly as Node], "CNY")
  expect(charges.monthly).toBeCloseTo(40, 2)
  return charges
}

describe("FX conversion, monthly cost & residual value", () => {
  it("converts major currencies and renders compact amounts", () => {
    expect(convertCurrency(100, "CNY", "CNY")).toEqual(100)
    expect(convertCurrency(10, "USD", "CNY")).toBeCloseTo(72.4, 1)
    expect(convertCurrency(10, "USD", "HKD")).toBeGreaterThan(75)
    expect([money(100, "CNY"), shortMoney(128.5, "CNY"), shortMoney(1200, "JPY")]).toEqual(["¥100.00", "¥128.5", "JP¥1,200"])
  })

  it("computes cycle labels, monthly amortized cost, and remaining value", () => {
    expect([cycle("yearly"), cycle("60m"), cycle("once"), cycleMonths("quarterly")]).toEqual(["年付", "5 年付", "一次性", 3])
    expect(remainingValue({ price: 36.5, currency: "USD", billing_cycle: "yearly", expires_at: "2027-06-01", expires_in: 182.5 }, "USD")).toBeCloseTo(18.25, 2)
    expect(remainingValue({ price: 49.99, currency: "USD", billing_cycle: "yearly", expires_at: "2026-01-01", expires_in: -3 }, "CNY")).toBe(0)
    expect(remainingValue({ price: 120, currency: "USD", billing_cycle: "once", expires_at: null, expires_in: null }, "CNY")).toBeNull()
    expect(monthlyCost(annualPlan, "CNY")).toBe(10)

    const summary = twoSubscriptions()
    expect([summary.paidCount, summary.expiringSoon]).toEqual([2, 1])
    expect(summary.remaining).toBeCloseTo(65, 2)
  })
})

describe("chart math, gap detection & despike filter", () => {
  it("inserts gap markers when timestamp jump exceeds 2x median cadence", () => {
    const broken = withGaps([0, 60, 120, 180, 600, 660].map((ts) => ({ ts, v: 1 })))
    const steady = withGaps([0, 60, 180, 240].map((ts) => ({ ts, v: 1 })))
    expect([broken.some((r) => "gap" in r && r.gap), steady.every((r) => !("gap" in r))]).toEqual([true, true])
  })

  it("constructs round rate axes, quarter grids, and history windows", () => {
    expect([RATE_FLOOR, axisTop(63, 4, 100)]).toEqual([1024, 80])
    expect(quarters(32 * 1024 * 1024).map(axisBytes)).toEqual(["0 B", "8 MB", "16 MB", "24 MB", "32 MB"])
    expect(rateAxis(209, 70 * 1024 ** 2).domain.map(axisBytes)).toEqual(["1 KB", "100 MB"])
    expect(windows(365).slice(-1)[0]).toEqual({ hours: 8760, label: "1 年" })
    const dayAgo = Date.now() - 86_400_000
    expect(timeTicks(dayAgo, Date.now()).length).toBeLessThanOrEqual(8)
  })

  it("filters single-point spikes via Hampel while keeping sustained jumps and nulls", () => {
    const baseline = [20, 21, 20, 22, 21, 20, 21]
    const series = [
      { samples: baseline, expected: baseline },
      { samples: [20, null, 900, null, 21], expected: [20, null, 21, null, 21] },
    ]
    for (const { samples, expected } of series) expect(despike(samples)).toEqual(expected)
    expect([despike([20, 21, 20, 900, 21, 20, 21])[3], despike([180, 180, 181, 180, 2000, 180, 180, 181, 180])[4]]).toEqual([21, 180])
    const sustained = [20, 21, 300, 310, 305, 300, 21, 20]
    expect(despike(sustained).slice(2, 6)).toEqual([300, 310, 305, 300])
  })
})

const usage = (tcp: number, udp: number, procs: number) => ({ tcp, udp, procs })
const traffic = (total_rx: number, total_tx: number, month_rx: number, month_tx: number) =>
  ({ total_rx, total_tx, month_rx, month_tx })

function sampleHost(changes: Partial<Metrics>, fields: Partial<Node>) {
  const metrics: Metrics = {
    ...usage(5, 2, 40),
    ...traffic(1000, 2000, 500, 200),
    load: [0.1, 0.2, 0.3], uptime: 100, cpu: 12,
    mem_total: 1024, mem_used: 512, disk_total: 2048, disk_used: 1024,
    net_rx: 500, net_tx: 200, swap_total: 0, swap_used: 0,
    ...changes,
  }
  return { id: 1, online: true, cpu_cores: 2, mem_total: metrics.mem_total, ...fields, metrics } as Node
}

describe("hardware state across the live dashboard", () => {
  it("shows drive warnings, high wear and unknown status separately from healthy drives", () => {
    expect(smartTone("unknown").text).not.toContain("健康")
    expect(smartTone("ok", 90).text).toContain("WARN")
    expect(smartTone("warn", 100).text).toContain("CRIT")
    expect(smartTone("bad").text).toContain("CRIT")
    expect(smartTone("passed").text).toContain("OK")
  })

  it("distinguishes APC, NUT and missing power input without substring matches", () => {
    for (const [status, expected] of [
      ["ONBATT", "warn"], ["ol chrg", "ok"], ["ONLINE", "ok"], ["OB LB", "danger"],
      ["ONLINE LOWBATT", "danger"], ["COMMLOST", "info"], ["OL NOCOMM", "info"], ["NOBATT", "info"],
    ]) {
      const node = sampleHost({ ups: { status, charge_pct: 61 } }, {})
      const ups = collectEdgePills(node)[0]
      expect(ups.tone, status).toBe(expected)
      if (expected === "info") expect(ups.label).toContain(status)
    }
  })

  it("does not mark a pool with errors or missing health as online", () => {
    for (const [health, errors, tone] of [["ONLINE", 7, "danger"], ["", 0, "info"], ["DEGRADED", 0, "warn"]] as const) {
      const pool = { name: "tank", health, errors, alloc: 15, size: 42 }
      const pill = collectEdgePills(sampleHost({ zfs: [pool] }, {}))[0]
      expect(pill.tone).toBe(tone)
      if (errors) expect(pill.title).toContain("7")
    }
  })
})

describe("api safety, fleet status and theme config validation", () => {
  const host = { group: "亚太", last_seen: 10, last_seen_ago: 90 }

  it("does not double count a user group named like a region key", () => {
    const previous = new Map(speedHistory)
    speedHistory.clear()
    try {
      sample([sampleHost({}, { group: "__region:GB", country: "UK" })])
      expect(speedHistory.size).toBe(3)
      expect(speedHistory.has(speedSeriesKey("region", "GB"))).toBe(true)
      expect(speedHistory.has(speedSeriesKey("group", "__region:GB"))).toBe(true)
      for (const samples of speedHistory.values()) expect(samples.at(-1)).toEqual({ rx: 500, tx: 200 })
    } finally { speedHistory.clear(); previous.forEach((points, key) => speedHistory.set(key, points)) }
  })

  it.each([{ cpu: Number.NaN }, { net_tx: -1 }, { mem_used: Infinity }])(
    "isolates malformed node metrics and tracks per-group speed history: %j",
    invalid => {
      const [bad, good] = safeNodes([sampleHost(invalid, { ...host, id: 2 }), sampleHost({}, host)])
      expect(bad.metrics).toBeNull()
      expect(good.metrics).not.toBeNull()
      expect(groupsOf([good, { group: "" }])).toEqual(["亚太"])
      const history = new Map(speedHistory)
      speedHistory.clear()
      try {
        sample([good])
        expect(speedHistory.get(speedSeriesKey("group", host.group))?.at(-1)?.rx).toBe(500)
      } finally { speedHistory.clear(); history.forEach((points, key) => speedHistory.set(key, points)) }
      expect(sinceSeen(good)).toBe(90)
      expect(deployed(good)).toBe(true)
      expect(fleetParts([good])).toEqual(["全部在线"])
    },
  )

  it("keeps ordered frame delivery after a malformed message", async () => {
    const seen: unknown[] = []
    const read = frameReader()
    const receive = (frame: unknown) => { seen.push(frame) }
    read("1", receive)
    read("{", receive, () => { seen.push("dropped") })
    await read("2", receive)
    expect(seen).toEqual([1, "dropped", 2])
  })

  it("validates theme.json config against select options", () => {
    const preferences = { show_summary: false, default_view: "matrix", show_billing: true, target_currency: "USD" }
    const clean = normalizeConfig({ ...preferences, notice: "  系统升级维护中  " })
    expect(clean).toEqual({ ...DEFAULT_CONFIG, ...preferences, notice: "系统升级维护中" })
    const fallback = normalizeConfig({ default_view: "invalid", target_currency: "BTC", probe_strip_bars: 999 })
    expect(fallback).toMatchObject({ default_view: "grid", target_currency: "CNY", probe_strip_bars: 60 })
    expect(normalizeConfig({ probe_strip_bars: 4 }).probe_strip_bars).toBe(12)
    expect(normalizeConfig({ probe_strip_bars: 36 }).probe_strip_bars).toBe(36)
  })

  it("wraps memoized components as separate child VNodes so inner hooks remain independent", () => {
    const Inner = ({ label }: { label: string }) => createElement("span", null, label)
    const Wrapped = memo(Inner)
    const vnode = createElement(Wrapped, { label: "ok" })
    expect(typeof vnode.type).toBe("function")
    expect((vnode.type as { displayName?: string }).displayName).toBe("Memo(Inner)")
  })

  it("formats v3.0 SMART power_hours, maintenance windows, and map view config", () => {
    expect(powerHoursText(undefined)).toBe("—")
    expect(powerHoursText(18)).toBe("18h")
    expect(powerHoursText(4280)).toBe("4,280h (178天)")
    expect(powerHoursText(19500)).toBe("19,500h (2.2年)")

    const now = 1_700_000_000
    expect(isInMaintenance({ mute_until: now + 3600 }, now)).toBe(true)
    expect(isInMaintenance({ mute_until: now - 10 }, now)).toBe(false)
    expect(isInMaintenance({ mute_until: 0 }, now)).toBe(false)
    expect(muteRemainingText(now + 7500, now)).toContain("计划维护中")

    const parts = fleetParts(
      [
        { online: true, cpu_cores: 4, mem_total: 1024 },
        { online: false, cpu_cores: 4, mem_total: 1024, mute_until: now + 1800 },
        { online: false, cpu_cores: 2, mem_total: 1024, mute_until: 0 },
      ],
      now,
    )
    expect(parts).toEqual(["1 维护中", "1 离线"])
    expect(normalizeConfig({ default_view: "map" }).default_view).toBe("map")
  })
})

// Exercise both wire forms: explicitly empty removals and omitted removals.
type FastSample = Omit<NodeDelta, "id" | "online" | "last_seen">
const fastFrame = (ts: number, sample: FastSample, removed?: number[]): WsFrame => ({
  type: "delta",
  ts,
  upserts: [{ id: 1, online: true, last_seen: ts, ...sample }],
  ...(removed && { removed }),
})

describe("v4.0 incremental WS delta lossless merge & status page helpers", () => {
  const totals = {
    ...traffic(5000, 6000, 1000, 2000),
    mem_total: 8 * 1024 ** 3, swap_total: 1024 ** 3, disk_total: 80 * 1024 ** 3,
  }
  const makeRichNode = (id: number, name: string): Node =>
    ({
      id, name, sort: id, public: true, online: true, country: "US", group: "北美核心",
      public_remark: "CN2 GIA | DMIT", mute_until: 0, sla_30d: 99.98,
      uptime_bars: Array.from({ length: 30 }, () => 100), last_seen: 1764615000, last_seen_ago: 0,
      os: "Debian GNU/Linux 13", kernel: "6.12.6-amd64", arch: "x86_64", virt: "kvm",
      cpu_name: "AMD EPYC 9654", cpu_cores: 4, ...totals,
      agent_version: "4.0.0", price: 39.9, currency: "USD",
      billing_cycle: "yearly", expires_at: "2027-06-01", expires_in: 180,
      traffic_limit: 1024 ** 4, traffic_mode: "sum", traffic_reset_day: 1,
      month_used: 3000,
      month_start: "2026-12-01", day_rx: 100, day_tx: 200,
      metrics: { ...totals,
        ...usage(24, 6, 105),
        uptime: 3600, cpu: 10.5, cpu_steal: 0.2, cpu_iowait: 0.4, load: [0.42, 0.38, 0.31],
        mem_used: 2 * 1024 ** 3, mem_cached: 1024 ** 3, swap_used: 0, disk_used: 20 * 1024 ** 3,
        disks: [{ mount: "/", fs: "ext4", total: 80 * 1024 ** 3, used: 20 * 1024 ** 3 }],
        net_rx: 1024, net_tx: 2048, temp: 44.5, oom_kills: 0, containers_running: 2, containers_total: 2,
        containers: [{ name: "nginx", state: "running", cpu: 1.2, mem: 32 * 1024 ** 2 }],
        gpus: [{ name: "RTX 4090", util: 55, mem_used: 8 * 1024 ** 3, mem_total: 24 * 1024 ** 3, temp: 62 }],
        smart: [{ device: "nvme0n1", model: "Samsung 990 PRO", health: "ok", wear_pct: 2, power_hours: 3200 }],
        routes: [{ carrier: "CT", detail: "59.43.* Direct", line: "CN2 GIA", rtt_ms: 132 }],
        unlocks: [{ region: "US", service: "Netflix", status: "ok" }],
        services: [{ detail: "active", kind: "systemd", name: "nginx", ok: true, target: "systemd:nginx" }],
      },
    }) as Node

  it("keeps coverage with its mount list across fast frames and retires it on replacement", () => {
    const node = makeRichNode(1, "rack")
    const disks = Array.from({ length: 16 }, (_, i) => ({ mount: `/v${i}`, fs: "ext4", total: 100, used: i }))
    const full = { ...node, metrics: { ...node.metrics!, disks, disk_mount_count: 500 } }
    const accounting = { ...traffic(5100, 6100, 1100, 2100), day_rx: 180, day_tx: 280 }
    const [current] = applyWsFrame([full], fastFrame(123, { ...accounting, fast: {
      ...usage(26, 7, 112), uptime: 3602, cpu: 32, mem_used: 4096, net_rx: 800, net_tx: 720,
      swap_used: 0, disk_used: 1024,
    } })).nodes
    expect(current.metrics?.disks).toBe(disks)
    expect(current.metrics?.disk_mount_count).toBe(500)
    expect(mountCoverage(disks.length, current.metrics?.disk_mount_count)).toEqual({ count: 500, sampled: true })
    const [fresh] = applyWsFrame([current], fastFrame(124, { ...accounting, node })).nodes
    expect(fresh.metrics?.disk_mount_count).toBeUndefined()
    expect(mountCoverage(fresh.metrics!.disks!.length)).toBeNull()
  })

  it("keeps valid totals but drops a malformed mount group instead of rendering a broken list", () => {
    const node = makeRichNode(1, "rack")
    const part = node.metrics!.disks![0]
    for (const disks of ["broken", [null], [{ ...part, used: -1 }], [{ ...part, total: 0 }], [{ ...part, fs: {} }]]) {
      const metrics = { ...node.metrics, disks, disk_mount_count: 500 } as unknown as Metrics
      const [clean] = safeNodes([{ ...node, metrics }])
      expect(clean.metrics?.disk_used).toBe(metrics.disk_used)
      expect(clean.metrics?.disks).toBeUndefined()
      expect(clean.metrics?.disk_mount_count).toBeUndefined()
    }
  })

  it("distinguishes unknown coverage and unavailable disk readings from complete and idle samples", () => {
    expect(mountCoverage(0, 500)).toBeNull()
    expect(mountCoverage(16, 16)).toBeNull()
    expect(mountCoverage(2, 500)).toEqual({ count: 500, sampled: false })
    for (const count of [undefined, 12, 17.3, 2 ** 32, Infinity]) {
      expect(mountCoverage(16, count)).toEqual({ count: null, sampled: false })
    }
    for (const rate of [undefined, NaN, -1, Infinity]) expect(diskRate(rate)).toBe("—")
    expect(diskRate(0)).toBe("0 B/s")
    expect(diskRate(1024)).toBe("1.0 KB/s")
  })

  it("does not turn unknown capacity into a measured percentage on the next fast frame", () => {
    const node = makeRichNode(1, "rack")
    const unknown = { ...node, metrics: { ...node.metrics!, disk_total: 0, mem_total: 0 } }
    const [current] = applyWsFrame([unknown], fastFrame(123, {
      ...traffic(5100, 6100, 1100, 2100), day_rx: 180, day_tx: 280,
      fast: { ...usage(26, 7, 112), uptime: 3602, cpu: 32, mem_used: 4096, net_rx: 800, net_tx: 720,
        swap_used: 0, disk_used: 1024 },
    })).nodes
    expect(current.metrics?.disk_total).toBe(0)
    expect(current.metrics?.mem_total).toBe(0)
    expect(current.disk_total).toBe(node.disk_total)
  })

  it("retires a lost temperature sensor on the next fast sample and accepts its return", () => {
    const node = makeRichNode(1, "rack")
    const accounting = { ...traffic(5100, 6100, 1100, 2100), day_rx: 180, day_tx: 280 }
    const latest = {
      ...usage(26, 7, 112), uptime: 3602, cpu: 32, mem_used: 4096, net_rx: 800, net_tx: 720,
      swap_used: 0, disk_used: 1024,
    }
    const update = (previous: Node[], ts: number, fast?: FastSample["fast"]) =>
      applyWsFrame(previous, fastFrame(ts, { ...accounting, fast })).nodes
    const hot = update([node], 1764615002, { ...latest, temp: 93 })
    const idle = update(hot, 1764615004)
    expect(idle[0].metrics?.temp).toBe(93)
    const lost = update(idle, 1764615006, latest)
    expect(lost[0].metrics?.temp).toBeUndefined()
    expect(hot[0].metrics?.temp).toBe(93)
    expect(lost[0].metrics?.load).toEqual(node.metrics?.load)
    expect(lost[0].metrics?.cpu_iowait).toBe(0.4)
    expect(lost[0].metrics?.gpus?.[0].temp).toBe(62)
    expect(update(lost, 1764615008, { ...latest, temp: 47 })[0].metrics?.temp).toBe(47)
  })

  it("applies snapshot, merges fast-only deltas losslessly, replaces full nodes, and prunes removed IDs", () => {
    const n1 = makeRichNode(1, "LA · CN2 GIA")
    const n2 = makeRichNode(2, "Tokyo · SoftBank")
    const inc: Incident = {
      id: 10,
      title: "Planned Route Optimization",
      status: "watching",
      severity: "maintenance",
      message: "BGP convergence test",
      created_at: 1764615000,
    }

    // 1. Snapshot frame
    const snap = applyWsFrame(null, { type: "snapshot", nodes: [n1, n2], incidents: [inc] })
    expect(snap.nodes).toHaveLength(2)
    expect(snap.incidents).toEqual([inc])

    // 2. Fast-only delta on node #1 (no `node` object attached)
    const afterFast = applyWsFrame(snap.nodes, fastFrame(1764615002, {
      last_seen_ago: 0,
      mute_until: 0,
      day_rx: 150,
      day_tx: 260,
      ...traffic(5050, 6060, 1050, 2060),
      month_used: 3110,
      fast: {
        uptime: 3602,
        cpu: 48.8,
        mem_used: 3 * 1024 ** 3,
        net_rx: 98_304,
        net_tx: 49_152,
        disk_used: 21 * 1024 ** 3,
        swap_used: 128,
        ...usage(39, 11, 112),
        temp: 51.2,
        oom_kills: 2,
      },
    }, []))

    const merged1 = afterFast.nodes[0]
    expect(merged1.metrics?.cpu).toBe(48.8)
    expect(merged1.metrics?.net_rx).toBe(98_304)
    expect(merged1.metrics?.oom_kills).toBe(2)
    expect(merged1.month_used).toBe(3110)
    expect(merged1.total_rx).toBe(5050)
    // Verify slow arrays & SLA fields are 100% preserved!
    expect(merged1.sla_30d).toBe(99.98)
    expect(merged1.uptime_bars).toHaveLength(30)
    for (const field of ["disks", "containers", "gpus", "smart", "routes", "unlocks", "services"] as const) {
      expect(merged1.metrics?.[field], field).toEqual(n1.metrics?.[field])
    }
    expect(merged1.metrics?.load).toEqual([0.42, 0.38, 0.31])
    expect(afterFast.incidents).toBeUndefined()

    // 3. Full-node upsert (updating node #2 name + inserting node #3) + pruning removed node #1
    const n2Updated = { ...n2, name: "Tokyo · Pro v4" }
    const n3New = makeRichNode(3, "Frankfurt · 9929")
    const afterFullAndPrune = applyWsFrame(afterFast.nodes, {
      type: "delta",
      ts: 1764615004,
      upserts: [n2Updated, n3New].map(node => ({
        id: node.id, online: true, last_seen: 1764615004,
        day_rx: 0, day_tx: 0, month_rx: 0, month_tx: 0,
        total_rx: 0, total_tx: 0, node,
      })),
      removed: [1],
    })

    expect(afterFullAndPrune.nodes.map((n) => n.id)).toEqual([2, 3])
    expect(afterFullAndPrune.nodes[0].name).toBe("Tokyo · Pro v4")
    expect(afterFullAndPrune.nodes[1].name).toBe("Frankfurt · 9929")

    // 4. Offline transition via delta (`online: false, fast: null`)
    const afterOffline = applyWsFrame(afterFullAndPrune.nodes, {
      type: "delta",
      ts: 1764615006,
      upserts: [
        {
          id: 2,
          online: false,
          last_seen: 1764615000,
          last_seen_ago: 6,
          day_rx: 10,
          day_tx: 20,
          month_rx: 100,
          month_tx: 200,
          total_rx: 500,
          total_tx: 600,
          fast: null,
        },
      ],
      removed: [],
    })
    expect(afterOffline.nodes[0].online).toBe(false)
    expect(afterOffline.nodes[0].metrics).toBeNull()
    expect(afterOffline.nodes[0].sla_30d).toBe(99.98)
  })

  it("formats v4.0 route pills, unlock labels, and incident status helpers", () => {
    expect(carrierName("CT")).toBe("电信")
    expect(carrierName("CU")).toBe("联通")
    expect(carrierName("CM")).toBe("移动")
    expect(routePillClass("CN2 GIA")).toContain("80")
    expect(routePillClass("CU 9929")).toContain("225")
    expect(routePillClass("CMIN2")).toContain("275")
    expect(unlockShortLabel({ region: "SG", service: "Netflix", status: "ok" })).toBe("NF SG")
    expect(unlockShortLabel({ region: "US", service: "ChatGPT", status: "ok" })).toBe("GPT US")

    expect(isIncidentActive({ id: 1, title: "A", status: "investigating", created_at: 1000 })).toBe(true)
    expect(isIncidentActive({ id: 2, title: "B", status: "resolved", created_at: 1000 })).toBe(false)
    expect(isIncidentActive({ id: 3, title: "C", status: "watching", created_at: 1000, resolved_at: 1200 })).toBe(false)
    expect(incidentBody({ id: 1, title: "A", status: "watching", created_at: 1, body: "  hello  " })).toBe("hello")
    expect(incidentStatusMeta("investigating").label).toBe("正在排查")
    expect(incidentSeverityMeta("critical")?.label).toBe("严重故障")
    expect(formatIncidentTimestamp(1764615000)).toMatch(/\d{2}/)
  })
})

describe("v5.0 i18n dynamic dictionaries, wallpaper safety, progressive disclosure & custom domain routing", () => {
  it("switches zh-CN / en-US / ja-JP dictionaries via dynamic import and restores zh-CN", async () => {
    expect(normalizeLang("en")).toBe("en-US")
    expect(normalizeLang("ja-JP")).toBe("ja-JP")
    expect(normalizeLang("jp")).toBe("ja-JP")
    expect(normalizeLang("zh")).toBe("zh-CN")

    expect(getLang()).toBe("zh-CN")
    expect(t("online")).toBe("在线")

    await setLang("en-US")
    expect(getLang()).toBe("en-US")
    expect(t("online")).toBe("Online")
    expect(t("ipBlocked")).toBe("IP Blocked")

    await setLang("ja-JP")
    expect(getLang()).toBe("ja-JP")
    expect(t("online")).toBe("稼働中")
    expect(t("portBlocked")).toBe("ポート遮断")

    await setLang("zh-CN")
    expect(getLang()).toBe("zh-CN")
    expect(t("online")).toBe("在线")
  })

  it("validates wallpaper_url strictly and clamps blur / card_opacity", () => {
    const invalid = [
      "", "https://", "https://a.com/a b.png", "http://insecure.example/bg.jpg",
      "//protocol-relative.example/bg.jpg", 'https://cdn.example/a.jpg")',
    ]
    for (const value of invalid) expect(isValidWallpaperUrl(value), value).toBe(false)
    for (const value of ["https://images.example.com/rustprobe.webp", "/img.png", "/wallpapers/rustprobe.jpg"]) {
      expect(isValidWallpaperUrl(value), value).toBe(true)
    }

    const wpCfg = normalizeConfig({
      wallpaper_url: " https://images.example.com/bg.webp ",
      wallpaper_blur: "99",
      card_opacity: "0.1",
    })
    expect(wpCfg.wallpaper_url).toBe("https://images.example.com/bg.webp")
    expect(wpCfg.wallpaper_blur).toBe(64)
    expect(wpCfg.card_opacity).toBe(0.3)
  })

  it("enforces UI Iron Rule #1: zero extra pills/panels on ordinary VPS, crisp pills on Homelab & NetDiag nodes", async () => {
    await setLang("zh-CN")
    const baseVps = sampleHost({
      uptime: 1000,
      cpu: 8,
      load: [0.1, 0.1, 0.1],
      mem_total: 2048,
      disk_total: 40960,
      disk_used: 8192,
      net_rx: 100,
      net_tx: 100,
      total_tx: 1000,
      month_tx: 500,
      tcp: 10,
      procs: 50,
    }, { name: "Clean Cloud VPS" })

    // Ordinary healthy VPS -> ZERO extra pills and ZERO extra detail sections!
    expect(collectEdgePills(baseVps)).toEqual([])
    expect(hasHomelabTelemetry(baseVps)).toBe(false)
    expect(hasNetSecurityTelemetry(baseVps)).toBe(false)

    // Cross-border blocked offline node -> renders IP Blocked + RBL pills even while offline
    const blockedNode: Node = {
      ...baseVps,
      online: false,
      metrics: null,
      net_diag: "ip_blocked",
      rbl_hits: ["zen.spamhaus.org", "bl.spamcop.net"],
    }
    const blockedPills = collectEdgePills(blockedNode)
    expect(blockedPills.map((p) => p.label)).toEqual(["疑似被墙", "RBL ×2"])
    expect(hasHomelabTelemetry(blockedNode)).toBe(false)
    expect(hasNetSecurityTelemetry(blockedNode)).toBe(true)

    // Homelab host with PVE + degraded ZFS + on-battery UPS -> prioritizes degraded/battery & caps Homelab pills at 2
    const homelabNode = sampleHost({
      ...baseVps.metrics!,
      ssh_failed: 920,
      pve: { lxc_running: 6, lxc_total: 7, qemu_running: 2, qemu_total: 2 },
      ups: { status: "OB DISCHRG", charge_pct: 74, runtime_secs: 1500, power_w: 110 },
      zfs: [{ name: "tank", health: "DEGRADED", size: 4 * 1024 ** 4, alloc: 1024 ** 4 }],
    }, baseVps)
    const hlPills = collectEdgePills(homelabNode)
    expect(hlPills).toHaveLength(2)
    expect(hlPills.map((p) => p.label)).toEqual(["ZFS DEGRADED", "UPS 电池供电"])
    expect(hasHomelabTelemetry(homelabNode)).toBe(true)
    expect(hasNetSecurityTelemetry(homelabNode)).toBe(true)

    // Preserves Homelab & NetDiag fields across 2s fast-only WebSocket delta frames
    const afterDelta = applyWsFrame([homelabNode], fastFrame(1764616000, {
      day_rx: 200,
      day_tx: 200,
      ...traffic(1200, 1200, 600, 600),
      fast: {
        uptime: 1002,
        cpu: 19.5,
        mem_used: 600,
        net_rx: 4096,
        net_tx: 2048,
        disk_used: 8192, swap_used: 0,
        ...usage(14, 3, 52),
      },
    }))
    expect(afterDelta.nodes[0].metrics?.pve?.lxc_running).toBe(6)
    expect(afterDelta.nodes[0].metrics?.ups?.charge_pct).toBe(74)
    expect(afterDelta.nodes[0].metrics?.zfs?.[0].name).toBe("tank")
    expect(afterDelta.nodes[0].metrics?.ssh_failed).toBe(920)
  })

  it("detects custom domain status page slug from <meta name='rustprobe-status-slug'> at root", () => {
    const fakeDoc = {
      querySelector: (sel: string) =>
        sel.includes("rustprobe-status-slug") ? ({ getAttribute: () => "prod-cloud" } as unknown as Element) : null,
    }
    expect(readStatusSlug("/", fakeDoc)).toBe("prod-cloud")
    expect(readStatusSlug("/s/custom-page", fakeDoc)).toBe("custom-page")
    expect(readStatusSlug("/node/1", fakeDoc)).toBeNull()
  })

  it("normalizes all 7 visual skins including lumina and falls back to rustprobe for unknown values", () => {
    for (const skin of ["rustprobe", "crystal", "cyber", "terminal", "bento", "obsidian", "lumina"] as const) {
      expect(normalizeConfig({ skin }).skin).toBe(skin)
    }
    expect(normalizeConfig({ skin: "nonexistent" }).skin).toBe("rustprobe")
    expect(normalizeConfig({ skin: "retired" })).toMatchObject({ layout: "bento", palette: "p1" })
    expect(normalizeConfig({ skin: "retired", layout: "s317" }).layout).toBe("s317")
    expect(normalizeConfig({}).layout).toBe(DEFAULT_CONFIG.layout)
    expect(normalizeConfig({}).skin).toBe("rustprobe")
  })
})

describe("v5.2.0 live FX, annual/daily billing, traffic reset countdown & chart stat math", () => {
  it("computes trafficResetCountdown accurately across month boundaries and leap years", () => {
    expect(trafficResetCountdown(null)).toBeNull()
    expect(trafficResetCountdown(0)).toBeNull()
    expect(trafficResetCountdown(32)).toBeNull()

    // Same day -> 0
    expect(trafficResetCountdown(15, new Date(2026, 4, 15))).toBe(0)
    // Later in the same month -> 5 days
    expect(trafficResetCountdown(20, new Date(2026, 4, 15))).toBe(5)
    // Next month wrap (May has 31 days: May 25 -> June 10 = 16 days)
    expect(trafficResetCountdown(10, new Date(2026, 4, 25))).toBe(16)
    // Day 31 in February clamps to Feb 28 (non-leap 2026): Feb 20 -> Feb 28 = 8 days
    expect(trafficResetCountdown(31, new Date(2026, 1, 20))).toBe(8)
  })

  it("returns annual and daily costs on fleetBilling and applies live FX payloads", () => {
    const summary = twoSubscriptions()
    expect(summary.annual).toBeCloseTo(480, 2)
    expect(summary.daily).toBeCloseTo(480 / 365, 4)

    const beforeUsd = convertCurrency(1, "USD", "CNY")
    // Test USD-based live FX response (exact shape of GET /api/rates)
    applyRatesPayload({
      base: "USD",
      rates: { USD: 1, CNY: 7.35, EUR: 0.92, HKD: 7.8, JPY: 150, GBP: 0.78 },
      updated_at: 1_765_000_000,
      source: "live",
    })
    expect(convertCurrency(10, "USD", "CNY")).toBeCloseTo(73.5, 2)
    expect(convertCurrency(1, "EUR", "CNY")).toBeCloseTo(7.35 / 0.92, 2)
    expect(getRatesMeta().source).toBe("live")
    expect(getRatesMeta().updatedAt).toBe(1_765_000_000_000)

    // Restore original fallback USD rate so other tests remain deterministic
    applyRatesPayload({ rates: { CNY: 1, USD: beforeUsd, EUR: 7.86 }, updated_at: 0, source: "fallback" })

    // Verify normalizeFocusProbes supports both single-object per node (hub format) and array format
    const singleMap = normalizeFocusProbes({
      probes: {
        "7": {
          source: "ping",
          task_id: 1,
          name: "OpenAI 响应",
          kind: "http",
          chain: "HK -> US", interval: 60,
          latest_ms: 120,
          fail_rate: 0,
          bars: [{ ts: 1765000000, ms: 120, ok: true }],
        },
      },
    })
    expect(singleMap["7"]).toHaveLength(1)
    expect(singleMap["7"][0].name).toBe("OpenAI 响应")
  })

  it("computes P99, RFC jitter, loss rate, inferred interval, and normalized zoom ranges", () => {
    expect(percentile([], 0.99)).toBeNull()
    expect(percentile([42], 0.99)).toBe(42)
    const vals = Array.from({ length: 100 }, (_, i) => i + 1)
    expect(percentile(vals, 0.99)).toBe(99)
    expect(percentile(vals, 0.5)).toBe(50)

    const baseMs = 1_765_000_000_000
    const pts = [
      { ts: baseMs, raw: 100, loss: 0 },
      { ts: baseMs + 60_000, raw: 120, loss: 0 },
      { ts: baseMs + 120_000, raw: null, loss: 100 },
      { ts: baseMs + 180_000, raw: 110, loss: 0 },
    ]
    expect(inferIntervalSec(pts)).toBe(60)
    expect(inferIntervalSec([{ ts: 1_765_000_000 }, { ts: 1_765_000_030 }])).toBe(30)
    const st = computeSeriesStats(pts)
    expect(st.count).toBe(4)
    expect(st.latest).toBe(110)
    expect(st.avg).toBeCloseTo(110, 2)
    expect(st.min).toBe(100)
    expect(st.max).toBe(120)
    expect(st.p99).toBe(120)
    expect(st.jitter).toBeCloseTo((20 + 10) / 2, 2)
    expect(st.loss).toBeCloseTo(25, 2)
    expect(st.interval).toBe(60)

    expect(clampZoomRange(500, 200, 100, 1000)).toEqual([200, 500])
    expect(clampZoomRange(50, 1500, 100, 1000)).toEqual([100, 1000])
    expect(clampZoomRange(300, 300, 100, 1000)).toBeNull()
  })
})

describe("5x6 layout & palette engine, placeholder probe, customizable hover & safe custom_css", () => {
  it("normalizes all 5 layouts x 6 palettes (30 non-repetitive combinations) and rejects invalid values", () => {
    const layouts: LegacyLayoutId[] = ["bento", "terminal", "glass", "editorial", "quitaview"]
    const palettes: PaletteId[] = ["p1", "p2", "p3", "p4", "p5", "p6"]

    expect(LAYOUTS.map((l) => l.id)).toEqual(layouts)

    const allPaletteNames = new Set<string>()
    for (const layout of layouts) {
      const list = PALETTES_BY_LAYOUT[layout]
      expect(list).toHaveLength(6)
      for (const palette of palettes) {
        const meta = list.find((p) => p.id === palette)
        expect(meta).toBeDefined()
        expect(meta!.swatch).toHaveLength(3)
        allPaletteNames.add(meta!.name)

        const cfg = normalizeConfig({ layout, palette })
        expect(cfg.layout).toBe(layout)
        expect(cfg.palette).toBe(palette)
      }
    }
    // All 30 palette names across 5 layouts are distinct and non-repetitive
    expect(allPaletteNames.size).toBe(30)

    const fallback = normalizeConfig({ layout: "unknown", palette: "p99" })
    expect(fallback.layout).toBe("s317")
    expect(fallback.palette).toBe("p1")
  })

  it("migrates all 7 legacy skins gracefully when explicit layout is absent, and honors explicit layout override", () => {
    const cases: [SkinId, LayoutId, PaletteId][] = [
      ["rustprobe", "bento", "p1"],
      ["crystal", "glass", "p1"],
      ["cyber", "terminal", "p3"],
      ["terminal", "terminal", "p1"],
      ["bento", "bento", "p2"],
      ["obsidian", "bento", "p4"],
      ["lumina", "glass", "p2"],
    ]
    for (const [skin, expectedLayout, expectedPalette] of cases) {
      expect(LEGACY_SKIN_MAP[skin]).toEqual({ layout: expectedLayout, palette: expectedPalette })
      const cfg = normalizeConfig({ skin })
      expect(cfg.layout).toBe(expectedLayout)
      expect(cfg.palette).toBe(expectedPalette)
      expect(cfg.skin).toBe(skin)
    }

    // Explicit layout + palette takes precedence over legacy skin
    const overridden = normalizeConfig({ skin: "crystal", layout: "editorial", palette: "p2" })
    expect(overridden.layout).toBe("editorial")
    expect(overridden.palette).toBe("p2")
  })

  it("normalizes placeholder probe strip settings and validates color options", () => {
    const def = normalizeConfig({})
    expect(def.probe_placeholder_enabled).toBe(true)
    expect(def.probe_placeholder_title).toBe("OpenAI 响应")
    expect(def.probe_placeholder_label).toBe("关闭")
    expect(def.probe_placeholder_color).toBe("red")

    const validColors: PlaceholderColor[] = ["red", "green", "amber", "blue", "cyan", "violet", "muted"]
    for (const color of validColors) {
      expect(normalizeConfig({ probe_placeholder_color: color }).probe_placeholder_color).toBe(color)
    }

    const custom = normalizeConfig({
      probe_placeholder_enabled: false,
      probe_placeholder_title: "  自定义探测  ",
      probe_placeholder_label: "  待启用  ",
      probe_placeholder_color: "cyan",
    })
    expect(custom.probe_placeholder_enabled).toBe(false)
    expect(custom.probe_placeholder_title).toBe("自定义探测")
    expect(custom.probe_placeholder_label).toBe("待启用")
    expect(custom.probe_placeholder_color).toBe("cyan")

    const bad = normalizeConfig({
      probe_placeholder_title: "   ",
      probe_placeholder_label: "",
      probe_placeholder_color: "neon-pink",
    })
    expect(bad.probe_placeholder_title).toBe("OpenAI 响应")
    expect(bad.probe_placeholder_label).toBe("关闭")
    expect(bad.probe_placeholder_color).toBe("red")
  })

  it("normalizes all 11 hover panorama toggles and computes hasAnyHoverSection accurately", () => {
    const def = normalizeConfig({})
    expect(def.hover_enabled).toBe(true)
    expect(def.hover_show_latency).toBe(true)
    expect(def.hover_show_routes).toBe(true)
    expect(def.hover_show_unlocks).toBe(true)
    expect(def.hover_show_resources).toBe(false)
    expect(def.hover_show_hardware).toBe(false)
    expect(def.hover_show_traffic).toBe(false)
    expect(def.hover_show_containers).toBe(false)
    expect(def.hover_show_alerts).toBe(false)
    expect(def.hover_show_billing).toBe(false)
    expect(def.hover_show_tags).toBe(false)
    expect(hasAnyHoverSection(def)).toBe(true)

    const allOn = normalizeConfig({
      hover_enabled: true,
      hover_show_latency: true,
      hover_show_routes: true,
      hover_show_unlocks: true,
      hover_show_resources: true,
      hover_show_hardware: true,
      hover_show_traffic: true,
      hover_show_containers: true,
      hover_show_alerts: true,
      hover_show_billing: true,
      hover_show_tags: true,
    })
    expect(allOn.hover_show_resources).toBe(true)
    expect(allOn.hover_show_hardware).toBe(true)
    expect(allOn.hover_show_traffic).toBe(true)
    expect(allOn.hover_show_containers).toBe(true)
    expect(allOn.hover_show_alerts).toBe(true)
    expect(allOn.hover_show_billing).toBe(true)
    expect(allOn.hover_show_tags).toBe(true)
    expect(hasAnyHoverSection(allOn)).toBe(true)

    // Master toggle off -> disabled even when sections are on
    expect(hasAnyHoverSection({ ...allOn, hover_enabled: false })).toBe(false)

    // Master toggle on, but all 10 section toggles off -> disabled
    const allSectionsOff = normalizeConfig({
      hover_enabled: true,
      hover_show_latency: false,
      hover_show_routes: false,
      hover_show_unlocks: false,
    })
    expect(hasAnyHoverSection(allSectionsOff)).toBe(false)
  })

  it("sanitizes custom_css strictly against tag breakout, @import, javascript:, expression, -moz-binding & behavior", () => {
    // Preserves legitimate CSS rules & safe HTTPS / relative url() values
    const safe = [
      '.surface { border-radius: 14px; }',
      'body { --brand: oklch(0.6 0.2 250); background: url("https://cdn.example.com/bg.webp"); }',
      '.hero { background-image: url("/assets/bg.png"); }',
    ].join("\n")
    expect(sanitizeCustomCss(safe)).toBe(safe)

    // Strips dangerous payloads including CSS-escaped at-rules, deep nested </style>, & disallowed url() schemes
    const malicious = [
      "@import url('https://evil.example/a.css');",
      "@IMPORT 'http://evil.example/b.css'",
      '@\\69mport url("https://evil.tld/a.css");',
      '@i\\mport "https://evil.tld/a.css";',
      '@\\63harset "UTF-7";',
      "body { background: url(javascript:alert(1)); }",
      ".a { background: url(http://evil.tld/x.png); }",
      ".b { background: url(data:image/svg+xml,<svg/onload=alert(1)>); }",
      ".c { background: url(//evil.tld/proto-relative.png); }",
      ".x { width: expression(alert(1)); }",
      ".y { -moz-binding: url('http://evil/xbl.xml#xss'); }",
      ".z { behavior: url(xss.htc); }",
      "</style><script>alert(1)</script><style>",
      "</st</st</st</st</style>yle>yle>yle>yle>",
      ".ok { opacity: 0.95; }",
    ].join("\n")

    const cleaned = sanitizeCustomCss(malicious)
    expect(cleaned).not.toContain("<")
    expect(cleaned.toLowerCase()).not.toContain("@import")
    expect(cleaned.toLowerCase()).not.toContain("@\\69mport")
    expect(cleaned.toLowerCase()).not.toContain("@i\\mport")
    expect(cleaned.toLowerCase()).not.toContain("evil.tld")
    expect(cleaned.toLowerCase()).not.toContain("http://")
    expect(cleaned.toLowerCase()).not.toContain("data:")
    expect(cleaned.toLowerCase()).not.toContain("</style")
    expect(cleaned.toLowerCase()).not.toContain("javascript:")
    expect(cleaned.toLowerCase()).not.toContain("expression(")
    expect(cleaned.toLowerCase()).not.toContain("-moz-binding")
    expect(cleaned.toLowerCase()).not.toContain("behavior:")
    expect(cleaned).toContain(".ok { opacity: 0.95; }")

    // Enforces 16,384-character cap
    const huge = "a".repeat(MAX_CUSTOM_CSS_LEN + 2000)
    expect(sanitizeCustomCss(huge).length).toBe(MAX_CUSTOM_CSS_LEN)
    expect(normalizeConfig({ custom_css: malicious }).custom_css).toBe(cleaned)
  })

  it("normalizes show_sla toggle, 6 sla_style presets, push_strip_bars & sla_strip_bars with clamping", () => {
    const def = normalizeConfig({})
    expect(def.show_sla).toBe(true)
    expect(def.sla_style).toBe("probe_match")
    expect(def.push_strip_bars).toBe(24)
    expect(def.sla_strip_bars).toBe(30)

    const styles = ["probe_match", "classic", "pill_bar", "dots", "heatmap", "badge_only"] as const
    for (const s of styles) {
      const cfg = normalizeConfig({ show_sla: false, sla_style: s, push_strip_bars: 48, sla_strip_bars: 60 })
      expect(cfg.show_sla).toBe(false)
      expect(cfg.sla_style).toBe(s)
      expect(cfg.push_strip_bars).toBe(48)
      expect(cfg.sla_strip_bars).toBe(60)
    }

    const clampedLow = normalizeConfig({ push_strip_bars: 2, sla_strip_bars: 1 })
    expect(clampedLow.push_strip_bars).toBe(12)
    expect(clampedLow.sla_strip_bars).toBe(7)

    const clampedHigh = normalizeConfig({ push_strip_bars: 999, sla_strip_bars: 999 })
    expect(clampedHigh.push_strip_bars).toBe(60)
    expect(clampedHigh.sla_strip_bars).toBe(60)

    const bad = normalizeConfig({ show_sla: "yes", sla_style: "rainbow", push_strip_bars: "abc", sla_strip_bars: null })
    expect(bad.show_sla).toBe(true)
    expect(bad.sla_style).toBe("probe_match")
    expect(bad.push_strip_bars).toBe(24)
    expect(bad.sla_strip_bars).toBe(30)
  })

  it("selectTopStripChecks hides card-only checks and deduplicates whichever standby exit is active", () => {
    const mk = (id: number, name: string, group_name: string, node_id: number | null = null) => ({
      id, name, group_name, node_id,
      chain: "",
      interval_secs: 60,
      grace_secs: 60,
      alert_after: 3,
      last_push_at: 1_700_000_000,
      last_status: "ok",
      last_ping_ms: 80,
      last_msg: "OK",
      down_since: 0,
      fail_streak: 0,
      stale: false,
      fail_rate_1h: 0,
      avg_ms_1h: 80,
      p99_ms_1h: 90,
      samples: [],
    })

    const base = [
      mk(1, "家庭→当前出口(DMIT-MALIBU)", "active"),
      mk(2, "家庭→OpenAI", ""),
      mk(3, "家庭→PO0-HK出口", "exit:PO0-HK"),
      mk(4, "家庭→PO0-JP出口", "exit:KFC-JP"),
      mk(5, "家庭→PO0-US出口", "exit:PO0-US"),
      mk(6, "家庭→DMIT-MALIBU→AetherCloud出口", "exit:DMIT-MALIBU", 1),
      mk(7, "家庭→PO0-SH入口", "card", 11),
      mk(8, "PO0SH→PO0HK出口", "card", 12),
      mk(9, "PO0SH→KFC-JP出口", "card", 13),
    ]

    // Active = DMIT-MALIBU -> #6 hidden from top bar, #7/#8/#9 hidden (card-only) => exactly 5 pills
    expect(selectTopStripChecks(base).map((m) => m.id)).toEqual([1, 2, 3, 4, 5])

    // Active switches to PO0-HK -> #3 hidden, #6 appears in slot 5 => still exactly 5 pills
    const hkActive = [{ ...base[0], name: "家庭→当前出口(PO0-HK)" }, ...base.slice(1)]
    expect(selectTopStripChecks(hkActive).map((m) => m.id)).toEqual([1, 2, 4, 5, 6])

    // Active switches to KFC-JP -> #4 hidden, #3 & #6 appear => still exactly 5 pills
    const jpActive = [{ ...base[0], name: "家庭→当前出口(KFC-JP)" }, ...base.slice(1)]
    expect(selectTopStripChecks(jpActive).map((m) => m.id)).toEqual([1, 2, 3, 5, 6])
  })

  it("organizes theme.json into 4 exact titled navigation sections", () => {
    const titles = themeManifest.config
      .filter((entry): entry is { type: string; label: string } => entry.type === "title")
      .map((entry) => entry.label)
    expect(titles).toEqual(["布局主题与配色", "探测微条与假卡片", "悬浮浮窗内容", "背景与自定义样式"])
  })

  it("registers all 19 curated Studio Skins cleanly in config and theme.json without # numbers and with s317 as default", () => {
    expect(DEFAULT_CONFIG.layout).toBe("s317")
    expect(STUDIO_SKINS).toHaveLength(19)
    expect(STUDIO_SKINS.map((s) => s.id)).toEqual([
      "s317",
      "s06",
      "s43",
      "s256",
      "s684",
      "s788",
      "s29",
      "s94",
      "s356",
      "s374",
      "s396",
      "s495",
      "s516",
      "s537",
      "s701",
      "s702",
      "s703",
      "s704",
      "s705",
    ])

    const layoutField = themeManifest.config.find((entry) => "key" in entry && entry.key === "layout")
    expect(layoutField).toBeDefined()
    const options =
      layoutField && "options" in layoutField && Array.isArray(layoutField.options) ? layoutField.options : []
    expect(options).toHaveLength(19)
    const optionValues = new Set(options.map((o) => o.value))

    for (const skin of STUDIO_SKINS) {
      expect(isStudioSkin(skin.id)).toBe(true)
      expect(getStudioSkin(skin.id)).toBe(skin)
      expect(optionValues.has(skin.id)).toBe(true)
      expect(normalizeConfig({ layout: skin.id }).layout).toBe(skin.id)
      expect(skin.num.includes("#")).toBe(false)
      expect(skin.name.includes("#")).toBe(false)
      expect(skin.shortName.includes("#")).toBe(false)
    }
    expect(isStudioSkin("s52")).toBe(false)
    expect(isStudioSkin("s1010")).toBe(false)
    expect(isStudioSkin("s1083")).toBe(false)
    expect(normalizeConfig({ layout: "s1010" }).layout).toBe("s317")
    expect(isStudioSkin("bento")).toBe(false)
    expect(getStudioSkin("bento")).toBeNull()
  })
})

describe("hover intent popover layout & directional bridge", () => {
  it("places HoverPanorama directly below top-row cards with card-scoped bridge X span", () => {
    const card = { top: 120, bottom: 380, left: 24, right: 420, width: 396, height: 260 }
    const layout = computeHoverPopoverLayout(card, 250, 1280, 900, true)
    expect(layout.placement).toBe("below")
    expect(layout.top).toBe(388)
    expect(layout.left).toBe(16)
    expect(layout.bridgeLeft).toBe(8)
    expect(layout.bridgeWidth).toBe(396)
    // Bridge never extends onto sibling column 2 (x >= 434)
    expect(layout.left + layout.bridgeLeft + layout.bridgeWidth).toBe(420)
  })

  it("places HoverPanorama directly above bottom-row cards", () => {
    const card = { top: 520, bottom: 780, left: 440, right: 836, width: 396, height: 260 }
    const layout = computeHoverPopoverLayout(card, 640, 1280, 820, true)
    expect(layout.placement).toBe("above")
    expect(layout.bottom).toBe(308)
    expect(layout.maxHeight).toBeGreaterThanOrEqual(400)
  })

  it("anchors relative to cursorY on tight screens so popup never mounts on top of cursor", () => {
    const card = { top: 240, bottom: 540, left: 440, right: 836, width: 396, height: 300 }
    const layout = computeHoverPopoverLayout(card, 320, 1280, 800, true)
    expect(layout.placement).toBe("below")
    expect(layout.top!).toBeGreaterThan(320)
    expect(layout.maxHeight).toBeGreaterThanOrEqual(340)
  })

  it("grants directional bridge ONLY when exiting toward popover and closes immediately sideways/away", () => {
    const card = { top: 120, bottom: 380, left: 24, right: 420, width: 396, height: 260 }
    const pop = { top: 388, bottom: 780, left: 16, right: 936 }
    // Moving straight down across bottom edge toward popover -> bridge allowed
    expect(isHeadingTowardPopover(card, pop, "below", 220, 382)).toBe(true)
    // Moving up away from popover -> instant close
    expect(isHeadingTowardPopover(card, pop, "below", 220, 118)).toBe(false)
    // Moving sideways onto Card 2 (even near popover top Y on tight viewports) -> instant close!
    expect(isHeadingTowardPopover(card, pop, "below", 435, 382)).toBe(false)
    // Moving outside horizontal bounds -> instant close
    expect(isHeadingTowardPopover(card, pop, "below", 980, 382)).toBe(false)
  })
})

describe("OpenAI latency & 30d SLA gradient telemetry bars", () => {
  it("keeps a single hourly failure visible and distinguishes an idle hour from a successful one", () => {
    expect([null, 0, 100 / 3601, 50, 100 - 100 / 3601, 100].map(cardFailureLabel))
      .toEqual(["—", "0.0%", "<0.1%", "50.0%", ">99.9%", "100.0%"])
  })

  it("distinguishes a pinned probe awaiting its first report from failure and zero latency", () => {
    const blank = { latest_ms: null, fail_rate: 0, bars: [] }
    expect(focusReading(blank, true, false)).toMatchObject({ text: "No data", rate: null, tone: "warn" })
    const bars = [{ ms: null, ok: false, ts: 1 }]
    expect(focusReading({ ...blank, fail_rate: 100, bars }, false, false)).toMatchObject({ text: "超时", rate: 100, tone: "fail" })
    expect(focusReading({ latest_ms: 0, fail_rate: 0, bars: [{ ms: 0, ok: true, ts: 1 }] }, true, false))
      .toMatchObject({ text: "0 ms", rate: 0, tone: "ok" })
  })

  it("does not present stale, failed or unknown push checks as a fresh latency", () => {
    const push = { last_ping_ms: 48, last_push_at: 12, last_status: "ok", stale: false }
    expect(pushReading({ ...push, stale: true }, true, false).text).toBe("Stale")
    expect(pushReading({ ...push, last_status: "fail" }, false, false).text).toBe("异常")
    expect(pushReading({ ...push, last_status: "unknown" }, false, true).tone).toBe("warn")
    expect(pushReading({ ...push, last_ping_ms: -1 }, true, false).text).toBe("OK")
    expect(pushReading({ ...push, last_ping_ms: 0 }, true, false).text).toBe("0 ms")
  })

  it("keeps failed timings out of successful latency scales and preserves a measured zero", () => {
    const clean = [0, 24, 75].map(ms => ({ ms, ok: true }))
    for (const mode of ["local", "absolute"] as const) {
      const samples = normalizeLatencySamples([...clean, { ms: 5000, ok: false }], 4, "en", mode)
      expect(samples.slice(0, 3)).toEqual(normalizeLatencySamples(clean, 3, "en", mode))
      expect(samples[0].tip).toBe("0 ms")
      expect(samples[3].tip).toBe("Failed")
    }
    expect(normalizeLatencySamples(clean, 3, "en", "local")[0].pct).toBe(20)
    expect(latencyGradientFor(0, true, "a", "b")).toEqual(latencyGradientFor(1, true, "a", "b"))
  })

  it("ignores invalid latencies without corrupting neighboring bars or fabricating timeouts", () => {
    for (const mode of ["local", "absolute"] as const) {
      const rows = [12, -1, NaN, Infinity, null, 23].map(ms => ({ ms, ok: true }))
      const bars = normalizeLatencySamples([...rows, { ms: null, ok: false }], 7, "en", mode)
      expect(bars.map(b => b.tip)).toEqual(["12 ms", ...Array(4).fill("No data"), "23 ms", "Timeout"])
      expect(bars.every(b => Number.isFinite(b.pct))).toBe(true)
    }
  })

  it("does not turn impossible uptime readings into fully online days", () => {
    expect(buildSlaSamples([100.1, 200, 255, 100, 0], 5, 100).map(b => b.sla)).toEqual([-1, -1, -1, 100, 0])
  })

  it("scales latency bar height and gradient tier across 50ms / 200ms / 320ms / 500ms", () => {
    const samples = [55, 200, 340, 500]
    const heights = samples.map(ms => normalizeLatencySamples([{ ms, ok: true }], 1)[0].pct)
    for (let i = 1; i < heights.length; i++) {
      expect(heights[i - 1], `latency at ${samples[i]}ms`).toBeLessThan(heights[i])
    }
    const [cLow, cMid, cHigh, cSevere] = samples.map(ms => latencyGradientFor(ms, true, "2,132,199", "16,185,129"))
    expect(cLow.topRgb).not.toBe(cMid.topRgb)
    expect(cMid.topRgb).toBe("2,132,199")
    expect(cHigh.topRgb).toBe("245,158,11")
    expect(cSevere.topRgb).toBe("239,68,68")
  })

  it("distinguishes 100% online gradient days from partial (<99.9%) and offline (0%) days", () => {
    const samples = buildSlaSamples([100, 98.2, 82, 0], 4, 100)
    expect(samples[0].pct).toBe(100)
    expect(samples[1].pct).toBeLessThan(85)
    expect(samples[2].pct).toBeLessThan(samples[1].pct)
    expect(samples[3].pct).toBe(30)

    const fullStyle = slaBarStyle(100, "2,132,199", "16,185,129")
    const partialStyle = slaBarStyle(98.2, "2,132,199", "16,185,129")
    const degradedStyle = slaBarStyle(82, "2,132,199", "16,185,129")
    const downStyle = slaBarStyle(0, "2,132,199", "16,185,129")
    expect(fullStyle.ghostBg).toBeNull()
    expect(partialStyle.ghostBg).not.toBeNull()
    expect(partialStyle.topRgb).toBe("245,158,11")
    expect(degradedStyle.topRgb).toBe("249,115,22")
    expect(downStyle.topRgb).toBe("248,113,113")
  })

  it("treats 255 sentinel and null fallback SLA as neutral no-data instead of 100% online", () => {
    const withSentinel = buildSlaSamples([255, 100, 0], 3, null)
    expect(withSentinel[0].sla).toBe(-1)
    expect(withSentinel[0].tip).toBe("暂无数据")
    expect(withSentinel[0].pct).toBe(18)
    expect(withSentinel[1].pct).toBe(100)
    expect(withSentinel[2].pct).toBe(30)

    const emptyNull = buildSlaSamples(undefined, 2, null)
    expect(emptyNull.every((s) => s.sla === -1 && s.tip === "暂无数据")).toBe(true)

    const noDataStyle = slaBarStyle(-1, "2,132,199", "16,185,129")
    expect(noDataStyle.topRgb).toBe("148,163,184")
    expect(noDataStyle.ghostBg).not.toBeNull()
  })

  it("neutralizes CSV formula prefixes without altering normal cells", () => {
    expect(escapeCsvCell("=cmd|' /C calc'!A0")).toBe(`"'=cmd|' /C calc'!A0"`)
    expect(escapeCsvCell("+SUM(A1:A2)")).toBe(`"'+SUM(A1:A2)"`)
    expect(escapeCsvCell("-1+1")).toBe(`"'-1+1"`)
    expect(escapeCsvCell("@HYPERLINK(\"http://x\")")).toBe(`"'@HYPERLINK(""http://x"")"`)
    expect(escapeCsvCell("HK-Prod-01")).toBe(`"HK-Prod-01"`)
    expect(escapeCsvCell("—")).toBe(`"—"`)
  })
})

describe("Native vs Non-Native IP & DNS cross-region unlock classification", () => {
  it("classifies matching WHOIS/Geo as Native IP, mismatched as Non-Native IP, and CN as 国内 IP", () => {
    const nat = ipNativeStatus({ country: "US", ip_rir_country: "US" })
    expect(nat?.kind).toBe("native")
    expect(nat?.label).toBe("原生 IP · US")

    const bcast = ipNativeStatus({ country: "HK", ip_rir_country: "CN" })
    expect(bcast?.kind).toBe("non_native")
    expect(bcast?.label).toBe("非原生 IP · 注册 CN")

    const domestic = ipNativeStatus({ country: "CN", ip_rir_country: "SG" })
    expect(domestic?.kind).toBe("domestic")
    expect(domestic?.shortLabel).toBe("国内 IP")
    expect(domestic?.label).toBe("国内 IP · CN")

    expect(ipNativeStatus({ country: "JP", ip_rir_country: "" })).toBeNull()
  })

  it("detects cross-region DNS unlocks while ignoring Bilibili HKTW", () => {
    const destinations = [
      { service: "ChatGPT", status: "ok", region: "TW" },
      { service: "Bilibili 港澳台", status: "ok", region: "HKTW" },
    ]
    const hk = { country: "HK" }
    expect(isCrossRegionUnlock(hk, destinations[0])).toBe(true)
    expect(isCrossRegionUnlock(hk, destinations[1])).toBe(false)
    const groups = [
      { country: "HK", cross: true, services: [["YouTube", "HK"], ["Netflix", "SG"]] },
      { country: "JP", cross: false, services: [["Netflix", "JP"], ["ChatGPT", "JP"]] },
    ]
    for (const { country, cross, services } of groups) {
      const unlocks = services.map(([service, region]) => ({ service, region, status: "ok" }))
      expect(hasDnsCrossRegionUnlock({ country }, unlocks)).toBe(cross)
    }
  })
})

describe("latency matrix row average & sorting", () => {
  const cellMap = new Map([
    [
      1,
      {
        "10": { latest: 80, avg: 82, loss: 0, jitter: 4 },
        "20": { latest: 40, avg: 41, loss: 2, jitter: 2 },
      },
    ],
    [
      2,
      {
        "10": { latest: 25, avg: 26, loss: 0, jitter: 1 },
        "20": { latest: 155, avg: 160, loss: 0, jitter: 8 },
      },
    ],
    [
      3,
      {
        "10": { latest: -1, avg: null, loss: 100, jitter: null },
        "20": { latest: 30, avg: 30, loss: 0, jitter: 1 },
      },
    ],
  ])
  const nodes = [{ id: 1 }, { id: 2 }, { id: 3 }]

  it("computes valid row average and mean loss across visible tasks", () => {
    const avg1 = computeRowAverage(cellMap.get(1), [10, 20])
    expect(avg1).toEqual({ avg: 60, loss: 1, validCount: 2, totalCount: 2 })
    const avg3 = computeRowAverage(cellMap.get(3), [10, 20])
    expect(avg3).toEqual({ avg: 30, loss: 50, validCount: 1, totalCount: 2 })
    expect(computeRowAverage(undefined, [10, 20])).toBeNull()
  })

  it("sorts nodes asc/desc by task column and avg column with timeouts ordered properly", () => {
    // Task 10 asc: node 2 (25ms), node 1 (80ms), node 3 (timeout sinks to bottom)
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], 10, "asc").map((n) => n.id)).toEqual([2, 1, 3])
    // Task 10 desc: timeout rises to top, then highest latency
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], 10, "desc").map((n) => n.id)).toEqual([3, 1, 2])
    // Avg asc: fully reachable nodes (1: 60ms, 2: 90ms) rank ahead of partially timed-out node 3
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], "avg", "asc").map((n) => n.id)).toEqual([1, 2, 3])
    // Avg desc: partially timed-out node 3 rises first, then slower avg
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], "avg", "desc").map((n) => n.id)).toEqual([3, 2, 1])
    // Default keeps original order
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], "default", "asc").map((n) => n.id)).toEqual([1, 2, 3])
  })

  it("keeps latest row readings distinct from rolling health and preserves missing-row order", () => {
    const fresh = { latest: 12, avg: 101, loss: 0 }
    const rows = new Map([[2, { "10": fresh }], [1, { "10": { ...fresh, loss: 100 } }]])
    expect(computeRowAverage(rows.get(2), [10])?.avg).toBe(12)
    expect(computeNodeHealth(rows.get(2), [10])?.avgMs).toBe(101)
    const fleet = [{ id: 3 }, { id: 2 }, { id: 1 }]
    expect(sortMatrixNodes(fleet, rows, [10], "health", "desc").map((n) => n.id)).toEqual([2, 1, 3])
    expect(sortMatrixNodes(fleet, rows, [10], 10, "desc").map((n) => n.id)).toEqual([3, 1, 2])
  })

  it("classifies matrix tasks into carrier/AI categories accurately", () => {
    expect(classifyMatrixTask({ name: "广西电信", kind: "tcp" })).toBe("ct")
    expect(classifyMatrixTask({ name: "CN2 GIA Probe", kind: "icmp" })).toBe("ct")
    expect(classifyMatrixTask({ name: "陕西联通", kind: "tcp" })).toBe("cu")
    expect(classifyMatrixTask({ name: "AS9929 Backhaul", kind: "tcp" })).toBe("cu")
    expect(classifyMatrixTask({ name: "广东移动", kind: "tcp" })).toBe("cm")
    expect(classifyMatrixTask({ name: "CMIN2 Edge", kind: "tcp" })).toBe("cm")
    expect(classifyMatrixTask({ name: "OpenAI API", kind: "http" })).toBe("ai")
    expect(classifyMatrixTask({ name: "Custom DNS", kind: "tcp" })).toBe("other")
  })

  it("computes deterministic 0-100 node health scores, degradation top 3, and health sorting", () => {
    const h1 = computeNodeHealth(cellMap.get(1), [10, 20])!
    const h2 = computeNodeHealth(cellMap.get(2), [10, 20])!
    const h3 = computeNodeHealth(cellMap.get(3), [10, 20])!
    expect(h1.score).toBeGreaterThan(h2.score)
    expect(h2.score).toBeGreaterThan(h3.score)
    expect(h3.score).toBeLessThan(50)
    expect(computeNodeHealth({ "10": { latest: -1, avg: null, loss: 100, jitter: null } }, [10])?.score).toBe(0)

    expect(sortMatrixNodes(nodes, cellMap, [10, 20], "health", "desc").map((n) => n.id)).toEqual([1, 2, 3])
    expect(sortMatrixNodes(nodes, cellMap, [10, 20], "health", "asc").map((n) => n.id)).toEqual([3, 2, 1])

    const namedNodes = [
      { id: 1, name: "HK" },
      { id: 2, name: "US" },
      { id: 3, name: "Broken" },
      { id: 4, name: "Jittery" },
    ]
    const extMap = new Map(cellMap)
    extMap.set(4, {
      "10": { latest: 90, avg: 95, loss: 0, jitter: 28 },
      "20": { latest: 110, avg: 115, loss: 0, jitter: 16 },
    })
    const hl = computeDegradationHighlights(namedNodes, extMap, [10, 20])
    const h4 = computeNodeHealth(extMap.get(4), [10, 20])!
    expect(hl.fleetAvgScore).toBe(Math.round((h1.score + h2.score + h3.score + h4.score) / 4))
    expect(hl.topLoss[0].node.id).toBe(3)
    expect(hl.topJitter).toHaveLength(1)
    expect(hl.topJitter[0].node.id).toBe(4)
  })

  it("resolves country display names cleanly for common regions and fallbacks", () => {
    expect(countryDisplayName("hk")).toBe("香港")
    expect(countryDisplayName(" JP ")).toBe("日本")
    expect(countryDisplayName("US")).toBe("美国")
    expect(countryDisplayName("UK")).toBe("英国")
    expect(countryDisplayName("US", "en-US")).not.toBe("美国")
    expect(countryDisplayName("", "en-US")).toBe("Other")
    expect(countryDisplayName("")).toBe("未知地区")
    expect(countryDisplayName(undefined)).toBe("未知地区")
    // Non-finite values in matrix cells never poison health score with NaN
    const nanHealth = computeNodeHealth(
      { "10": { latest: Number.POSITIVE_INFINITY, avg: Number.NaN, loss: Number.NaN, jitter: Number.POSITIVE_INFINITY } },
      [10],
    )!
    expect(Number.isFinite(nanHealth.score)).toBe(true)
    expect(nanHealth.score).toBe(0)
  })
})
