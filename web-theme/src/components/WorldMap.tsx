import { Cluster, Row, Split, Stack, Toolbar } from "@/components/Layout"
import { useEffect, useId, useMemo, useRef, useState } from "preact/hooks"
import type { Node } from "@/lib/fleetClient"
import { CountryFlag, EdgeTelemetryPills, StatusBadge, WorkloadBadges } from "@/components/NodeSignals"
import { IconArrowDown, IconArrowUp, IconChevronRight, IconGlobe, IconShare, IconX } from "@/components/Glyphs"
import { compactRate, isInMaintenance, percent, rate } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

const W = 1000
const H = 480

/** Project `[lon, lat]` into `1000x480` cropped Robinson-like Equirectangular viewport (`lat: -60..82`). */
function proj(lon: number, lat: number): [number, number] {
  const x = ((lon + 180) / 360) * W
  const clampedLat = Math.max(-60, Math.min(82, lat))
  const y = ((82 - clampedLat) / 142) * H
  return [+x.toFixed(1), +y.toFixed(1)]
}

function polyPath(coords: [number, number][]): string {
  return (
    coords
      .map(([lon, lat], idx) => {
        const [x, y] = proj(lon, lat)
        return `${idx === 0 ? "M" : "L"}${x},${y}`
      })
      .join("") + "Z"
  )
}

/** Clean simplified continental & major island outlines in `[lon, lat]` pairs. */
const CONTINENT_POLYS: [number, number][][] = [
  // North & Central America
  [
    [-166, 68], [-162, 60], [-148, 60], [-136, 57], [-128, 50], [-124, 42], [-118, 33],
    [-110, 24], [-104, 19], [-92, 15], [-84, 10], [-78, 8], [-82, 14], [-88, 21],
    [-96, 19], [-97, 27], [-89, 30], [-82, 25], [-80, 31], [-75, 36], [-70, 42],
    [-60, 46], [-54, 48], [-62, 58], [-76, 62], [-86, 68], [-108, 72], [-136, 70], [-158, 71],
  ],
  // Greenland
  [
    [-52, 60], [-42, 60], [-22, 70], [-18, 78], [-38, 82], [-58, 78], [-54, 68],
  ],
  // South America
  [
    [-78, 9], [-72, 12], [-62, 10], [-50, 1], [-35, -6], [-38, -14], [-40, -22],
    [-48, -28], [-54, -34], [-64, -42], [-68, -54], [-74, -52], [-73, -40],
    [-71, -30], [-71, -18], [-77, -12], [-81, -4], [-78, 4],
  ],
  // Iceland
  [[-24, 64], [-14, 64], [-14, 66.5], [-23, 66]],
  // Great Britain & Ireland
  [[-6, 50], [1.5, 51], [0, 54], [-2, 58.5], [-6, 58], [-5, 53]],
  [[-10, 51.5], [-6, 52], [-6, 55], [-9.5, 54.5]],
  // Continental Europe & Eurasia
  [
    [-9, 37], [-9, 43], [-2, 43.5], [-4, 48], [3, 51], [8, 54], [8, 58], [5, 62],
    [14, 68], [28, 71], [44, 68], [62, 69], [85, 73], [115, 73], [145, 71], [172, 66],
    [162, 59], [156, 51], [142, 53], [136, 45], [130, 42], [128, 35], [124, 39],
    [121, 39], [122, 31], [118, 24], [110, 20], [108, 16], [109, 12], [104, 10],
    [103, 2], [100, 6], [98, 16], [91, 22], [86, 20], [80, 13], [77, 8], [72, 19],
    [67, 24], [58, 25], [55, 22], [44, 13], [41, 18], [35, 31], [36, 36], [27, 37],
    [26, 40], [23, 37], [19, 41], [14, 45], [17, 40], [15, 38], [12, 42], [8, 44],
    [3, 42], [0, 38], [-5, 36],
  ],
  // Africa
  [
    [-17, 15], [-13, 28], [-6, 35.5], [10, 37], [12, 33], [24, 32], [32, 31],
    [38, 20], [43, 12], [51, 12], [49, 4], [41, -3], [40, -14], [35, -24],
    [28, -33], [19, -34.5], [16, -26], [12, -16], [12, -6], [9, 4], [2, 6], [-8, 5], [-16, 11],
  ],
  // Madagascar
  [[44, -25], [47, -25], [50, -13], [47, -15]],
  // Japan
  [[130, 32], [135, 34], [140, 35.5], [141.5, 41], [145, 43.5], [141, 45], [139, 39], [133, 35]],
  // Taiwan
  [[120.2, 22.2], [121.8, 22.8], [121.9, 25.2], [120.4, 24.5]],
  // Philippines
  [[120, 14], [122, 18], [124, 13], [126, 7], [122, 7]],
  // Indonesia (Sumatra, Java, Borneo, Sulawesi)
  [[96, 5], [105, -5], [103, -6], [95, 3]],
  [[106, -6.5], [114, -7.8], [114, -8.6], [106, -7.4]],
  [[109, 1], [117, 6], [118, 1], [115, -3.5], [110, -3]],
  // Australia
  [
    [114, -22], [122, -17], [131, -12], [136, -13], [142, -11], [146, -18],
    [153, -27], [151, -35], [146, -39], [139, -36], [131, -32], [122, -34], [115, -34], [113, -26],
  ],
  // New Zealand
  [[172, -35], [178, -38], [174, -41.5], [168, -46], [166.5, -45], [171, -41]],
]

/** Coordinates `[lon, lat]` and Chinese display names for 75+ common VPS countries & regions. */
const COUNTRY_HUBS: Record<string, { name: string; lon: number; lat: number; region: string }> = {
  JP: { name: "日本", lon: 139.7, lat: 35.7, region: "亚太" },
  HK: { name: "中国香港", lon: 114.2, lat: 22.3, region: "亚太" },
  MO: { name: "中国澳门", lon: 113.5, lat: 22.2, region: "亚太" },
  TW: { name: "中国台湾", lon: 121.5, lat: 25.0, region: "亚太" },
  CN: { name: "中国内地", lon: 116.4, lat: 34.5, region: "亚太" },
  SG: { name: "新加坡", lon: 103.8, lat: 1.35, region: "亚太" },
  KR: { name: "韩国", lon: 127.0, lat: 37.5, region: "亚太" },
  IN: { name: "印度", lon: 77.2, lat: 22.0, region: "亚太" },
  MY: { name: "马来西亚", lon: 101.7, lat: 3.1, region: "亚太" },
  TH: { name: "泰国", lon: 100.5, lat: 13.7, region: "亚太" },
  VN: { name: "越南", lon: 106.7, lat: 14.0, region: "亚太" },
  ID: { name: "印度尼西亚", lon: 106.8, lat: -6.2, region: "亚太" },
  PH: { name: "菲律宾", lon: 121.0, lat: 14.6, region: "亚太" },
  AU: { name: "澳大利亚", lon: 151.2, lat: -33.8, region: "大洋洲" },
  NZ: { name: "新西兰", lon: 174.8, lat: -36.8, region: "大洋洲" },
  US: { name: "美国", lon: -98.5, lat: 37.8, region: "美洲" },
  CA: { name: "加拿大", lon: -96.0, lat: 51.0, region: "美洲" },
  MX: { name: "墨西哥", lon: -99.1, lat: 19.4, region: "美洲" },
  BR: { name: "巴西", lon: -46.6, lat: -23.5, region: "美洲" },
  AR: { name: "阿根廷", lon: -58.4, lat: -34.6, region: "美洲" },
  CL: { name: "智利", lon: -70.6, lat: -33.4, region: "美洲" },
  CO: { name: "哥伦比亚", lon: -74.1, lat: 4.7, region: "美洲" },
  DE: { name: "德国", lon: 8.7, lat: 50.1, region: "欧洲" },
  NL: { name: "荷兰", lon: 4.9, lat: 52.4, region: "欧洲" },
  GB: { name: "英国", lon: -0.1, lat: 51.5, region: "欧洲" },
  FR: { name: "法国", lon: 2.35, lat: 48.8, region: "欧洲" },
  CH: { name: "瑞士", lon: 8.5, lat: 47.4, region: "欧洲" },
  AT: { name: "奥地利", lon: 16.4, lat: 48.2, region: "欧洲" },
  IT: { name: "意大利", lon: 12.5, lat: 43.0, region: "欧洲" },
  ES: { name: "西班牙", lon: -3.7, lat: 40.4, region: "欧洲" },
  PT: { name: "葡萄牙", lon: -9.1, lat: 38.7, region: "欧洲" },
  SE: { name: "瑞典", lon: 18.1, lat: 59.3, region: "欧洲" },
  NO: { name: "挪威", lon: 10.7, lat: 59.9, region: "欧洲" },
  FI: { name: "芬兰", lon: 24.9, lat: 60.2, region: "欧洲" },
  DK: { name: "丹麦", lon: 12.6, lat: 55.7, region: "欧洲" },
  PL: { name: "波兰", lon: 21.0, lat: 52.2, region: "欧洲" },
  CZ: { name: "捷克", lon: 14.4, lat: 50.1, region: "欧洲" },
  RO: { name: "罗马尼亚", lon: 26.1, lat: 44.4, region: "欧洲" },
  BG: { name: "保加利亚", lon: 23.3, lat: 42.7, region: "欧洲" },
  HU: { name: "匈牙利", lon: 19.0, lat: 47.5, region: "欧洲" },
  IE: { name: "爱尔兰", lon: -6.3, lat: 53.3, region: "欧洲" },
  BE: { name: "比利时", lon: 4.35, lat: 50.8, region: "欧洲" },
  LU: { name: "卢森堡", lon: 6.1, lat: 49.6, region: "欧洲" },
  IS: { name: "冰岛", lon: -21.9, lat: 64.1, region: "欧洲" },
  UA: { name: "乌克兰", lon: 30.5, lat: 50.4, region: "欧洲" },
  RU: { name: "俄罗斯", lon: 37.6, lat: 55.7, region: "欧洲" },
  LT: { name: "立陶宛", lon: 25.3, lat: 54.7, region: "欧洲" },
  LV: { name: "拉脱维亚", lon: 24.1, lat: 56.9, region: "欧洲" },
  EE: { name: "爱沙尼亚", lon: 24.7, lat: 59.4, region: "欧洲" },
  TR: { name: "土耳其", lon: 29.0, lat: 41.0, region: "中东" },
  AE: { name: "阿联酋", lon: 55.3, lat: 25.2, region: "中东" },
  IL: { name: "以色列", lon: 34.8, lat: 32.1, region: "中东" },
  SA: { name: "沙特阿拉伯", lon: 46.7, lat: 24.7, region: "中东" },
  ZA: { name: "南非", lon: 28.0, lat: -26.2, region: "非洲" },
  EG: { name: "埃及", lon: 31.2, lat: 30.0, region: "非洲" },
  NG: { name: "尼日利亚", lon: 3.4, lat: 6.5, region: "非洲" },
  KE: { name: "肯尼亚", lon: 36.8, lat: -1.3, region: "非洲" },
}

const PREBUILT_CONTINENTS = CONTINENT_POLYS.map(polyPath)

type CountryCluster = {
  code: string
  name: string
  region: string
  x: number
  y: number
  nodes: Node[]
  online: number
  maint: number
  offline: number
  rx: number
  tx: number
}

export function WorldMap({
  nodes,
  onOpen,
  onShare,
  onWarmDetail,
}: {
  nodes: Node[]
  onOpen: (id: number) => void
  onShare: (node: Node) => void
  onWarmDetail: () => void
}) {
  const uid = useId()
  const dotsPatternId = `map-dots-${uid}`
  const arcGradId = `arc-pulse-${uid}`
  const [selectedCode, setSelectedCode] = useState<string | null>(null)

  const clusters = useMemo<CountryCluster[]>(() => {
    const map = new Map<string, Node[]>()
    for (const n of nodes) {
      const code = (n.country || "UN").toUpperCase()
      const arr = map.get(code) ?? []
      arr.push(n)
      map.set(code, arr)
    }

    const out: CountryCluster[] = []
    let unlocatedIdx = 0
    for (const [code, list] of map.entries()) {
      const hub = COUNTRY_HUBS[code]
      const [x, y] = hub ? proj(hub.lon, hub.lat) : [80 + (unlocatedIdx++ % 6) * 42, H - 34]
      let online = 0
      let maint = 0
      let offline = 0
      let rx = 0
      let tx = 0
      for (const n of list) {
        if (isInMaintenance(n)) maint++
        else if (n.online) online++
        else offline++
        if (n.online && n.metrics) {
          rx += n.metrics.net_rx
          tx += n.metrics.net_tx
        }
      }
      out.push({
        code,
        name: hub?.name ?? (code === "UN" ? "未定位区域" : code),
        region: hub?.region ?? "其他",
        x,
        y,
        nodes: list,
        online,
        maint,
        offline,
        rx,
        tx,
      })
    }
    return out.sort((a, b) => b.rx + b.tx - (a.rx + a.tx) || b.nodes.length - a.nodes.length)
  }, [nodes])

  // Build clean backbone pulse arcs connecting active online clusters
  const arcs = useMemo(() => {
    const active = clusters.filter((c) => c.online > 0 && c.code !== "UN")
    if (active.length < 2) return []
    const pairs: {
      id: string
      d: string
      highlight: boolean
      x0: number
      y0: number
      cx: number
      cy: number
      x1: number
      y1: number
    }[] = []
    // Star-mesh from top 3 busiest hubs to remaining hubs for realistic submarine cable topology
    const anchors = active.slice(0, Math.min(3, active.length))
    const seen = new Set<string>()

    for (const a of anchors) {
      for (const b of active) {
        if (a.code === b.code) continue
        const key = a.code < b.code ? `${a.code}-${b.code}` : `${b.code}-${a.code}`
        if (seen.has(key) || pairs.length >= 16) continue
        seen.add(key)
        const dx = b.x - a.x
        const dy = b.y - a.y
        const dist = Math.hypot(dx, dy)
        const arch = Math.min(92, Math.max(22, dist * 0.22))
        const cxNum = +((a.x + b.x) / 2).toFixed(1)
        const cyNum = +(Math.min(a.y, b.y) - arch * 0.65).toFixed(1)
        const d = `M${a.x},${a.y} Q${cxNum},${cyNum} ${b.x},${b.y}`
        const highlight = selectedCode === a.code || selectedCode === b.code
        pairs.push({ id: key, d, highlight, x0: a.x, y0: a.y, cx: cxNum, cy: cyNum, x1: b.x, y1: b.y })
      }
    }
    return pairs
  }, [clusters, selectedCode])

  const { t } = useI18n()
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const ctxRef = useRef<OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D | null>(null)
  const sceneRef = useRef({ arcs, clusters, selectedCode })
  sceneRef.current = { arcs, clusters, selectedCode }

  // OffscreenCanvas (with desynchronized / standard 2D fallback) high-refresh comet & radar pulse loop
  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    if (!ctxRef.current) {
      let ctx: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D | null = null
      if (typeof canvas.transferControlToOffscreen === "function") {
        try {
          ctx = canvas.transferControlToOffscreen().getContext("2d")
        } catch {
          ctx = null
        }
      }
      if (!ctx) {
        try {
          ctx = canvas.getContext("2d", { desynchronized: true }) ?? canvas.getContext("2d")
        } catch {
          ctx = null
        }
      }
      ctxRef.current = ctx
    }

    const ctx = ctxRef.current
    if (!ctx) return

    let rafId = 0
    const reduceMotion =
      typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches

    const drawFrame = (nowMs: number) => {
      const { arcs: curArcs, clusters: curClusters, selectedCode: sel } = sceneRef.current
      ctx.clearRect(0, 0, W, H)

      // 1. Expanding radar ripples around online clusters
      for (let i = 0; i < curClusters.length; i++) {
        const c = curClusters[i]
        if (c.online <= 0) continue
        const phase = ((nowMs * 0.00045 + i * 0.19) % 1 + 1) % 1
        const radius = 5 + phase * 18
        const alpha = (1 - phase) * (sel === c.code ? 0.55 : 0.28)
        ctx.beginPath()
        ctx.arc(c.x, c.y, radius, 0, Math.PI * 2)
        ctx.strokeStyle = `rgba(16, 185, 129, ${alpha.toFixed(3)})`
        ctx.lineWidth = 1.4
        ctx.stroke()
      }

      // 2. Submarine cable light comets along quadratic Bezier arcs
      for (let i = 0; i < curArcs.length; i++) {
        const arc = curArcs[i]
        const dimmed = sel !== null && !arc.highlight
        if (dimmed) continue
        const u = ((nowMs * 0.00038 + i * 0.13) % 1 + 1) % 1
        const inv = 1 - u
        const px = inv * inv * arc.x0 + 2 * inv * u * arc.cx + u * u * arc.x1
        const py = inv * inv * arc.y0 + 2 * inv * u * arc.cy + u * u * arc.y1

        const grad = ctx.createRadialGradient(px, py, 0.5, px, py, arc.highlight ? 7.5 : 5.5)
        grad.addColorStop(0, "rgba(52, 211, 153, 0.95)")
        grad.addColorStop(0.45, "rgba(59, 130, 246, 0.55)")
        grad.addColorStop(1, "rgba(59, 130, 246, 0)")
        ctx.beginPath()
        ctx.arc(px, py, arc.highlight ? 7.5 : 5.5, 0, Math.PI * 2)
        ctx.fillStyle = grad
        ctx.fill()
      }
    }

    drawFrame(performance.now())
    if (reduceMotion) return

    const tick = (ts: number) => {
      if (!document.hidden) drawFrame(ts)
      rafId = requestAnimationFrame(tick)
    }
    rafId = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(rafId)
  }, [])

  const activeCluster = useMemo(
    () => clusters.find((c) => c.code === selectedCode) ?? null,
    [clusters, selectedCode],
  )

  const totalRx = clusters.reduce((s, c) => s + c.rx, 0)
  const totalTx = clusters.reduce((s, c) => s + c.tx, 0)

  return (
    <div className="grid gap-3.5 xl:grid-cols-[1fr_360px]">
      {/* Left: Vector World Radar Canvas */}
      <div className="surface relative flex flex-col justify-between overflow-hidden p-4">
        <Toolbar className="mb-2 text-xs">
          <Row>
            <span className="inline-flex items-center gap-1.5 font-semibold text-foreground">
              <IconGlobe className="size-4 text-brand" />
              {t("mapTitle")}
            </span>
            <span className="tnum rounded-full bg-brand/10 px-2 py-0.5 text-[11px] font-medium text-brand">
              {clusters.length} · {arcs.length}
            </span>
          </Row>
          <Row gap={3} className="text-[11px] text-muted-foreground">
            <span className="inline-flex items-center gap-1">
              <span className="size-2 rounded-full bg-online" /> {t("online")}
            </span>
            <span className="inline-flex items-center gap-1">
              <span className="size-2 rounded-full bg-maint" /> {t("maint")}
            </span>
            <span className="inline-flex items-center gap-1">
              <span className="size-2 rounded-full bg-danger" /> {t("offline")}
            </span>
          </Row>
        </Toolbar>

        <div className="relative w-full overflow-hidden rounded-xl border border-border/60 bg-[oklch(0.968_0.006_255)] dark:bg-[oklch(0.145_0.012_262)]">
          <canvas
            ref={canvasRef}
            width={W}
            height={H}
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 z-10 h-full w-full"
          />
          <svg viewBox={`0 0 ${W} ${H}`} className="relative z-20 block h-auto w-full select-none">
            <defs>
              <pattern id={dotsPatternId} width="8" height="8" patternUnits="userSpaceOnUse">
                <circle cx="2" cy="2" r="1" fill="currentColor" fill-opacity="0.22" />
              </pattern>
              <linearGradient id={arcGradId} x1="0" y1="0" x2={W} y2="0" gradientUnits="userSpaceOnUse">
                <stop offset="0%" stop-color="var(--brand)" stop-opacity="0.85" />
                <stop offset="50%" stop-color="var(--online)" stop-opacity="0.95" />
                <stop offset="100%" stop-color="var(--brand)" stop-opacity="0.85" />
              </linearGradient>
            </defs>

            {/* Subtle latitude & longitude graticule lines */}
            {[-30, 0, 30, 60].map((lat) => {
              const [, y] = proj(0, lat)
              return (
                <line
                  key={`lat-${lat}`}
                  x1="0"
                  x2={W}
                  y1={y}
                  y2={y}
                  stroke="var(--border)"
                  stroke-opacity={lat === 0 ? 0.7 : 0.4}
                  stroke-dasharray={lat === 0 ? undefined : "4 4"}
                />
              )
            })}
            {[-120, -60, 0, 60, 120].map((lon) => {
              const [x] = proj(lon, 0)
              return (
                <line
                  key={`lon-${lon}`}
                  x1={x}
                  x2={x}
                  y1="0"
                  y2={H}
                  stroke="var(--border)"
                  stroke-opacity="0.35"
                  stroke-dasharray="4 4"
                />
              )
            })}

            {/* Continents silhouette + dot-matrix tech texture */}
            <g className="text-brand/70 dark:text-brand/85">
              {PREBUILT_CONTINENTS.map((d, idx) => (
                <g key={idx}>
                  <path
                    d={d}
                    fill="var(--card)"
                    fill-opacity="0.82"
                    stroke="var(--border)"
                    stroke-width="1.1"
                  />
                  <path d={d} fill={`url(#${dotsPatternId})`} />
                </g>
              ))}
            </g>

            {/* Submarine / Cross-region animated pulse arcs */}
            <g>
              {arcs.map((arc) => {
                const dimmed = selectedCode !== null && !arc.highlight
                return (
                  <g key={arc.id} style={{ opacity: dimmed ? 0.18 : 1, transition: "opacity 200ms ease" }}>
                    <path
                      d={arc.d}
                      fill="none"
                      stroke="var(--brand)"
                      stroke-opacity="0.22"
                      stroke-width="1.2"
                    />
                    <path
                      d={arc.d}
                      fill="none"
                      stroke={`url(#${arcGradId})`}
                      stroke-width={arc.highlight ? "2.2" : "1.6"}
                      stroke-linecap="round"
                      stroke-dasharray="8 28"
                      className="map-arc-flow"
                    />
                  </g>
                )
              })}
            </g>

            {/* Glowing Country Cluster Beacons */}
            {clusters.map((c) => {
              const isSelected = selectedCode === c.code
              const color =
                c.online === c.nodes.length
                  ? "var(--online)"
                  : c.maint > 0 && c.offline === 0
                    ? "var(--maint)"
                    : c.online === 0
                      ? "var(--danger)"
                      : "var(--warn)"
              const r = Math.min(9, 4.5 + Math.sqrt(c.nodes.length) * 1.3)

              return (
                <g
                  key={c.code}
                  className="cursor-pointer"
                  onClick={() => setSelectedCode((prev) => (prev === c.code ? null : c.code))}
                >
                  <circle
                    cx={c.x}
                    cy={c.y}
                    r={isSelected ? r + 9 : r + 5}
                    fill={color}
                    fill-opacity={isSelected ? 0.28 : 0.16}
                  />
                  <circle
                    cx={c.x}
                    cy={c.y}
                    r={r}
                    fill={color}
                    stroke="var(--card)"
                    stroke-width="1.8"
                  />
                  {/* Floating Country Pill (offset neighboring European/East-Asian hubs to prevent overlap) */}
                  <g
                    transform={`translate(${
                      c.x + (c.code === "GB" ? -24 : c.code === "DE" ? 22 : c.code === "JP" ? 20 : c.code === "KR" ? -16 : 0)
                    }, ${
                      c.y +
                      (c.code === "DE" || c.code === "HK"
                        ? r + 15
                        : c.code === "GB"
                          ? 3
                          : -r - 7)
                    })`}
                  >
                    <rect
                      x="-22"
                      y="-10"
                      width="44"
                      height="15"
                      rx="5"
                      fill="var(--popover)"
                      stroke={isSelected ? color : "var(--border)"}
                      stroke-width={isSelected ? "1.4" : "0.9"}
                    />
                    <text
                      x="0"
                      y="0.5"
                      text-anchor="middle"
                      className="tnum fill-foreground text-[9.5px] font-semibold"
                    >
                      {c.code} · {c.nodes.length}
                    </text>
                  </g>
                </g>
              )
            })}
          </svg>
        </div>

        {/* Bottom Global Throughput Bar */}
        <Toolbar className="tnum mt-2.5 text-xs text-muted-foreground">
          <span>点击地图上的发光信标或右侧地区卡片可钻取查看单区域节点明细</span>
          <span className="font-medium text-foreground">
            跨洲总吞吐: <span className="text-online">↓ {rate(totalRx)}</span> ·{" "}
            <span className="text-brand">↑ {rate(totalTx)}</span>
          </span>
        </Toolbar>
      </div>

      {/* Right: Interactive Region Ranking / Selected Country Node Drawer */}
      <aside className="surface flex max-h-[560px] flex-col overflow-hidden p-4">
        {activeCluster ? (
          <>
            <Split className="border-b border-border/70 pb-3">
              <Row shrinkable>
                <CountryFlag code={activeCluster.code} className="h-4 w-6" />
                <div className="min-w-0">
                  <h4 className="truncate text-sm font-semibold text-foreground">
                    {activeCluster.name} ({activeCluster.nodes.length})
                  </h4>
                  <p className="tnum text-[11px] text-muted-foreground">
                    ↓ {compactRate(activeCluster.rx)} · ↑ {compactRate(activeCluster.tx)}
                  </p>
                </div>
              </Row>
              <button
                type="button"
                onClick={() => setSelectedCode(null)}
                className="inline-flex items-center gap-1 rounded-lg border bg-muted/60 px-2 py-1 text-[11px] font-medium text-foreground hover:bg-muted"
              >
                <IconX className="size-3" />
                {t("mapAllRegions")}
              </button>
            </Split>

            <Stack space={2} className="mt-3 flex-1 overflow-y-auto pr-1">
              {activeCluster.nodes.map((n) => {
                const m = n.online ? n.metrics : null
                return (
                  <div
                    key={n.id}
                    onPointerEnter={onWarmDetail}
                    onClick={() => onOpen(n.id)}
                    className="group cursor-pointer rounded-xl border border-border/70 bg-muted/25 p-2.5 transition-colors hover:border-brand/45 hover:bg-accent/50"
                  >
                    <Split>
                      <span className="truncate text-xs font-semibold text-foreground group-hover:text-brand">
                        {n.name}
                      </span>
                      <Row gap={1} className="shrink-0">
                        <button
                          type="button"
                          title={t("sharePoster")}
                          onClick={(e) => {
                            e.stopPropagation()
                            onShare(n)
                          }}
                          className="rounded p-1 text-muted-foreground hover:bg-card hover:text-brand"
                        >
                          <IconShare className="size-3" />
                        </button>
                        <StatusBadge node={n} compact />
                      </Row>
                    </Split>
                    <Toolbar className="mt-1.5 text-[11px] text-muted-foreground">
                      <Cluster gap={1.5} className="tnum">
                        <span>CPU {m ? `${m.cpu.toFixed(0)}%` : "—"}</span>
                        <span>MEM {m ? `${percent(m.mem_used, m.mem_total).toFixed(0)}%` : "—"}</span>
                        <WorkloadBadges node={n} compact />
                        <EdgeTelemetryPills node={n} compact />
                      </Cluster>
                      <Row gap={1.5} className="tnum font-medium text-foreground">
                        <span className="text-online">↓{m ? compactRate(m.net_rx) : "—"}</span>
                        <span className="text-brand">↑{m ? compactRate(m.net_tx) : "—"}</span>
                      </Row>
                    </Toolbar>
                  </div>
                )
              })}
            </Stack>
          </>
        ) : (
          <>
            <div className="border-b border-border/70 pb-2.5">
              <h4 className="text-xs font-semibold text-foreground">{t("mapRankingTitle")}</h4>
              <p className="text-[11px] text-muted-foreground">按实时跨境吞吐与节点规模排序</p>
            </div>

            <Stack space={1.5} className="mt-2.5 flex-1 overflow-y-auto pr-1 pb-2">
              {clusters.map((c) => (
                <button
                  key={c.code}
                  type="button"
                  onClick={() => setSelectedCode(c.code)}
                  className="flex w-full items-center justify-between gap-2 rounded-xl border border-transparent bg-muted/35 px-3 py-2 text-left text-xs transition-all hover:border-brand/35 hover:bg-accent/60"
                >
                  <Row shrinkable>
                    <CountryFlag code={c.code} />
                    <div className="min-w-0">
                      <Row gap={1.5} className="font-medium text-foreground">
                        <span className="truncate">{c.name}</span>
                        <span className="shrink-0 whitespace-nowrap rounded bg-card px-1 py-px text-[10px] text-muted-foreground">
                          {c.region}
                        </span>
                      </Row>
                      <div className="tnum text-[10px] text-muted-foreground">
                        在线 {c.online}/{c.nodes.length}
                        {c.maint > 0 ? ` · ${c.maint} 维护` : ""}
                      </div>
                    </div>
                  </Row>

                  <Row gap={1.5} className="shrink-0">
                    <div className="tnum text-right text-[11px] font-medium">
                      <div className="inline-flex items-center gap-0.5 text-online">
                        <IconArrowDown className="size-2.5" />
                        {compactRate(c.rx)}
                      </div>
                      <div className="inline-flex items-center gap-0.5 pl-1.5 text-brand">
                        <IconArrowUp className="size-2.5" />
                        {compactRate(c.tx)}
                      </div>
                    </div>
                    <IconChevronRight className="size-3.5 text-muted-foreground" />
                  </Row>
                </button>
              ))}
            </Stack>
          </>
        )}
      </aside>
    </div>
  )
}
