import type {
  FocusProbesMap,
  LatencyMatrixResponse,
  MatrixCell,
  PublicPushMonitor,
  PushMonitorSample,
} from "./api"
import { getLang } from "./i18n"
import type { Node } from "./wsMerge"

const NOW = () => Math.floor(Date.now() / 1000)

function isEnglishDemo(): boolean {
  try {
    const cur = getLang()
    if (cur) return cur.toLowerCase().startsWith("en")
    const q = new URLSearchParams(location.search).get("lang")
    if (q) return q.toLowerCase().startsWith("en")
    const saved = localStorage.getItem("lp_lang")
    if (saved) return saved.toLowerCase().startsWith("en")
  } catch {}
  return false
}

const EN_GROUPS: Record<string, string> = {
  "北美优化": "North America",
  "亚太精品": "Asia-Pacific",
  "欧洲骨干": "Europe Core",
}

const ZH_GROUPS: Record<string, string> = {
  "North America": "北美优化",
  "Asia-Pacific": "亚太精品",
  "Europe Core": "欧洲骨干",
}

function makeBars(base = 100, dipIdx = -1): number[] {
  return Array.from({ length: 30 }, (_, i) => (i === dipIdx ? 98.4 : base))
}

type DemoSpec = {
  id: number
  name: string
  country: string
  group: string
  cpu: number
  cores: number
  memG: number
  memPct: number
  diskG: number
  diskPct: number
  rxM: number
  txM: number
  monthG: number
  limitG: number
  price: number
  cur: string
  cycle: string
  days: number
  os: string
  cpuName: string
  sla: number
  dip: number
  homeMs: number
  relayMs: number
  openaiMs: number
  cfMs: number
  routes: { carrier: string; line: string; detail: string; rtt_ms: number }[]
}

const DEMO_SPECS: DemoSpec[] = [
  {
    id: 1, name: "US-LAX · CN2 GIA Pro", country: "US", group: "北美优化",
    cpu: 18.4, cores: 4, memG: 6, memPct: 0.34, diskG: 80, diskPct: 0.28,
    rxM: 42.6, txM: 38.2, monthG: 612, limitG: 2000, price: 199.0, cur: "USD", cycle: "yearly", days: 292,
    os: "Debian 12.8", cpuName: "AMD EPYC 9654", sla: 99.98, dip: -1,
    homeMs: 134, relayMs: 116, openaiMs: 24, cfMs: 8,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "AS4809 直连", rtt_ms: 132 },
      { carrier: "CU", line: "AS9929", detail: "联通精品", rtt_ms: 141 },
      { carrier: "CM", line: "CMIN2", detail: "移动高端", rtt_ms: 148 },
    ],
  },
  {
    id: 2, name: "JP-TYO · IIJ Edge", country: "JP", group: "亚太精品",
    cpu: 24.1, cores: 2, memG: 4, memPct: 0.46, diskG: 60, diskPct: 0.35,
    rxM: 28.4, txM: 25.9, monthG: 428, limitG: 1500, price: 1180, cur: "CNY", cycle: "yearly", days: 268,
    os: "Ubuntu 24.04", cpuName: "Intel Xeon Gold 6338", sla: 99.96, dip: 12,
    homeMs: 58, relayMs: 39, openaiMs: 96, cfMs: 6,
    routes: [
      { carrier: "CT", line: "163 直连", detail: "上海出口", rtt_ms: 68 },
      { carrier: "CU", line: "IIJ 直连", detail: "东京节点", rtt_ms: 54 },
      { carrier: "CM", line: "CMI 直连", detail: "广州出口", rtt_ms: 61 },
    ],
  },
  {
    id: 3, name: "HK-HKG · CMI Direct", country: "HK", group: "亚太精品",
    cpu: 31.8, cores: 2, memG: 2, memPct: 0.58, diskG: 40, diskPct: 0.41,
    rxM: 64.2, txM: 59.1, monthG: 790, limitG: 1000, price: 168.0, cur: "USD", cycle: "yearly", days: 245,
    os: "Alpine 3.21", cpuName: "AMD EPYC 7763", sla: 99.99, dip: -1,
    homeMs: 32, relayMs: 11, openaiMs: 148, cfMs: 5,
    routes: [
      { carrier: "CT", line: "CN2 GT", detail: "香港直连", rtt_ms: 34 },
      { carrier: "CU", line: "AS4837", detail: "香港直连", rtt_ms: 36 },
      { carrier: "CM", line: "CMI 直连", detail: "深港直连", rtt_ms: 28 },
    ],
  },
  {
    id: 4, name: "SG-SIN · BGP Native", country: "SG", group: "亚太精品",
    cpu: 14.2, cores: 2, memG: 4, memPct: 0.29, diskG: 50, diskPct: 0.22,
    rxM: 19.8, txM: 17.5, monthG: 310, limitG: 2000, price: 188.0, cur: "USD", cycle: "yearly", days: 312,
    os: "Debian 12.8", cpuName: "AMD EPYC 7443P", sla: 99.95, dip: 7,
    homeMs: 76, relayMs: 34, openaiMs: 112, cfMs: 7,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "新加坡直连", rtt_ms: 78 },
      { carrier: "CU", line: "AS9929", detail: "新加坡直连", rtt_ms: 82 },
      { carrier: "CM", line: "CMI 直连", detail: "新加坡直连", rtt_ms: 74 },
    ],
  },
  {
    id: 5, name: "DE-FRA · 9929 Core", country: "DE", group: "欧洲骨干",
    cpu: 11.6, cores: 4, memG: 8, memPct: 0.31, diskG: 120, diskPct: 0.39,
    rxM: 22.1, txM: 18.4, monthG: 540, limitG: 4000, price: 149.0, cur: "EUR", cycle: "yearly", days: 284,
    os: "Ubuntu 24.04", cpuName: "AMD EPYC 7543", sla: 99.97, dip: -1,
    homeMs: 162, relayMs: 149, openaiMs: 78, cfMs: 9,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "法兰克福", rtt_ms: 164 },
      { carrier: "CU", line: "AS9929", detail: "法兰克福", rtt_ms: 158 },
      { carrier: "CM", line: "CMIN2", detail: "法兰克福", rtt_ms: 172 },
    ],
  },
  {
    id: 6, name: "US-SJC · 4837 Storage", country: "US", group: "北美优化",
    cpu: 9.3, cores: 2, memG: 2, memPct: 0.42, diskG: 200, diskPct: 0.54,
    rxM: 15.2, txM: 12.8, monthG: 268, limitG: 3000, price: 119.0, cur: "USD", cycle: "yearly", days: 226,
    os: "Debian 12.8", cpuName: "Intel Xeon E5-2699", sla: 99.92, dip: 19,
    homeMs: 146, relayMs: 124, openaiMs: 19, cfMs: 6,
    routes: [
      { carrier: "CT", line: "AS4837", detail: "圣何塞", rtt_ms: 151 },
      { carrier: "CU", line: "AS4837", detail: "圣何塞", rtt_ms: 138 },
      { carrier: "CM", line: "CMI", detail: "圣何塞", rtt_ms: 156 },
    ],
  },
  {
    id: 7, name: "UK-LON · Tier-1 Edge", country: "GB", group: "欧洲骨干",
    cpu: 16.9, cores: 2, memG: 4, memPct: 0.38, diskG: 60, diskPct: 0.27,
    rxM: 12.4, txM: 10.9, monthG: 195, limitG: 2000, price: 128.0, cur: "GBP", cycle: "yearly", days: 254,
    os: "Rocky 9.5", cpuName: "AMD EPYC 7713", sla: 99.99, dip: -1,
    homeMs: 178, relayMs: 16, openaiMs: 72, cfMs: 8,
    routes: [
      { carrier: "CT", line: "163 BGP", detail: "伦敦节点", rtt_ms: 186 },
      { carrier: "CU", line: "AS9929", detail: "伦敦直连", rtt_ms: 169 },
      { carrier: "CM", line: "CMI", detail: "伦敦直连", rtt_ms: 181 },
    ],
  },
  {
    id: 8, name: "KR-SEL · KT Direct", country: "KR", group: "亚太精品",
    cpu: 22.5, cores: 2, memG: 4, memPct: 0.49, diskG: 50, diskPct: 0.33,
    rxM: 31.5, txM: 29.0, monthG: 472, limitG: 1500, price: 156.0, cur: "USD", cycle: "yearly", days: 276,
    os: "Ubuntu 24.04", cpuName: "AMD EPYC 7313", sla: 99.94, dip: 4,
    homeMs: 49, relayMs: 29, openaiMs: 104, cfMs: 11,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "首尔直连", rtt_ms: 48 },
      { carrier: "CU", line: "AS4837", detail: "首尔直连", rtt_ms: 45 },
      { carrier: "CM", line: "CMI", detail: "首尔直连", rtt_ms: 52 },
    ],
  },
  {
    id: 9, name: "NL-AMS · NVMe Hub", country: "NL", group: "欧洲骨干",
    cpu: 13.7, cores: 4, memG: 8, memPct: 0.36, diskG: 160, diskPct: 0.44,
    rxM: 27.3, txM: 24.1, monthG: 685, limitG: 5000, price: 168.0, cur: "EUR", cycle: "yearly", days: 305,
    os: "Debian 12.8", cpuName: "AMD EPYC 9354P", sla: 99.98, dip: -1,
    homeMs: 169, relayMs: 9, openaiMs: 74, cfMs: 7,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "阿姆斯特丹", rtt_ms: 171 },
      { carrier: "CU", line: "AS9929", detail: "阿姆斯特丹", rtt_ms: 163 },
      { carrier: "CM", line: "CMIN2", detail: "阿姆斯特丹", rtt_ms: 176 },
    ],
  },
  {
    id: 10, name: "TW-TPE · HiNet Native", country: "TW", group: "亚太精品",
    cpu: 19.6, cores: 2, memG: 4, memPct: 0.41, diskG: 50, diskPct: 0.31,
    rxM: 35.8, txM: 33.4, monthG: 518, limitG: 2000, price: 240.0, cur: "USD", cycle: "yearly", days: 318,
    os: "Debian 12.8", cpuName: "AMD EPYC 7R13", sla: 99.97, dip: -1,
    homeMs: 46, relayMs: 18, openaiMs: 108, cfMs: 6,
    routes: [
      { carrier: "CT", line: "HiNet 直连", detail: "厦门海缆", rtt_ms: 42 },
      { carrier: "CU", line: "AS4837", detail: "台北直连", rtt_ms: 49 },
      { carrier: "CM", line: "CMI 直连", detail: "台北直连", rtt_ms: 44 },
    ],
  },
  {
    id: 11, name: "US-NYC · 9929 East", country: "US", group: "北美优化",
    cpu: 15.1, cores: 4, memG: 4, memPct: 0.37, diskG: 80, diskPct: 0.29,
    rxM: 21.6, txM: 19.2, monthG: 392, limitG: 2500, price: 158.0, cur: "USD", cycle: "yearly", days: 262,
    os: "Ubuntu 24.04", cpuName: "AMD EPYC 9654", sla: 99.96, dip: 15,
    homeMs: 184, relayMs: 64, openaiMs: 14, cfMs: 5,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "纽约精品", rtt_ms: 188 },
      { carrier: "CU", line: "AS9929", detail: "纽约直连", rtt_ms: 179 },
      { carrier: "CM", line: "CMIN2", detail: "纽约直连", rtt_ms: 191 },
    ],
  },
  {
    id: 12, name: "JP-OSA · SoftBank BBTEC", country: "JP", group: "亚太精品",
    cpu: 20.8, cores: 2, memG: 4, memPct: 0.44, diskG: 60, diskPct: 0.36,
    rxM: 29.5, txM: 27.1, monthG: 446, limitG: 1500, price: 1480, cur: "CNY", cycle: "yearly", days: 295,
    os: "Alpine 3.21", cpuName: "Intel Xeon Platinum 8358", sla: 99.98, dip: -1,
    homeMs: 52, relayMs: 38, openaiMs: 92, cfMs: 7,
    routes: [
      { carrier: "CT", line: "CN2 GIA", detail: "大阪直连", rtt_ms: 56 },
      { carrier: "CU", line: "BBTEC 软银", detail: "大阪精品", rtt_ms: 48 },
      { carrier: "CM", line: "CMI 直连", detail: "大阪直连", rtt_ms: 53 },
    ],
  },
]

function buildDemoUnlocks(country: string, isEn: boolean) {
  const isHk = country === "HK"
  const isTw = country === "TW"
  return [
    { service: "ChatGPT", region: isHk ? "" : country, status: isHk ? "no" : "ok" },
    { service: "Claude", region: isHk ? "" : country, status: isHk ? "no" : "ok" },
    { service: "Gemini", region: isHk ? "" : country, status: isHk ? "no" : "ok" },
    { service: "Netflix", region: country, status: "ok" },
    { service: "YouTube", region: country, status: "ok" },
    { service: "Disney+", region: country, status: "ok" },
    { service: "TikTok", region: isHk ? "" : country, status: isHk ? "no" : "ok" },
    { service: "Spotify", region: country, status: "ok" },
    { service: "Prime Video", region: country, status: "ok" },
    {
      service: isEn ? "Bilibili HKTW" : "Bilibili 港澳台",
      region: isHk || isTw ? "HKTW" : "",
      status: isHk || isTw ? "ok" : "no",
    },
    {
      service: "Bahamut",
      region: isTw ? "TW" : "",
      status: isTw ? "ok" : "no",
    },
  ]
}

export function localizeDemoNodes(nodes: Node[], isEn: boolean): Node[] {
  return nodes.map((n) => {
    const spec = DEMO_SPECS.find((s) => s.id === n.id)
    const group = isEn
      ? (EN_GROUPS[n.group ?? ""] ?? n.group)
      : (ZH_GROUPS[n.group ?? ""] ?? n.group)
    if (!spec || !n.metrics) return { ...n, group }
    const routes = isEn
      ? spec.routes.map((r) => ({
          carrier: r.carrier,
          line: r.line.replace(/直连/g, "Direct").replace(/软银/g, "SoftBank"),
          detail: `${r.carrier} Direct`,
          rtt_ms: r.rtt_ms,
        }))
      : spec.routes
    return {
      ...n,
      group,
      metrics: { ...n.metrics, routes, unlocks: buildDemoUnlocks(spec.country, isEn) },
    }
  })
}

export function buildDemoPreviewNodes(): Node[] {
  const en = isEnglishDemo()
  const now = NOW()
  const giB = 1024 ** 3
  const miB = 1024 ** 2

  return DEMO_SPECS.map((s) => {
    const memTotal = s.memG * giB
    const diskTotal = s.diskG * giB
    const monthBytes = Math.round(s.monthG * giB)
    const expDate = new Date(Date.now() + s.days * 86400_000).toISOString().slice(0, 10)
    return {
      id: s.id,
      name: s.name,
      sort: s.id,
      public: true,
      online: true,
      country: s.country,
      ip_rir_country: s.country,
      group: en ? (EN_GROUPS[s.group] ?? s.group) : s.group,
      sla_30d: s.sla,
      uptime_bars: makeBars(100, s.dip),
      net_diag: "ok",
      last_seen: now,
      last_seen_ago: 1,
      os: s.os,
      kernel: "6.8.0-rustprobe",
      arch: "x86_64",
      virt: "kvm",
      cpu_name: s.cpuName,
      cpu_cores: s.cores,
      mem_total: memTotal,
      swap_total: 2 * giB,
      disk_total: diskTotal,
      agent_version: "0.1.0",
      price: s.price,
      currency: s.cur,
      billing_cycle: s.cycle,
      expires_at: expDate,
      expires_in: s.days,
      traffic_limit: s.limitG * giB,
      traffic_mode: "both",
      traffic_reset_day: 1,
      total_rx: monthBytes * 4,
      total_tx: Math.round(monthBytes * 3.6),
      month_rx: Math.round(monthBytes * 0.52),
      month_tx: Math.round(monthBytes * 0.48),
      month_used: monthBytes,
      month_start: new Date().toISOString().slice(0, 7) + "-01",
      day_rx: Math.round(monthBytes * 0.04),
      day_tx: Math.round(monthBytes * 0.038),
      metrics: {
        uptime: 86400 * (38 + s.id * 9),
        cpu: s.cpu,
        load: [Number((s.cpu / 40).toFixed(2)), Number((s.cpu / 44).toFixed(2)), Number((s.cpu / 50).toFixed(2))],
        mem_total: memTotal,
        mem_used: Math.round(memTotal * s.memPct),
        mem_cached: Math.round(memTotal * 0.14),
        swap_total: 2 * giB,
        swap_used: Math.round(128 * miB),
        disk_total: diskTotal,
        disk_used: Math.round(diskTotal * s.diskPct),
        net_rx: Math.round(s.rxM * miB),
        net_tx: Math.round(s.txM * miB),
        total_rx: monthBytes * 4,
        total_tx: Math.round(monthBytes * 3.6),
        month_rx: Math.round(monthBytes * 0.52),
        month_tx: Math.round(monthBytes * 0.48),
        tcp: 140 + s.id * 29,
        udp: 18 + s.id * 5,
        procs: 96 + s.id * 7,
        routes: en
          ? s.routes.map((r) => ({
              carrier: r.carrier,
              line: r.line.replace(/直连/g, "Direct").replace(/软银/g, "SoftBank"),
              detail: `${r.carrier} Direct`,
              rtt_ms: r.rtt_ms,
            }))
          : s.routes,
        unlocks: buildDemoUnlocks(s.country, en),
      },
    }
  })
}

export function isDemoShowcaseHost(): boolean {
  try {
    if (location.hostname === "demo.rustprobe.com") return true
    const p = new URLSearchParams(location.search)
    return p.get("demo") === "1"
  } catch {
    return false
  }
}

/** Deterministic pseudo-random helper [0, 1) so demo charts have authentic micro-jitter without Math.random flicker. */
function hashNoise(seed: number): number {
  const x = Math.sin(seed * 12.9898 + 78.233) * 43758.5453
  return x - Math.floor(x)
}

/** Realistic latency sample with Beijing evening-peak (20:00-23:30) hump, micro-jitter, and rare brief spikes. */
function realisticLatency(baseMs: number, ts: number, seed: number, i: number, peakFactor = 0.14): number {
  const bjtHour = (((ts / 3600) + 8) % 24 + 24) % 24
  // Smooth evening-congestion bell centered at 21:30 BJT
  const distPeak = Math.min(Math.abs(bjtHour - 21.5), 24 - Math.abs(bjtHour - 21.5))
  const peakBump = Math.exp(-(distPeak * distPeak) / 4.5) * Math.max(2.5, baseMs * peakFactor)
  const n1 = (hashNoise(seed * 131 + i * 17.3) - 0.5) * Math.max(2.0, baseMs * 0.065)
  const n2 = (hashNoise(seed * 37 + i * 5.7) - 0.5) * 1.8
  // Occasional brief 1-sample network jitter spike (~4% of samples)
  const spikeRoll = hashNoise(seed * 97 + i * 43.1)
  const spike = spikeRoll > 0.962 ? Math.max(4, baseMs * (0.12 + (spikeRoll - 0.962) * 4)) : 0
  return Number(Math.max(3.2, baseMs + peakBump + n1 + n2 + spike).toFixed(1))
}

function makePushSamples(baseMs: number, seed: number, count = 24, stepSec = 180): PushMonitorSample[] {
  const now = NOW()
  return Array.from({ length: count }, (_, i) => {
    const ts = now - (count - 1 - i) * stepSec
    const ms = realisticLatency(baseMs, ts, seed, i, 0.12)
    return {
      ts,
      ok: true,
      ping_ms: ms,
      msg: "ok",
    }
  })
}

/** Realistic direct + selective relay-to-landing monitors:
 *  - 5 concise top-bar key-link pills (balanced width, never truncated on desktop)
 *  - 7 card-only (`group_name: "card"`) monitors (2 more relay hops + 5 direct links) so all 12 cards show Row 1 telemetry. */
export function buildDemoPublicPushMonitors(): PublicPushMonitor[] {
  const en = isEnglishDemo()
  const now = NOW()
  const defs = [
    // --- Top bar key links (5 detailed server names, sized cleanly for zero ellipsis) ---
    {
      id: 901,
      nameZh: "家里→HK-HKG CMI",
      nameEn: "HK-HKG CMI",
      group: "active",
      nodeId: 3,
      chainZh: "家里宽带 → 深港直连 → HK-HKG · CMI Direct",
      chainEn: "Home → Direct → HK-HKG · CMI Direct",
      baseMs: 32,
    },
    {
      id: 902,
      nameZh: "家里→JP-TYO IIJ",
      nameEn: "JP-TYO IIJ",
      group: "exit:jp-tyo",
      nodeId: 2,
      chainZh: "家里宽带 → IIJ 直连 → JP-TYO · IIJ Edge",
      chainEn: "Home → IIJ Direct → JP-TYO · IIJ Edge",
      baseMs: 54,
    },
    {
      id: 903,
      nameZh: "港→US-LAX CN2",
      nameEn: "HK→US-LAX CN2",
      group: "exit:us-lax",
      nodeId: 1,
      chainZh: "家里宽带 → HK-HKG CMI 中转 → US-LAX · CN2 GIA Pro",
      chainEn: "Home → HK-HKG CMI Relay → US-LAX · CN2 GIA Pro",
      baseMs: 148,
    },
    {
      id: 904,
      nameZh: "家里→SG-SIN BGP",
      nameEn: "SG-SIN BGP",
      group: "exit:sg-sin",
      nodeId: 4,
      chainZh: "家里宽带 → CMI 直连 → SG-SIN · BGP Native",
      chainEn: "Home → CMI Direct → SG-SIN · BGP Native",
      baseMs: 74,
    },
    {
      id: 905,
      nameZh: "家里→DE-FRA 9929",
      nameEn: "DE-FRA 9929",
      group: "exit:de-fra",
      nodeId: 5,
      chainZh: "家里宽带 → AS9929 直连 → DE-FRA · 9929 Core",
      chainEn: "Home → AS9929 Direct → DE-FRA · 9929 Core",
      baseMs: 158,
    },

    // --- Card-only monitors (2 clear relay examples + 5 clean direct links) ---
    {
      id: 906,
      nameZh: "港中转→圣何塞",
      nameEn: "HK Relay→SJC",
      group: "card",
      nodeId: 6,
      chainZh: "HK-CMI 中转 → 跨洋海缆 → US-SJC 落地",
      chainEn: "HK-CMI Relay → Trans-Pacific → US-SJC",
      baseMs: 124,
    },
    {
      id: 907,
      nameZh: "家里→伦敦",
      nameEn: "Home→UK-LON",
      group: "card",
      nodeId: 7,
      chainZh: "家里宽带 → AS9929 直连 → UK-LON",
      chainEn: "Home → AS9929 Direct → UK-LON",
      baseMs: 169,
    },
    {
      id: 908,
      nameZh: "家里→首尔",
      nameEn: "Home→KR-SEL",
      group: "card",
      nodeId: 8,
      chainZh: "家里宽带 → CN2 直连 → KR-SEL",
      chainEn: "Home → CN2 Direct → KR-SEL",
      baseMs: 46,
    },
    {
      id: 909,
      nameZh: "家里→阿姆斯特丹",
      nameEn: "Home→NL-AMS",
      group: "card",
      nodeId: 9,
      chainZh: "家里宽带 → AS9929 直连 → NL-AMS",
      chainEn: "Home → AS9929 Direct → NL-AMS",
      baseMs: 163,
    },
    {
      id: 910,
      nameZh: "家里→台北",
      nameEn: "Home→TW-TPE",
      group: "card",
      nodeId: 10,
      chainZh: "家里宽带 → 厦门海缆直连 → TW-HiNet",
      chainEn: "Home → Subsea Direct → TW-HiNet",
      baseMs: 42,
    },
    {
      id: 911,
      nameZh: "家里→纽约",
      nameEn: "Home→US-NYC",
      group: "card",
      nodeId: 11,
      chainZh: "家里宽带 → AS9929 直连 → US-NYC",
      chainEn: "Home → AS9929 Direct → US-NYC",
      baseMs: 179,
    },
    {
      id: 912,
      nameZh: "沪日IEPL→大阪",
      nameEn: "SH IEPL→OSA",
      group: "card",
      nodeId: 12,
      chainZh: "沪日 IEPL 中转 → 软银 BBTEC → JP-OSA 落地",
      chainEn: "SH-JP IEPL Relay → SoftBank → JP-OSA",
      baseMs: 38,
    },
  ]

  return defs.map((d, idx) => {
    const samples = makePushSamples(d.baseMs, idx * 3 + 1, 24, 150)
    const latest = samples[samples.length - 1]?.ping_ms ?? d.baseMs
    return {
      id: d.id,
      name: en ? d.nameEn : d.nameZh,
      group_name: d.group,
      node_id: d.nodeId,
      chain: en ? d.chainEn : d.chainZh,
      interval_secs: 60,
      grace_secs: 30,
      last_push_at: now - 10 - (idx % 6) * 3,
      last_status: "ok",
      last_ping_ms: latest,
      last_msg: "ok",
      stale: false,
      alert_after: 3,
      fail_rate_1h: 0,
      avg_ms_1h: d.baseMs,
      p99_ms_1h: Number((d.baseMs * 1.12).toFixed(1)),
      samples,
    }
  })
}

export function buildDemoPushMonitorHistory(id: number, hours: number): PushMonitorSample[] {
  const baseMap: Record<number, number> = {
    901: 32, 902: 54, 903: 148, 904: 74, 905: 158, 906: 124,
    907: 169, 908: 46, 909: 163, 910: 42, 911: 179, 912: 38,
  }
  const base = baseMap[id] ?? 65
  const count = hours <= 1 ? 60 : hours <= 6 ? 120 : hours <= 24 ? 160 : 200
  const step = Math.max(60, Math.floor((hours * 3600) / count))
  return makePushSamples(base, id % 19 + 3, count, step)
}

/** Per-node OpenAI API focus strip (Row 2).
 *  Intentionally omits Hong Kong (id=3) so visitors can see the built-in "OpenAI 响应 · 关闭" indicator feature realistically. */
export function buildDemoFocusProbes(limit = 24): FocusProbesMap {
  const en = isEnglishDemo()
  const now = NOW()
  const count = Math.min(60, Math.max(12, limit))
  const out: FocusProbesMap = {}

  for (const s of DEMO_SPECS) {
    if (s.country === "HK") continue
    const bars = Array.from({ length: count }, (_, i) => {
      const ts = now - (count - 1 - i) * 300
      const ms = realisticLatency(s.openaiMs, ts, s.id * 11 + 5, i, 0.1)
      return {
        ts,
        ms,
        ok: true,
      }
    })
    out[String(s.id)] = [
      {
        source: "ping",
        task_id: 5,
        name: en ? "OpenAI API RTT" : "OpenAI 响应",
        kind: "http",
        chain: "",
        interval: 60,
        latest_ms: bars[bars.length - 1]?.ms ?? s.openaiMs,
        fail_rate: 0,
        bars,
      },
    ]
  }
  return out
}

/** 12-node x 7-probe latency matrix (3-carrier + Home Direct + Relay→Landing + OpenAI + Cloudflare HTTPS/SSL) */
export function buildDemoLatencyMatrix(hours: number): LatencyMatrixResponse {
  const en = isEnglishDemo()
  const tasks: LatencyMatrixResponse["tasks"] = [
    { id: 1, name: en ? "Shanghai CT" : "上海电信", kind: "tcp", cert_days: null, last_status: null, last_jitter: 1.4 },
    { id: 2, name: en ? "Guangzhou CU" : "广州联通", kind: "tcp", cert_days: null, last_status: null, last_jitter: 1.7 },
    { id: 3, name: en ? "Shenzhen CM" : "深圳移动", kind: "tcp", cert_days: null, last_status: null, last_jitter: 1.9 },
    { id: 4, name: en ? "Home Direct" : "家里宽带直连", kind: "icmp", cert_days: null, last_status: null, last_jitter: 1.2 },
    { id: 7, name: en ? "Relay→Landing" : "中转→落地", kind: "tcp", cert_days: null, last_status: null, last_jitter: 0.8 },
    { id: 5, name: en ? "OpenAI API" : "OpenAI 响应", kind: "http", cert_days: 78, last_status: 200, last_jitter: 2.3 },
    { id: 6, name: en ? "Cloudflare Edge" : "Cloudflare 节点", kind: "http", cert_days: 64, last_status: 200, last_jitter: 0.9 },
  ]

  const nodes = DEMO_SPECS.map((s) => {
    const ct = s.routes[0]?.rtt_ms ?? 80
    const cu = s.routes[1]?.rtt_ms ?? 85
    const cm = s.routes[2]?.rtt_ms ?? 90
    const makeCell = (ms: number, loss = 0): MatrixCell => ({
      latest: Number(ms.toFixed(1)),
      avg: Number((ms * 1.03).toFixed(1)),
      loss,
      jitter: Number((1.1 + (s.id % 4) * 0.4).toFixed(1)),
    })
    return {
      node_id: s.id,
      cells: {
        "1": makeCell(ct, s.id === 6 ? 0.4 : 0),
        "2": makeCell(cu, 0),
        "3": makeCell(cm, s.id === 4 ? 0.3 : 0),
        "4": makeCell(s.homeMs, 0),
        "7": makeCell(s.relayMs, 0),
        "5": makeCell(s.openaiMs, 0),
        "6": makeCell(s.cfMs, 0),
      },
    }
  })

  return { hours, tasks, nodes }
}

export function buildDemoNodeHistory(nodeId: number, hours: number) {
  const now = NOW()
  const spec = DEMO_SPECS.find((s) => s.id === nodeId) ?? DEMO_SPECS[0]
  // Dense long-running telemetry points (60 for 1h, 120 for 6h, 180 for 24h, 240 for 7d/30d)
  const count = hours <= 1 ? 60 : hours <= 6 ? 120 : hours <= 24 ? 180 : 240
  const step = Math.max(60, Math.floor((hours * 3600) / count))
  const seed = nodeId * 17 + 5
  const memTotal = spec.memG * 1024 ** 3
  const diskTotal = spec.diskG * 1024 ** 3
  const metrics = Array.from({ length: count }, (_, i) => {
    const ts = now - (count - 1 - i) * step
    const bjtHour = (((ts / 3600) + 8) % 24 + 24) % 24
    const busy = Math.exp(-Math.pow(bjtHour - 21, 2) / 14) * 6.5
    const jitter = (hashNoise(seed * 19 + i * 7.1) - 0.5) * 6.4
    const burst = hashNoise(seed * 41 + i * 29.3) > 0.94 ? 8.5 : 0
    const cpu = Number(Math.max(3.2, Math.min(92, spec.cpu + busy + jitter + burst)).toFixed(1))
    const memJitter = (hashNoise(seed * 23 + i * 3.7) - 0.5) * 0.045
    return {
      ts,
      cpu,
      mem_used: Math.round(memTotal * Math.max(0.12, Math.min(0.92, spec.memPct + memJitter))),
      disk_used: Math.round(diskTotal * spec.diskPct),
      net_rx: Math.round((spec.rxM + busy * 1.4 + Math.abs(jitter) * 1.8) * 1024 * 1024),
      net_tx: Math.round((spec.txM + busy * 1.2 + Math.abs(jitter) * 1.5) * 1024 * 1024),
    }
  })

  const ct = spec.routes[0]?.rtt_ms ?? 80
  const cu = spec.routes[1]?.rtt_ms ?? 85
  const cm = spec.routes[2]?.rtt_ms ?? 90
  const isHk = spec.country === "HK"
  const hasRelay = spec.id === 1 || spec.id === 6 || spec.id === 12

  const ping = metrics.flatMap((pt, i) => {
    const rows = [
      { task_id: 1, ts: pt.ts, latency: realisticLatency(ct, pt.ts, seed + 1, i, 0.18), loss: 0 },
      { task_id: 2, ts: pt.ts, latency: realisticLatency(cu, pt.ts, seed + 2, i, 0.14), loss: 0 },
      { task_id: 3, ts: pt.ts, latency: realisticLatency(cm, pt.ts, seed + 3, i, 0.16), loss: 0 },
      { task_id: 4, ts: pt.ts, latency: realisticLatency(spec.homeMs, pt.ts, seed + 4, i, 0.12), loss: 0 },
    ]
    if (hasRelay) {
      rows.push({ task_id: 7, ts: pt.ts, latency: realisticLatency(spec.relayMs, pt.ts, seed + 7, i, 0.08), loss: 0 })
    }
    if (!isHk) {
      rows.push({ task_id: 5, ts: pt.ts, latency: realisticLatency(spec.openaiMs, pt.ts, seed + 5, i, 0.1), loss: 0 })
    }
    return rows
  })

  const en = isEnglishDemo()
  const probes: Record<string, string> = en
    ? { "1": "Shanghai CT", "2": "Guangzhou CU", "3": "Shenzhen CM", "4": "Home Direct" }
    : { "1": "上海电信", "2": "广州联通", "3": "深圳移动", "4": "家里宽带直连" }
  const loss: Record<string, number> = { "1": 0, "2": 0, "3": 0, "4": 0 }
  if (hasRelay) {
    probes["7"] = en ? "Relay→Landing" : "中转→落地"
    loss["7"] = 0
  }
  if (!isHk) {
    probes["5"] = en ? "OpenAI API" : "OpenAI 响应"
    loss["5"] = 0
  }
  return { metrics, ping, step, probes, loss }
}
