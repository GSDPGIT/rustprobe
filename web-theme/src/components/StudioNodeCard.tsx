import { useMemo } from "preact/hooks"
import type { ComponentChildren } from "preact"
import { spark, Tracks, Action, FlexItem, Flow, Tiles } from "@/components/Layout"
import { EditionPanel } from "./EditionPanel"
import { memo } from "@/lib/renderCache"
import { cn } from "@/lib/classNames"
import type { FocusProbeItem, Node, PublicPushCheck } from "@/lib/fleetClient"
import type { ProbePlaceholderConfig, TargetCurrency } from "@/lib/appearanceSchema"
import type { StudioSkinDef } from "@/lib/studioSkins"
import { CountryFlag, EdgeTelemetryPills, RemarkPills, RouteUnlockPills, TempBadge, WorkloadBadges } from "@/components/NodeSignals"
import { baseOf, compactBytes, cycleShort, deployed, distroShort, expiresIn, isInMaintenance, money, monthUsage, muteRemainingText, percent, rate, remainingValue, shortMoney, trafficResetCountdown, uptime } from "@/lib/readings"
import { IconShare } from "@/components/Glyphs"
import { useI18n } from "@/lib/i18n"
import { buildSlaSamples, latencyGradientFor, normalizeLatencySamples, slaBarStyle, type TelemetryBarSample as Sample } from "@/lib/telemetryBars"

const PH_TONES: Record<string, { hex: string; rgb: string }> = {
  red: { hex: "#f87171", rgb: "248,113,113" }, green: { hex: "#4ade80", rgb: "74,222,128" }, amber: { hex: "#fbbf24", rgb: "251,191,36" },
  blue: { hex: "#60a5fa", rgb: "96,165,250" }, cyan: { hex: "#22d3ee", rgb: "34,211,238" }, violet: { hex: "#a78bfa", rgb: "167,139,250" }, muted: { hex: "#94a3b8", rgb: "148,163,184" },
}
const ERR_RGB = "248,113,113"
const pctText = (v: number | null) => (v !== null ? `${Math.round(v)}%` : "—")
const clampPct = (v: number | null) => (v === null ? 0 : Math.min(100, Math.max(0, Math.round(v))))

function BarSeries(p: { samples: Sample[]; rgbTop: string; rgbBot: string; glowRgb: string | null; h: number; mode: "needle" | "bold"; wPx?: number; sharp?: boolean; latColor?: boolean }) {
  const needle = p.mode === "needle"
  const width = needle ? `${p.wPx ?? 3}px` : undefined
  const borderRadius = p.sharp ? "1px" : needle ? "999px" : "3px 3px 1.5px 1.5px"
  const mark = cn(needle ? "shrink-0" : "flex-1", "transition-transform duration-150 hover:scale-y-110")
  const steps = opacitySteps(p.mode, p.samples.length)
  return (
    <div className={needle ? "flex w-full items-end justify-between gap-[2px]" : "flex w-full items-end gap-[2.5px]"} style={{ height: `${p.h}px` }}>
      {p.samples.map((b, i) => {
        const { t, a1, a2 } = steps[i]
        const lat = p.latColor ? latencyGradientFor(b.ms, b.ok, p.rgbTop, p.rgbBot, ERR_RGB) : null
        const top = lat ? lat.topRgb : b.ok ? p.rgbTop : ERR_RGB
        const bot = lat ? lat.botRgb : b.ok ? p.rgbBot : ERR_RGB
        const bright = b.ok && p.glowRgb && t > (needle ? 0.62 : 0.68) && b.pct > (needle ? 44 : 48)
        const boxShadow = bright ? `0 0 ${steps[i].blur}px rgba(${lat?.topRgb ?? p.glowRgb},${steps[i].alpha})` : undefined
        const style = { width, height: `${b.pct}%`, borderRadius, background: gradient(top, bot, a1, a2), boxShadow }
        return <div key={i} title={b.tip} className={mark} style={style} />
      })}
    </div>
  )
}

// Only the mark shape and sample count affect this ramp, not the node.
// Bound it to the two most recent widths for each mark type.
function opacitySteps(mode: "needle" | "bold", length: number) {
  const ramps = opacityCache[mode]
  const hit = ramps.find(series => series.length === length)
  if (hit) return hit
  const steps = Array.from({ length }, (_, i) => opacityStep(length > 1 ? i / (length - 1) : 1, mode === "needle"))
  if (ramps.length === 2) ramps.shift()
  ramps.push(steps)
  return steps
}

function opacityStep(t: number, needle: boolean) {
  const ease = Math.pow(t, needle ? 1.35 : 1.3)
  const a1 = ((needle ? 0.2 : 0.22) + (needle ? 0.8 : 0.78) * ease).toFixed(2)
  const a2 = ((needle ? 0.08 : 0.1) + (needle ? 0.48 : 0.54) * ease).toFixed(2)
  const alpha = ((needle ? 0.22 : 0.2) + t * (needle ? 0.42 : 0.34)).toFixed(2)
  return { t, a1, a2, alpha, blur: needle ? Math.round(5 + t * 8) : 8 }
}
type Ramp = ReturnType<typeof opacityStep>[]
const opacityCache: Record<"needle" | "bold", Ramp[]> = { needle: [], bold: [] }

// Adjacent cards use the same palette and day count. Keep just the current
// ramp, not a per-node cache or any user data.
let ramp: { top: string; bottom: string; colors: string[] } | undefined

function gradient(top: string, bottom: string, a: string, b: string) {
  return `linear-gradient(180deg, rgba(${top},${a}) 0%, rgba(${bottom},${b}) 100%)`
}

function uptimeColors(top: string, bottom: string, length: number) {
  if (ramp?.top === top && ramp.bottom === bottom && ramp.colors.length === length) return ramp.colors
  const colors = Array.from({ length }, (_, i) => {
    const ease = Math.pow(length > 1 ? i / (length - 1) : 1, 1.15)
    return gradient(top, bottom, (0.38 + 0.62 * ease).toFixed(2), (0.22 + 0.56 * ease).toFixed(2))
  })
  ramp = { top, bottom, colors }
  return colors
}

function SlaTrack({ samples, rgbTop, rgbBot, h = 13, sharp = false }: { samples: Sample[]; rgbTop: string; rgbBot: string; h?: number; sharp?: boolean }) {
  const colors = uptimeColors(rgbTop, rgbBot, samples.length)
  const borderRadius = sharp ? "1.5px" : "3px"
  return (
    <Flow align="end" gap={0} className="w-full gap-[2.5px]" style={{ height: `${h}px` }}>
      {samples.map(({ sla, tip, pct }, i) => {
        const { ghostBg, topRgb, botRgb } = slaBarStyle(sla, rgbTop, rgbBot, ERR_RGB)
        if (!ghostBg && pct === 100) {
          return <div key={i} title={tip} className="rp-sla-full h-full flex-1 overflow-hidden"
            style={{ borderRadius, "--uptime-fill": colors[i] }} />
        }
        const background = ghostBg ? gradient(topRgb, botRgb, "0.96", "0.78") : colors[i]
        return (
          <div key={i} title={tip} className="flex h-full flex-1 items-end overflow-hidden" style={{ borderRadius, backgroundColor: ghostBg ?? "transparent" }}>
            <div className="w-full transition-transform duration-150 hover:scale-y-105" style={{ height: `${pct}%`, borderRadius, background }} />
          </div>
        )
      })}
    </Flow>
  )
}

// No telemetry samples exist for a disabled probe. All its marks have the
// same title and fill, and there is no latency series to synthesize.
function PlaceholderTrack({ count, label, rgb, sharp }: { count: number; label: string; rgb: string; sharp?: boolean }) {
  const mark = { borderRadius: sharp ? "1.5px" : "3px", backgroundColor: `rgba(${rgb},0.86)` }
  return (
    <Flow gap={0} className="w-full gap-[2.5px]" style={{ height: "10px" }}>
      {Array.from({ length: count }, (_, i) => <div key={i} title={label} className="h-full flex-1" style={mark} />)}
    </Flow>
  )
}

const ticks = Array.from({ length: 16 }, (_, i) => ({
  borderRadius: "1px", backgroundColor: "currentColor", opacity: 0.55 + (i / 16) * 0.45,
}))

function SparkArea({ samples, stroke, fillRgb, h = 28 }: { samples: Sample[]; stroke: string; fillRgb: string; h?: number }) {
  const w = 240, n = Math.max(2, samples.length)
  const pts = samples.map((b, i) => `${((i / (n - 1)) * w).toFixed(1)},${(h - (b.pct / 100) * (h - 4) - 2).toFixed(1)}`).join(" ")
  return spark(w, h, { width: "100%", height: h, className: "block" }, <>
      <polygon points={`0,${h} ${pts} ${w},${h}`} fill={`rgba(${fillRgb},0.14)`} />
      <polyline points={pts} fill="none" stroke={stroke} stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
  </>)
}

function DonutGauge({ pctVal, size = 44, stroke = 4, track, fill, fg, label }: { pctVal: number | null; size?: number; stroke?: number; track: string; fill: string; fg: string; label: string }) {
  const v = clampPct(pctVal), r = (size - stroke) / 2, c = 2 * Math.PI * r
  return (
    <Flow column gap={1}>
      <Flow gap={0} className="relative justify-center" style={{ width: size, height: size }}>
        <svg width={size} height={size} style={{ transform: "rotate(-90deg)" }} aria-hidden="true">
          <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={track} stroke-width={stroke} />
          <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={fill} stroke-width={stroke} stroke-linecap="round" stroke-dasharray={c.toFixed(1)} stroke-dashoffset={(c * (1 - v / 100)).toFixed(1)} />
        </svg>
        <span className="tnum absolute text-[10.5px] font-bold" style={{ color: fg }}>{pctVal === null ? "—" : `${v}%`}</span>
      </Flow>
      <span className="text-[10px] font-medium opacity-75" style={{ color: fg }}>{label}</span>
    </Flow>
  )
}

export type Card = {
  node: Node; skin: StudioSkinDef; showBilling: boolean; showCardRoutes?: boolean; showCardUnlocks?: boolean; showSla?: boolean; slaStripBars?: number
  targetCurrency: TargetCurrency; focusProbes?: FocusProbeItem[]; pushChecks?: PublicPushCheck[]; probeStripBars?: number; pushStripBars?: number
  probePlaceholder?: ProbePlaceholderConfig; onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
  onHoverEnter?: (node: Node, el: HTMLElement, clientY: number) => void
  onHoverLeave?: (nodeId: number, clientX: number, clientY: number, relatedTarget: EventTarget | null) => void
}

export const StudioNodeCard = memo(function StudioNodeCard(p: Card) {
  const { node, skin, showBilling, showCardRoutes = false, showCardUnlocks = false, showSla = true, slaStripBars = 30, targetCurrency, focusProbes, pushChecks, probeStripBars = 24, pushStripBars = 24, probePlaceholder, onOpen, onShare, onWarmDetail, onHoverEnter, onHoverLeave } = p
  const { lang } = useI18n()
  const en = lang.startsWith("en"), ja = lang.startsWith("ja")
  const { metrics: m } = node
  const dep = deployed(node), maint = isInMaintenance(node), down = dep && !node.online
  const base = baseOf(node), mUsed = monthUsage(node)
  const dimCls = down ? "opacity-35 blur-[2px]" : ""

  const fmtUp = (s: number) => {
    if (!en) return uptime(s)
    if (!s || s < 1) return "—"
    const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), mn = Math.floor((s % 3600) / 60)
    return d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h ${mn}m` : `${Math.max(1, mn)}m`
  }
  const fmtCycle = (b: string) => {
    if (!en) return cycleShort(b)
    const c = (b || "").toLowerCase()
    return c === "once" ? "once" : c === "yearly" || c === "annual" ? "yr" : c === "quarterly" ? "qtr" : c === "semiannually" || c === "halfyear" ? "6m" : "mo"
  }

  const cpu = m ? m.cpu : null, mem = m ? percent(m.mem_used, m.mem_total) : null, disk = m ? percent(m.disk_used, m.disk_total) : null
  const tPct = node.traffic_limit > 0 ? percent(mUsed, node.traffic_limit) : null
  const remPct = node.traffic_limit > 0 && tPct !== null ? clampPct(100 - tPct) : cpu !== null ? clampPct(100 - cpu) : null

  const dLeft = expiresIn(node), remVal = showBilling ? remainingValue(node, targetCurrency) : null
  const priceTag = showBilling && node.price > 0 ? `${money(node.price, node.currency)}/${fmtCycle(node.billing_cycle)}` : null
  const remTag = remVal !== null && remVal > 0 ? `${en ? "Rem" : "剩"} ${shortMoney(remVal, targetCurrency)}` : null
  const expTag = dLeft === null ? "∞" : dLeft < 0 ? (en ? "Expired" : "已到期") : (en ? `${dLeft}d` : `${dLeft}天`)
  const upTxt = node.online && m ? fmtUp(m.uptime) : maint ? (en ? "Maint" : "维护中") : down ? (en ? "Offline" : "离线") : (en ? "Pending" : "待接入")
  const stHex = node.online ? skin.okHex : maint ? "#38bdf8" : skin.offHex
  const stRgb = node.online ? skin.okRgb : maint ? "56,189,248" : skin.offRgb
  const failLbl = en ? "Fail" : ja ? "失敗率" : "请求失败率"

  const push0 = pushChecks?.[0], probe0 = !push0 ? focusProbes?.[0] : undefined, probe1 = push0 ? focusProbes?.[0] : focusProbes?.[1]
  const n1 = Math.max(12, Math.min(36, push0 ? pushStripBars : probeStripBars))
  const r1On = Boolean(push0 || probe0)
  const r1Name = push0?.name || probe0?.name || (en ? "Link Health" : ja ? "リンク監視" : "链路监控")
  const r1Ms = push0 ? (push0.last_ping_ms != null ? `${push0.last_ping_ms} ms` : push0.last_status === "ok" ? (en ? "OK" : "正常") : (en ? "Timeout" : ja ? "タイムアウト" : "超时"))
    : probe0 ? (probe0.latest_ms != null && probe0.latest_ms >= 0 ? `${probe0.latest_ms} ms` : (en ? "Offline" : ja ? "オフライン" : "离线")) : "—"
  const r1Loss = push0 ? `${failLbl} ${(push0.fail_rate_1h ?? 0).toFixed(1)}%` : probe0 ? `${failLbl} ${(probe0.fail_rate ?? 0).toFixed(1)}%` : (en ? "No data" : ja ? "データなし" : "无数据")
  // Fast metrics arrive more often than probe history and SLA windows.
  const r1Bars = useMemo(() => {
    if (!r1On) return []
    const rows = push0
      ? push0.samples?.slice(-n1).map(s => ({ ms: s.ping_ms ?? null, ok: s.ok }))
      : probe0?.bars
    return normalizeLatencySamples(rows ?? [], n1, lang, "local")
  }, [r1On, push0, probe0, n1, lang])

  const phOn = probePlaceholder?.probe_placeholder_enabled ?? true
  const phTitle = en ? "OpenAI API" : (probePlaceholder?.probe_placeholder_title?.trim() || "OpenAI 响应")
  const phLabel = en ? "Off" : (probePlaceholder?.probe_placeholder_label?.trim() || "关闭")
  const phTone = PH_TONES[probePlaceholder?.probe_placeholder_color || "red"] ?? { hex: skin.offHex, rgb: skin.offRgb }
  const r2Bound = Boolean(probe1), r2Show = r2Bound || phOn
  const r2Ok = Boolean(probe1 && probe1.latest_ms != null && probe1.latest_ms >= 0)
  const r2Name = probe1?.name || phTitle
  const r2Ms = r2Bound ? (r2Ok ? `${probe1!.latest_ms} ms` : (en ? "Timeout" : ja ? "タイムアウト" : "超时")) : ""
  const r2Fail = probe1?.fail_rate ?? 0
  const r2Right = r2Bound ? `${failLbl} ${r2Fail.toFixed(1)}%` : phLabel
  const r2RightHex = r2Bound && r2Fail >= 20 ? (skin.dark ? "#fbbf24" : "#d97706") : skin.okHex
  const n2 = Math.max(12, Math.min(36, probeStripBars))
  const r2Bars = useMemo(() => probe1 ? normalizeLatencySamples(probe1.bars ?? [], n2, lang) : null,
    [probe1, n2, lang])
  const r2Lat = r2Bound ? latencyGradientFor(probe1!.latest_ms, r2Ok, skin.barTopRgb, skin.barBotRgb, ERR_RGB, skin.dark) : null
  const r2Rgb = r2Lat ? r2Lat.topRgb : phTone.rgb, r2Hex = r2Lat ? r2Lat.hex : phTone.hex
  const slaVal = node.sla_30d ?? null
  const slaBars = useMemo(() => showSla ? buildSlaSamples(node.uptime_bars ?? undefined, slaStripBars, slaVal, lang) : [],
    [showSla, node.uptime_bars, slaStripBars, slaVal, lang])

  const telemetryBlock = () => {
    const md = skin.telMode
    const g1 = !r1On ? null : md === "m4" ? <BarSeries samples={r1Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={28} mode="bold" sharp={skin.sharp} />
      : md === "m5" ? <SparkArea samples={r1Bars} stroke={skin.accent} fillRgb={skin.barTopRgb} h={28} />
      : <BarSeries samples={r1Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={md === "m2" ? 34 : 32} mode="needle" wPx={md === "m2" ? 2.8 : md === "m1" ? 3 : 3.2} sharp={md === "m1" || md === "m2" ? skin.sharp : true} />
    const g2 = !r2Show ? null : !r2Bars ? <PlaceholderTrack count={n2} label={phLabel} rgb={r2Rgb} sharp={skin.sharp} />
      : md === "m2" || md === "m5" ? <BarSeries samples={r2Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={md === "m2" ? skin.glowRgb : null} h={md === "m2" ? 22 : 20} mode="needle" wPx={md === "m2" ? 2.6 : 2.5} sharp={skin.sharp} latColor />
      : <BarSeries samples={r2Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={md === "m7" ? 20 : 22} mode="bold" sharp={md === "m7" ? true : skin.sharp} latColor />
    const g3 = showSla && <SlaTrack samples={slaBars} rgbTop={skin.barTopRgb} rgbBot={skin.slaRgb} h={md === "m7" ? 11 : md === "m1" || md === "m2" || md === "m5" ? 14 : 13} sharp={md === "m7" ? true : skin.sharp} />

    const divider = { paddingTop: "7px", borderTop: `1px solid ${skin.rowBorder}` }
    const strip = (secondary: boolean) => {
      const color = secondary ? r2Hex : skin.accent
      const label = secondary ? r2Name : r1Name
      const ms = secondary ? r2Ms : r1Ms
      const shadow = secondary ? undefined : `0 0 6px ${color}`
      return (
        <Flow column align="stretch" gap={1.5} style={secondary && r1On ? divider : undefined}>
          <Flow split className="text-[10.5px]">
            <span className="flex min-w-0 items-center gap-1.5">
              <span className="size-[6px] shrink-0 rounded-full" style={{ backgroundColor: color, boxShadow: shadow }} />
              <span className="truncate font-semibold" style={{ color: skin.fg }} title={label}>{label}</span>
              {ms && <span className="tnum shrink-0 font-bold" style={{ color }}>{ms}</span>}
            </span>
            {secondary && !r2Bound
              ? <span className="tnum shrink-0 px-2 py-px text-[9.5px] font-bold" style={{ borderRadius: skin.sharp ? "3px" : "999px", backgroundColor: `rgba(${r2Rgb},0.14)`, color, border: `1px solid rgba(${r2Rgb},0.3)` }}>{phLabel}</span>
              : <span className="tnum shrink-0 text-[10px]" style={{ color: secondary ? r2RightHex : skin.okHex }}>{secondary ? r2Right : r1Loss}</span>}
          </Flow>
          {secondary ? g2 : g1}
        </Flow>
      )
    }
    return (
      <Flow column align="stretch">
        {r1On && strip(false)}
        {r2Show && strip(true)}
        {showSla && (
          <Flow column align="stretch" gap={1.5} style={r1On || r2Show ? divider : undefined}>
            <Flow split className="text-[10.5px]">
              <span className="flex items-center gap-1.5"><span className="size-[6px] shrink-0 rounded-full" style={{ backgroundColor: skin.slaHex }} /><span className="font-semibold" style={{ color: skin.fg }}>{en ? "30d Uptime" : "30 天在线率"}</span></span>
              <span className="tnum font-bold" style={{ color: skin.slaHex }}>{slaVal != null ? `${slaVal.toFixed(2)}%` : "—"}</span>
            </Flow>
            {g3}
          </Flow>
        )}
      </Flow>
    )
  }

  const shareEl = <Action title={en ? "Share node card" : "生成节点卡片分享"} aria-label={en ? "Share node" : "分享节点"} onClick={(e) => { e.stopPropagation(); onShare(node) }} className="rp-share inline-flex size-6 items-center justify-center rounded-md transition-opacity" style={{ color: skin.muted }}><IconShare className="size-3.5" /></Action>
  const chipRad = skin.sharp ? "3px" : "6px"
  const footBilling = showBilling ? (
    <Flow split className="tnum mt-auto pt-2 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}` }}>
      <Flow wrap gap={1.5}>
        {priceTag && <span className="px-1.5 py-0.5" style={{ borderRadius: chipRad, backgroundColor: skin.subBg, color: skin.muted }}>{priceTag}</span>}
        {remTag && <span className="px-1.5 py-0.5 font-bold" style={{ borderRadius: chipRad, backgroundColor: `rgba(${skin.okRgb},0.13)`, color: skin.okHex }}>{remTag}</span>}
      </Flow>
      <span className="shrink-0 px-1.5 py-0.5" style={{ borderRadius: chipRad, backgroundColor: skin.subBg, color: skin.fg }}>{expTag}</span>
    </Flow>
  ) : null

  const downMask = down ? (
    <Flow gap={0} className="pointer-events-none absolute inset-0 justify-center">
      <span className="rounded-full px-3 py-1 text-xs font-semibold" style={{ backgroundColor: skin.dark ? "rgba(0,0,0,0.75)" : "rgba(255,255,255,0.88)", color: maint ? "#38bdf8" : skin.offHex, border: `1px solid ${maint ? "rgba(56,189,248,0.4)" : `rgba(${skin.offRgb},0.4)`}` }}>
        {maint ? muteRemainingText(node.mute_until) : (en ? "Offline" : ja ? "オフライン" : "节点离线")}
      </span>
    </Flow>
  ) : null

  const baseStyle: Record<string, string | undefined> = {
    background: skin.cardBg, color: skin.fg, border: `1px solid ${skin.border}`, borderTopColor: skin.topHighlight ?? undefined,
    borderRadius: skin.sharp ? "10px" : skin.glass ? "22px" : "16px",
    backdropFilter: skin.glass ? "blur(22px)" : undefined, WebkitBackdropFilter: skin.glass ? "blur(22px)" : undefined,
    boxShadow: "var(--rp-panel-shadow)",
  }

  const cardEvents = {
    role: "button" as const, tabIndex: 0, "data-skin-fx": skin.id, "data-skin-tone": skin.dark ? "dark" : "light",
    onMouseEnter: (e: MouseEvent) => { onWarmDetail(); onHoverEnter?.(node, e.currentTarget as HTMLElement, e.clientY) },
    onMouseMove: (e: MouseEvent) => onHoverEnter?.(node, e.currentTarget as HTMLElement, e.clientY),
    onMouseLeave: (e: MouseEvent) => onHoverLeave?.(node.id, e.clientX, e.clientY, e.relatedTarget),
    onClick: () => { onHoverLeave?.(node.id, -9999, -9999, null); onOpen(node.id) },
    onKeyDown: (e: KeyboardEvent) => { if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); onOpen(node.id) } },
  }

  const routesBlock = m && (showCardRoutes || showCardUnlocks) ? <RouteUnlockPills routes={showCardRoutes ? m.routes : undefined} unlocks={showCardUnlocks ? m.unlocks : undefined} compact /> : null
  const notes = <><RemarkPills node={node} />{routesBlock}</>
  const flag = <CountryFlag code={node.country} />
  const heading = (className: string) => <h3 className={className} style={{ color: skin.fg }}>{node.name}</h3>
  const identity = (titleClass: string, detail: ComponentChildren) => <>
    {flag}
    <FlexItem>
      <Flow gap={1.5}>{heading(titleClass)}{m?.temp && <TempBadge temp={m.temp} />}</Flow>
      {detail}
    </FlexItem>
  </>

  const meter = (value: number | null, color: string, track: string, fill = "h-full") => (
    <div className={track} style={{ backgroundColor: skin.trackBg }}>
      <div className={fill} style={{ width: `${Math.max(4, value ?? 0)}%`, backgroundColor: color }} />
    </div>
  )

  type Gauge = [label: string, value: number | null, color: string]
  const gauges = (language: "short" | "local" | "zh" = "short", diskColor = "#94a3b8", last?: Gauge): Gauge[] => {
    const translated = language === "zh" || (language === "local" && !en)
    const rows: Gauge[] = [
      ["CPU", cpu, skin.okHex],
      [translated ? "内存" : "MEM", mem, skin.accent],
      [translated ? "磁盘" : language === "local" ? "DISK" : "DSK", disk, diskColor],
    ]
    if (last) rows.push(last)
    return rows
  }
  const sideTelemetry = (className = "min-w-0 md:border-l md:pl-5") => (
    <div className={cn(className, dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
  )
  const design = skin.arch
  if (design === "estuary" || design === "meridian" || design === "parallax" || design === "folio" || design === "canopy") {
    const metrics = [
      { label: "CPU", value: cpu },
      { label: en ? "Memory" : ja ? "メモリ" : "内存", value: mem },
      { label: en ? "Disk" : ja ? "ディスク" : "磁盘", value: disk },
      { label: en ? "Traffic" : ja ? "通信量" : "流量", value: tPct },
    ]
    return (
      <article {...cardEvents} className={cn("rp-edition group", "rp-" + design)}>
        <EditionPanel
          design={design} node={node} metrics={metrics} language={lang}
          activity={upTxt} stateColor={stHex} dim={down} monthly={mUsed} base={base}
          share={shareEl} routes={routesBlock} telemetry={telemetryBlock()}
          billing={footBilling} mask={downMask}
        />
      </article>
    )
  }

  const surface = (layout: string, body: ComponentChildren, style = baseStyle) => (
    <article {...cardEvents} style={style} className={cn(
      "group relative flex-1 min-w-0 cursor-pointer select-none hover:-translate-y-0.5",
      design === "mclaren-mono-2col" ? "transition-all duration-300" : "transition-transform duration-150",
      layout,
    )}>{body}</article>
  )

  if (skin.arch === "blade-wide") {
    const rDays = trafficResetCountdown(node.traffic_reset_day)
    const resetText = en ? (rDays !== null ? `Reset ${rDays}d` : "Monthly") : (rDays !== null ? `${rDays}天重置` : "月度重置")
    return surface("flex flex-col gap-3 p-4", <>
      <Flow split>
        <Flow shrinkable gap={2.5}>
          {identity("truncate text-[15px] font-bold tracking-tight",
            <Flow gap={1.5} className="tnum text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"}</span>{node.virt && node.virt !== "none" && <span>· {node.virt.toUpperCase()}</span>}<span>· {node.cpu_cores}C</span><EdgeTelemetryPills node={node} /></Flow>,
          )}
        </Flow>
        <Flow fixed gap={1}>{shareEl}<span className="tnum inline-flex items-center gap-1.5 px-2.5 py-0.5 text-[10.5px] font-semibold" style={{ borderRadius: skin.sharp ? "4px" : "999px", backgroundColor: `rgba(${stRgb},0.13)`, color: stHex, border: `1px solid rgba(${stRgb},0.3)` }}><span className="size-1.5 rounded-full" style={{ backgroundColor: stHex }} />{upTxt}</span></Flow>
      </Flow>
      {notes}
      <Tracks gap={4} className={cn("grid-cols-1 md:grid-cols-[1fr_1.42fr]", dimCls)}>
        <Flow column split align="stretch" gap={2.5} className="p-3" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, borderRadius: skin.sharp ? "4px" : "12px" }}>
          <div>
            <Flow split align="stretch" gap={0} className="text-[10px]" style={{ color: skin.muted }}><span>{node.traffic_limit > 0 ? (en ? "Monthly Quota" : "月流量余量") : (en ? "CPU Headroom" : "算力余量")}</span><span className="tnum">{node.traffic_limit > 0 ? resetText : `${node.cpu_cores}${en ? "C" : " 核"}`}</span></Flow>
            <div className="tnum mt-1 text-[26px] font-extrabold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</div>
            <div className="mt-2 h-[5px] w-full overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full transition-all duration-300" style={{ width: `${Math.max(4, remPct ?? 0)}%`, backgroundColor: skin.accent, boxShadow: `0 0 8px ${skin.accent}` }} /></div>
          </div>
          <Tiles columns={3} className="tnum">
            {gauges("local").map(([k, v]) => <div key={k}><div className="text-[9.5px]" style={{ color: skin.muted }}>{k}</div><div className="text-[13px] font-bold">{pctText(v)}</div></div>)}
          </Tiles>
          <Flow split gap={0} className="tnum pt-1.5 text-[10.5px]" style={{ borderTop: `1px solid ${skin.rowBorder}` }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span style={{ color: skin.accent }}>↑ {m ? rate(m.net_tx) : "—"}</span></Flow>
        </Flow>
        <Flow column align="stretch" gap={0} className="justify-center">{telemetryBlock()}</Flow>
      </Tracks>
      {footBilling}{downMask}
    </>)
  }

  if (skin.arch === "terminal-hud") {
    return surface("flex flex-col gap-2.5 p-3.5 font-mono", <>
      <Flow split className="pb-2" style={{ borderBottom: `1px dashed ${skin.border}` }}>
        <Flow shrinkable gap={1.5}><span style={{ color: skin.accent }}>&gt;</span>{flag}{heading("truncate text-[13px] font-bold")}<span className="text-[9.5px]" style={{ color: skin.muted }}>[{node.cpu_cores}C]</span></Flow>
        <Flow fixed gap={1}>{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>[{node.online ? `OK ${upTxt}` : upTxt}]</span></Flow>
      </Flow>
      {notes}
      <Flow numeric column align="stretch" className={cn("rounded-[4px] p-2.5 text-[10px]", dimCls)} style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, color: skin.fg }}>
        <Tiles gap={0} className="gap-x-3 gap-y-2">
          {([["CPU", cpu, false], ["MEM", mem, false], ["DSK", disk, false], ["REM", remPct, true]] as [string, number | null, boolean][]).map(([k, v, isRem]) => {
            const c = clampPct(v), crit = !isRem && c >= 90, warn = !isRem && c >= 75
            const bg = crit ? "linear-gradient(90deg, rgba(251,113,133,0.42) 0%, #fb7185 68%, #ffe4e6 100%)" : warn ? "linear-gradient(90deg, rgba(251,191,36,0.40) 0%, #fbbf24 68%, #fef3c7 100%)" : isRem ? (skin.dark ? `linear-gradient(90deg, rgba(${skin.okRgb},0.30) 0%, rgba(${skin.okRgb},0.86) 68%, #ecfdf5 100%)` : `linear-gradient(90deg, rgba(${skin.okRgb},0.55) 0%, ${skin.okHex} 100%)`) : (skin.dark ? `linear-gradient(90deg, rgba(${skin.barBotRgb},0.30) 0%, rgba(${skin.barTopRgb},0.88) 68%, #ffffff 100%)` : `linear-gradient(90deg, rgba(${skin.barBotRgb},0.55) 0%, rgb(${skin.barTopRgb}) 100%)`)
            const glow = !skin.dark ? "none" : crit ? "0 0 10px rgba(251,113,133,0.52)" : warn ? "0 0 10px rgba(251,191,36,0.45)" : `0 0 10px rgba(${isRem ? skin.okRgb : skin.barTopRgb},0.46)`
            return (
              <Tracks key={k} gap={1.5} align="center" className="grid-cols-[26px_1fr_28px]">
                <span className="font-semibold tracking-wider" style={{ color: skin.muted }}>{k}</span>
                <div className="relative h-[6px] overflow-hidden rounded-[2px]" style={{ backgroundColor: skin.trackBg, boxShadow: skin.dark ? "inset 0 1px 2px rgba(0,0,0,0.55)" : "inset 0 1px 2px rgba(15,23,42,0.12)" }}>
                  {c > 0 && <div className="relative h-full rounded-[2px] transition-all duration-300" style={{ width: `${Math.max(5, c)}%`, background: bg, boxShadow: glow }}>{skin.dark && <span aria-hidden="true" className="absolute inset-y-0 right-0 w-[2px]" style={{ backgroundColor: "#ffffff", boxShadow: "0 0 6px #ffffff" }} />}</div>}
                </div>
                <span className="text-right font-bold" style={{ color: skin.fg }}>{v !== null ? `${c}%` : "—"}</span>
              </Tracks>
            )
          })}
        </Tiles>
        <Flow split gap={0} className="pt-1.5 text-[10px]" style={{ borderTop: `1px dashed ${skin.rowBorder}`, color: skin.muted }}><span>RX {m ? rate(m.net_rx) : "—"} · TX {m ? rate(m.net_tx) : "—"}</span><span>MO {compactBytes(mUsed, base)}</span></Flow>
      </Flow>
      <div className={dimCls}>{telemetryBlock()}</div>
      {footBilling}{downMask}
    </>)
  }

  if (skin.arch === "compact-4col") {
    return surface("flex flex-col gap-2 p-3.5", <>
      <Flow split gap={1.5}>
        <Flow shrinkable gap={1.5}>{flag}{heading("truncate text-[13px] font-bold")}</Flow>
        <Flow fixed gap={0.5}>{shareEl}<span className="tnum text-[9.5px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Flow>
      </Flow>
      {routesBlock}
      <Flow numeric split align="baseline" className={cn("rounded-[9px] px-2.5 py-1.5", dimCls)} style={{ backgroundColor: skin.subBg }}>
        <Flow align="baseline" gap={1}><span className="text-[18px] font-bold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</span><span className="text-[9.5px]" style={{ color: skin.muted }}>{en ? "REM" : "余量"}</span></Flow>
        <div className="text-[10px]" style={{ color: skin.muted }}>C{cpu !== null ? Math.round(cpu) : "—"} M{mem !== null ? Math.round(mem) : "—"} D{disk !== null ? Math.round(disk) : "—"}</div>
      </Flow>
      <div className={dimCls}>{telemetryBlock()}</div>
      <Flow split gap={0} className="tnum mt-auto pt-1.5 text-[9.5px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}>
        <span>↓{m ? rate(m.net_rx) : "—"}</span>
        {showBilling && <span className="font-semibold" style={{ color: skin.okHex }}>{remTag ?? priceTag ?? expTag}</span>}
      </Flow>
      {downMask}
    </>)
  }

  if (skin.arch === "segmented-16") {
    const unlit = { borderRadius: "1px", backgroundColor: skin.trackBg }
    return surface("flex flex-col gap-2.5 p-4", <>
      <Flow split className="pb-2" style={{ borderBottom: `1px solid ${skin.rowBorder}` }}>
        <Flow shrinkable>
          {identity("truncate text-[14px] font-bold tracking-tight",
            <div className="tnum text-[10px]" style={{ color: skin.muted }}>{node.os ? distroShort(node.os) : (en ? "Pending" : "等待上报")} · {node.cpu_cores}C · {en ? "Mo" : "月"} {compactBytes(mUsed, base)}</div>,
          )}
        </Flow>
        <Flow fixed gap={1}>{shareEl}<span className="tnum text-[10px] font-bold" style={{ color: stHex }}>● {upTxt}</span></Flow>
      </Flow>
      {notes}
      <Flow numeric column align="stretch" className={dimCls}>
        {gauges("short", "#0284c7", ["REM", remPct, skin.accent]).map(([k, v, col]) => {
          const lit = v === null ? 0 : Math.round((clampPct(v) / 100) * 16)
          return (
            <Tracks key={k} gap={2} align="center" className="grid-cols-[30px_1fr_34px] text-[10px]">
              <span className="font-semibold" style={{ color: skin.muted }}>{k}</span>
              <div className="grid grid-cols-16 gap-[2px]" style={{ color: col }}>
                {ticks.map((style, idx) => <span key={idx} className="h-[7px]" style={idx < lit ? style : unlit} />)}
              </div>
              <span className="text-right font-bold" style={{ color: skin.fg }}>{pctText(v)}</span>
            </Tracks>
          )
        })}
      </Flow>
      <Flow split gap={0} className="tnum py-1 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}><span>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span></Flow>
      <div className={dimCls}>{telemetryBlock()}</div>
      {footBilling}{downMask}
    </>, { ...baseStyle, borderTopWidth: skin.topHighlight ? "2px" : "1px" })
  }

  if (skin.arch === "raycast-2col") {
    return surface("grid grid-cols-1 gap-4 p-4 md:grid-cols-[0.95fr_1.25fr]", <>
      <Flow shrinkable column split align="stretch" gap={2.5}>
        <div>
          <Flow split>
            <Flow shrinkable>{flag}{heading("truncate text-[14.5px] font-bold tracking-tight")}</Flow>
            <Flow fixed gap={1}>{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Flow>
          </Flow>
          <div className="tnum mt-0.5 text-[10px]" style={{ color: skin.muted }}>{node.os ? distroShort(node.os) : "等待上报"} · {node.cpu_cores}C</div>
          <div className="mt-1">{notes}</div>
        </div>
        <div className={cn("tnum rounded-[11px] p-2.5", dimCls)} style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}` }}>
          <Flow split align="baseline" gap={0}><span className="text-[10px]" style={{ color: skin.muted }}>{node.traffic_limit > 0 ? (en ? "Monthly Quota" : "月流量余量") : (en ? "Headroom" : "可用余量")}</span><span className="text-[20px] font-bold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</span></Flow>
          <Tiles columns={3} className="mt-2 text-[10px]">
            {gauges().map(([k, v]) => <div key={k}><span style={{ color: skin.muted }}>{k} </span><strong style={{ color: skin.fg }}>{pctText(v)}</strong></div>)}
          </Tiles>
          <Flow split gap={0} className="mt-1.5 pt-1.5 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span><span>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span></Flow>
        </div>
        {footBilling}
      </Flow>
      {sideTelemetry("flex min-w-0 flex-col justify-center md:border-l md:pl-4")}
      {downMask}
    </>)
  }

  if (skin.arch === "tailscale-wide") {
    const rail = skin.id === "s396" ? { borderLeft: skin.dark ? "3px solid rgba(248,250,252,0.52)" : "3px solid rgba(24,24,27,0.42)" } : skin.id === "s495" ? { borderLeft: `3px solid ${skin.accent}` } : {}
    return surface("grid grid-cols-1 items-center gap-4 px-5 py-3.5 lg:grid-cols-[1.1fr_1.15fr_1.45fr]", <>
      <Flow shrinkable column align="stretch" gap={1.5}>
        <Flow split>
          <Flow shrinkable gap={2.5}>{flag}{heading("truncate text-[15px] font-bold tracking-tight")}<span className="tnum shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.13)`, color: stHex }}>● {upTxt}</span></Flow>
          {shareEl}
        </Flow>
        <Flow wrap className="tnum text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"} · {node.cpu_cores}C</span>{priceTag && <span>{priceTag}</span>}{remTag && <strong style={{ color: skin.okHex }}>{remTag}</strong>}{showBilling && <span>{expTag}</span>}</Flow>
        {notes}
      </Flow>
      <Flow numeric column align="stretch" className={dimCls}>
        <Tiles columns={4}>
          {gauges("short", "#94a3b8", ["REM", remPct, skin.accent]).map(([k, v, c]) => (
            <div key={k} className="px-2 py-1.5" style={{ backgroundColor: skin.subBg, borderRadius: skin.sharp ? "3px" : "8px", border: `1px solid ${skin.rowBorder}` }}>
              <div className="text-[9.5px]" style={{ color: skin.muted }}>{k}</div>
              <div className="mt-0.5 text-[13px] font-bold" style={{ color: skin.fg }}>{pctText(v)}</div>
              {meter(v, c, "mt-1 h-[3px] overflow-hidden rounded-full")}
            </div>
          ))}
        </Tiles>
        <Flow split gap={0} className="text-[10.5px]" style={{ color: skin.muted }}><span>↓ {m ? rate(m.net_rx) : "—"} · ↑ {m ? rate(m.net_tx) : "—"}</span><span>{en ? "Mo" : "月用"} {compactBytes(mUsed, base)}</span></Flow>
      </Flow>
      {sideTelemetry("min-w-0 lg:border-l lg:pl-4")}
      {downMask}
    </>, { ...baseStyle, ...rail })
  }

  const iso = (node.country || "GL").toUpperCase().slice(0, 2)
  const heroGrad = `linear-gradient(135deg, ${skin.dark ? "#ffffff" : skin.fg} 0%, rgb(${skin.barTopRgb}) 100%)`
  const barGrad = `linear-gradient(90deg, rgb(${skin.barTopRgb}) 0%, rgb(${skin.barBotRgb}) 100%)`
  const quietFoot = showBilling ? (
    <Flow split gap={0} className="tnum mt-auto pt-2 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}>
      <Flow>{priceTag && <span>{priceTag}</span>}{priceTag && remTag && <span className="opacity-35">/</span>}{remTag && <span className="font-bold" style={{ color: skin.okHex }}>{remTag}</span>}</Flow>
      <span>{expTag}</span>
    </Flow>
  ) : null
  if (skin.arch === "flighty-pass") {
    return surface("flex flex-col overflow-hidden", <>
      <div className="px-4 py-3" style={{ background: skin.dark ? "linear-gradient(135deg,#1d212b 0%,#14171f 100%)" : "linear-gradient(135deg,#eef2f7 0%,#e5ebf3 100%)", borderBottom: `1px solid ${skin.rowBorder}` }}>
        <Flow split>
          <Flow align="baseline"><span className="tnum text-[20px] font-extrabold leading-none tracking-wider" style={{ color: skin.fg }}>{iso}</span><span className="tnum text-[9.5px] tracking-widest" style={{ color: skin.muted }}>RP-{String(node.id).padStart(2, "0")} · {node.cpu_cores}C</span></Flow>
          <Flow fixed gap={1}>{shareEl}<span className="tnum text-[9.5px] font-bold tracking-wider" style={{ color: stHex }}>● {down ? "OFFLINE" : "ON TIME"}</span></Flow>
        </Flow>
        <Flow split className="mt-1.5">{heading("truncate text-[13.5px] font-bold")}<span className="tnum shrink-0 text-[9.5px]" style={{ color: skin.muted }}>{upTxt}</span></Flow>
      </div>
      <Flow gap={2.5} column align="stretch" className={cn("px-4 pt-3 pb-2", dimCls)}>
        {notes}
        <Flow gap={3}>
          <div><div className="tnum text-[8.5px] tracking-widest" style={{ color: skin.muted }}>RESERVE</div><div className="tnum text-[23px] font-extrabold leading-tight" style={{ backgroundImage: heroGrad, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</div></div>
          <FlexItem grow>
            <Flow split gap={0} className="tnum mb-1 text-[9px]" style={{ color: skin.muted }}><span>HOME</span><span className="font-bold" style={{ color: skin.accent }}>↓{m ? rate(m.net_rx) : "—"}</span><span>{iso}</span></Flow>
            <div className="h-[3px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(5, remPct ?? 0)}%`, background: barGrad }} /></div>
          </FlexItem>
        </Flow>
        <Tiles columns={4} gap={1.5} className="tnum text-[9.8px]" style={{ color: skin.muted }}>
          <div>CPU <strong style={{ color: skin.fg }}>{pctText(cpu)}</strong></div><div>MEM <strong style={{ color: skin.fg }}>{pctText(mem)}</strong></div><div>DSK <strong style={{ color: skin.fg }}>{pctText(disk)}</strong></div><div className="text-right">{compactBytes(mUsed, base)}</div>
        </Tiles>
      </Flow>
      <Flow gap={0} className="relative h-[14px]">
        <span className="absolute -left-[7px] h-[14px] w-[14px] rounded-full" style={{ backgroundColor: skin.pageBg, borderRight: `1px solid ${skin.border}` }} />
        <div className="mx-3 w-full border-t border-dashed" style={{ borderColor: skin.rowBorder }} />
        <span className="absolute -right-[7px] h-[14px] w-[14px] rounded-full" style={{ backgroundColor: skin.pageBg, borderLeft: `1px solid ${skin.border}` }} />
      </Flow>
      <div className={cn("flex flex-1 flex-col gap-2.5 px-4 pt-1.5 pb-3.5", dimCls)}>{telemetryBlock()}{quietFoot}</div>
      {downMask}
    </>, { ...baseStyle, borderRadius: "18px" })
  }

  if (skin.arch === "border-beam-2col") {
    return surface("flex rounded-[18px] p-px", <>
      <FlexItem grow className="grid grid-cols-1 items-center gap-5 rounded-[17px] p-5 md:grid-cols-[0.95fr_1.25fr]" style={{ background: skin.cardBg }}>
        <Flow column align="stretch" gap={3}>
          <Flow split>
            <Flow shrinkable><span className="tnum shrink-0 rounded-[4px] px-1.5 py-0.5 text-[9.5px] font-bold tracking-wider" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.border}`, color: skin.fg }}>{iso}</span>{heading("truncate text-[15px] font-bold tracking-tight")}</Flow>
            <Flow fixed gap={1}>{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Flow>
          </Flow>
          {notes}
          <div className={cn("flex items-baseline justify-between", dimCls)}>
            <Flow align="baseline" gap={1.5}><span className="tnum text-[28px] font-bold leading-none" style={{ backgroundImage: heroGrad, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</span><span className="tnum text-[9.5px]" style={{ color: skin.muted }}>QUOTA</span></Flow>
            <span className="tnum text-[10px]" style={{ color: skin.muted }}>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span>
          </div>
          <Flow numeric gap={1.5} column align="stretch" className={dimCls}>
            {gauges().map(([k, v]) => (
              <Tracks key={k} gap={2} align="center" className="grid-cols-[30px_1fr_32px] text-[9.8px]">
                <span style={{ color: skin.muted }}>{k}</span>
                <div className="h-[2.5px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(4, v ?? 0)}%`, background: skin.dark ? "linear-gradient(90deg,#94a3b8,#f8fafc)" : barGrad }} /></div>
                <span className="text-right font-semibold" style={{ color: skin.fg }}>{pctText(v)}</span>
              </Tracks>
            ))}
          </Flow>
          {quietFoot}
        </Flow>
        {sideTelemetry()}
      </FlexItem>
      {downMask}
    </>, { background: skin.dark ? "linear-gradient(135deg, rgba(255,255,255,0.28) 0%, rgba(255,255,255,0.06) 35%, rgba(255,255,255,0.04) 70%, rgba(148,163,184,0.22) 100%)" : "linear-gradient(135deg, rgba(15,23,42,0.16) 0%, rgba(15,23,42,0.06) 45%, rgba(14,165,233,0.18) 100%)", boxShadow: skin.dark ? "0 22px 44px -18px rgba(0,0,0,0.8)" : "0 10px 26px -14px rgba(15,23,42,0.12)", color: skin.fg })
  }

  if (skin.arch === "linear-cycle-2col") {
    return surface("grid grid-cols-1 items-center gap-5 p-5 md:grid-cols-[1fr_1.25fr]", <>
      <Flow column align="stretch" gap={3}>
        <Flow split>
          <Flow shrinkable gap={2.5}>
            <DonutGauge pctVal={remPct} size={36} stroke={2.8} track={skin.trackBg} fill={skin.accent} fg={skin.fg} label="" />
            <FlexItem>{heading("truncate text-[14.5px] font-bold tracking-tight")}<div className="tnum text-[9.5px]" style={{ color: skin.muted }}>{iso} · {node.cpu_cores}C · {en ? "Mo" : "月"} {compactBytes(mUsed, base)}</div></FlexItem>
          </Flow>
          <Flow fixed gap={1}>{shareEl}<span className="tnum text-[9.5px] font-semibold" style={{ color: stHex }}>{upTxt}</span></Flow>
        </Flow>
        {notes}
        <Flow numeric gap={1.5} column align="stretch" className={cn("text-[9.8px]", dimCls)}>
          {gauges().map(([k, v, c]) => (
            <Tracks key={k} gap={2} align="center" className="grid-cols-[28px_1fr_30px]">
              <span style={{ color: skin.muted }}>{k}</span>
              {meter(v, c, "h-[2.5px] overflow-hidden rounded-full")}
              <strong className="text-right" style={{ color: skin.fg }}>{pctText(v)}</strong>
            </Tracks>
          ))}
        </Flow>
        {quietFoot}
      </Flow>
      {sideTelemetry()}
      {downMask}
    </>, { ...baseStyle, borderRadius: "16px" })
  }

  if (skin.arch === "mclaren-mono-2col") {
    const shadow = skin.dark ? "inset 0 1px 0 rgba(255,255,255,0.18), 0 22px 54px -28px rgba(0,0,0,0.92)" : "inset 0 1px 0 rgba(255,255,255,0.98), 0 2px 6px rgba(15,23,42,0.04), 0 22px 48px -28px rgba(15,23,42,0.16)"
    const metal = skin.dark ? "linear-gradient(180deg, #ffffff 0%, #d2d6e0 58%, #7c8394 100%)" : "linear-gradient(180deg, #111318 0%, #3d4350 70%, #6c7382 100%)"
    const dot = skin.dark ? "rgba(255,255,255,0.075)" : "rgba(15,23,42,0.065)"
    return surface("grid grid-cols-1 items-center gap-5 overflow-hidden p-5 md:grid-cols-[1.02fr_1.18fr]", <>
      <div aria-hidden="true" className="pointer-events-none absolute top-0 right-0 h-28 w-40" style={{ backgroundImage: `radial-gradient(${dot} 1.2px, transparent 1.2px)`, backgroundSize: "10px 10px", WebkitMaskImage: "radial-gradient(circle at 100% 0%, #000 18%, transparent 74%)", maskImage: "radial-gradient(circle at 100% 0%, #000 18%, transparent 74%)" }} />
      <Flow column align="stretch" gap={3} className="relative z-10">
        <Flow split align="start">
          <Flow shrinkable gap={2.5}>
            {identity("truncate text-[14.5px] font-semibold tracking-[-0.02em]",
              <Flow gap={1.5} className="tnum mt-0.5 text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : (en ? "Pending" : "等待上报")}</span><span className="opacity-40">·</span><span>{node.cpu_cores}C</span><span className="opacity-40">·</span><span>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span></Flow>,
            )}
          </Flow>
          <Flow fixed gap={1}>{shareEl}<span className="tnum inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.12)`, color: stHex, border: `1px solid rgba(${stRgb},0.26)` }}><span className="size-1.5 rounded-full" style={{ backgroundColor: stHex }} />{upTxt}</span></Flow>
        </Flow>
        <Flow split align="end" gap={3} className="pt-0.5">
          <div>
            <div className="font-mono text-[9.5px] font-semibold uppercase tracking-[0.08em]" style={{ color: skin.muted }}>{node.traffic_limit > 0 ? (en ? "QUOTA RESERVE" : "月流量余量") : (en ? "HEADROOM" : "算力余量")}</div>
            <div className="tnum mt-0.5 text-[30px] font-bold leading-none tracking-[-0.04em]" style={{ backgroundImage: metal, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</div>
          </div>
          <Flow column align="end" gap={0.5} className="tnum text-[10.5px] font-medium" style={{ color: skin.muted }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span></Flow>
        </Flow>
        <Tracks numeric gap={2} className={cn("grid-cols-3", dimCls)}>
          {gauges("local", skin.dark ? "#a78bfa" : "#6366f1").map(([lbl, v, col]) => (
            <div key={lbl} className="rounded-[12px] px-2.5 py-2" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}` }}>
              <Flow split align="baseline" gap={1}><span className="font-mono text-[9.5px] font-medium" style={{ color: skin.muted }}>{lbl}</span><strong className="text-[12.5px] font-semibold tracking-[-0.02em]" style={{ color: skin.fg }}>{pctText(v)}</strong></Flow>
              {meter(v, col, "mt-1.5 h-[3.5px] w-full overflow-hidden rounded-full", "h-full rounded-full transition-all duration-300")}
            </div>
          ))}
        </Tracks>
        {notes}{quietFoot}
      </Flow>
      {sideTelemetry("relative z-10 min-w-0 md:border-l md:pl-5")}
      {downMask}
    </>, { ...baseStyle, borderRadius: "22px", boxShadow: shadow })
  }

  return surface("flex flex-col gap-2.5 p-4", <>
    <Flow split>
      <Flow shrinkable>
        {identity("truncate text-[14px] font-bold",
          <Flow gap={1} className="tnum text-[10px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"}</span>{node.virt && node.virt !== "none" && <span>· {node.virt.toUpperCase()}</span>}<span>· {node.cpu_cores}C</span><WorkloadBadges node={node} /><EdgeTelemetryPills node={node} /></Flow>,
        )}
      </Flow>
      <Flow fixed gap={1}>{shareEl}<span className="tnum inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.13)`, color: stHex, border: `1px solid rgba(${stRgb},0.28)` }}>● {upTxt}</span></Flow>
    </Flow>
    {notes}
    <Flow gap={2.5} column align="stretch" className={dimCls}>
      {skin.arch === "capsule-rings" ? (
        <Tiles columns={4} gap={1.5}>
          {gauges("local", "#8b5cf6", [en ? "NET" : "流量", tPct, "#f59e0b"]).map(([lbl, v, fill]) => (
            <div key={lbl} className="rounded-[11px] py-1.5" style={{ backgroundColor: skin.subBg }}><DonutGauge pctVal={v} track={skin.trackBg} fill={fill} fg={skin.fg} label={lbl} /></div>
          ))}
        </Tiles>
      ) : (
        <Tiles gap={1.5} className="tnum">
          {gauges("zh", "#8b5cf6", ["剩余", remPct, skin.accent]).map(([k, v, c]) => (
            <div key={k} className="rounded-[9px] px-2.5 py-1.5" style={{ backgroundColor: skin.subBg }}>
              <Flow split align="stretch" gap={0} className="mb-1 text-[10px]"><span style={{ color: skin.muted }}>{k}</span><strong style={{ color: skin.fg }}>{pctText(v)}</strong></Flow>
              {meter(v, c, "h-[4.5px] overflow-hidden rounded-full", "h-full rounded-full")}
            </div>
          ))}
        </Tiles>
      )}
      <Tiles className="tnum text-[10.5px] font-semibold">
        <Flow split gap={0} className="rounded-full px-2.5 py-1" style={{ backgroundColor: `rgba(${skin.okRgb},0.10)`, border: `1px solid rgba(${skin.okRgb},0.22)`, color: skin.okHex }}><span>↓</span><span className="truncate">{m ? rate(m.net_rx) : "—"}</span></Flow>
        <Flow split gap={0} className="rounded-full px-2.5 py-1" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, color: skin.fg }}><span>↑</span><span className="truncate">{m ? rate(m.net_tx) : "—"}</span></Flow>
      </Tiles>
      {telemetryBlock()}
    </Flow>
    {footBilling}{downMask}
  </>)
})
