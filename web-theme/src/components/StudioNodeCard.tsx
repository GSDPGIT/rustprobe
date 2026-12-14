import { Cluster, Row, Split, Tiles } from "@/components/Layout"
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

function scaleSamples(raw: { ms: number | null; ok: boolean }[], slots: number, lang = "zh-CN"): Sample[] {
  const en = lang.startsWith("en"), ja = lang.startsWith("ja")
  const [noData, timeout, fail] = en ? ["No data", "Timeout", "Failed"] : ja ? ["データなし", "タイムアウト", "失敗"] : ["无数据", "超时", "失败"]
  const tail = raw.slice(-slots)
  const padded = [...Array.from({ length: Math.max(0, slots - tail.length) }, () => ({ ms: null as number | null, ok: true })), ...tail]
  const vals = padded.map((b) => b.ms).filter((v): v is number => v !== null && v > 0)
  const lo = vals.length ? Math.min(...vals) : 0
  const span = Math.max(12, (vals.length ? Math.max(...vals) : 100) - lo)
  return padded.map((b) => b.ms === null
    ? { pct: b.ok ? 16 : 68, ok: b.ok, tip: b.ok ? noData : timeout }
    : { pct: Math.max(14, Math.min(98, !b.ok ? 80 : Math.round(20 + ((b.ms - lo) / span) * 76))), ok: b.ok, ms: b.ms, tip: b.ok ? `${b.ms} ms` : fail })
}

function BarSeries(p: { samples: Sample[]; rgbTop: string; rgbBot: string; glowRgb: string | null; h: number; mode: "needle" | "bold"; wPx?: number; sharp?: boolean; latColor?: boolean }) {
  const n = Math.max(1, p.samples.length)
  const needle = p.mode === "needle"
  return (
    <div className={needle ? "flex w-full items-end justify-between gap-[2px]" : "flex w-full items-end gap-[2.5px]"} style={{ height: `${p.h}px` }}>
      {p.samples.map((b, i) => {
        const t = n > 1 ? i / (n - 1) : 1
        const ease = Math.pow(t, needle ? 1.35 : 1.3)
        const a1 = ((needle ? 0.2 : 0.22) + (needle ? 0.8 : 0.78) * ease).toFixed(2)
        const a2 = ((needle ? 0.08 : 0.1) + (needle ? 0.48 : 0.54) * ease).toFixed(2)
        const lat = p.latColor ? latencyGradientFor(b.ms, b.ok, p.rgbTop, p.rgbBot, ERR_RGB) : null
        const top = lat ? lat.topRgb : b.ok ? p.rgbTop : ERR_RGB
        const bot = lat ? lat.botRgb : b.ok ? p.rgbBot : ERR_RGB
        const glow = b.ok && p.glowRgb && t > (needle ? 0.62 : 0.68) && b.pct > (needle ? 44 : 48)
          ? `0 0 ${needle ? Math.round(5 + t * 8) : 8}px rgba(${lat ? lat.topRgb : p.glowRgb},${((needle ? 0.22 : 0.2) + t * (needle ? 0.42 : 0.34)).toFixed(2)})`
          : undefined
        return (
          <div key={i} title={b.tip} className={needle ? "shrink-0 transition-transform duration-150 hover:scale-y-110" : "flex-1 transition-transform duration-150 hover:scale-y-110"} style={{ width: needle ? `${p.wPx ?? 3}px` : undefined, height: `${b.pct}%`, borderRadius: p.sharp ? "1px" : needle ? "999px" : "3px 3px 1.5px 1.5px", background: `linear-gradient(180deg, rgba(${top},${a1}) 0%, rgba(${bot},${a2}) 100%)`, boxShadow: glow }} />
        )
      })}
    </div>
  )
}

function SlaTrack({ samples, rgbTop, rgbBot, h = 13, sharp = false }: { samples: Sample[]; rgbTop: string; rgbBot: string; h?: number; sharp?: boolean }) {
  const n = Math.max(1, samples.length)
  const rad = sharp ? "1.5px" : "3px"
  return (
    <Row align="end" gap={0} className="w-full gap-[2.5px]" style={{ height: `${h}px` }}>
      {samples.map((b, i) => {
        const ease = Math.pow(n > 1 ? i / (n - 1) : 1, 1.15)
        const st = slaBarStyle(b.sla, rgbTop, rgbBot, ERR_RGB)
        const partial = st.ghostBg !== null
        return (
          <Row key={i} title={b.tip} align="end" gap={0} className="h-full flex-1 overflow-hidden" style={{ borderRadius: rad, backgroundColor: st.ghostBg ?? "transparent" }}>
            <div className="w-full transition-transform duration-150 hover:scale-y-105" style={{ height: `${b.pct}%`, borderRadius: rad, background: `linear-gradient(180deg, rgba(${st.topRgb},${partial ? "0.96" : (0.38 + 0.62 * ease).toFixed(2)}) 0%, rgba(${st.botRgb},${partial ? "0.78" : (0.22 + 0.56 * ease).toFixed(2)}) 100%)` }} />
          </Row>
        )
      })}
    </Row>
  )
}

function CapsuleTrack({ samples, rgb, h = 10, sharp = false }: { samples: Sample[]; rgb: string; h?: number; sharp?: boolean }) {
  return (
    <Row gap={0} className="w-full gap-[2.5px]" style={{ height: `${h}px` }}>
      {samples.map((b, i) => <div key={i} title={b.tip} className="h-full flex-1" style={{ borderRadius: sharp ? "1.5px" : "3px", backgroundColor: `rgba(${b.ok ? rgb : ERR_RGB},0.86)` }} />)}
    </Row>
  )
}

function SparkArea({ samples, stroke, fillRgb, h = 28 }: { samples: Sample[]; stroke: string; fillRgb: string; h?: number }) {
  const w = 240, n = Math.max(2, samples.length)
  const pts = samples.map((b, i) => `${((i / (n - 1)) * w).toFixed(1)},${(h - (b.pct / 100) * (h - 4) - 2).toFixed(1)}`).join(" ")
  return (
    <svg viewBox={`0 0 ${w} ${h}`} width="100%" height={h} preserveAspectRatio="none" className="block" aria-hidden="true">
      <polygon points={`0,${h} ${pts} ${w},${h}`} fill={`rgba(${fillRgb},0.14)`} />
      <polyline points={pts} fill="none" stroke={stroke} stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  )
}

function DonutGauge({ pctVal, size = 44, stroke = 4, track, fill, fg, label }: { pctVal: number | null; size?: number; stroke?: number; track: string; fill: string; fg: string; label: string }) {
  const v = clampPct(pctVal), r = (size - stroke) / 2, c = 2 * Math.PI * r
  return (
    <div className="flex flex-col items-center gap-1">
      <Row gap={0} className="relative justify-center" style={{ width: size, height: size }}>
        <svg width={size} height={size} style={{ transform: "rotate(-90deg)" }} aria-hidden="true">
          <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={track} stroke-width={stroke} />
          <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={fill} stroke-width={stroke} stroke-linecap="round" stroke-dasharray={c.toFixed(1)} stroke-dashoffset={(c * (1 - v / 100)).toFixed(1)} />
        </svg>
        <span className="tnum absolute text-[10.5px] font-bold" style={{ color: fg }}>{pctVal === null ? "—" : `${v}%`}</span>
      </Row>
      <span className="text-[10px] font-medium opacity-75" style={{ color: fg }}>{label}</span>
    </div>
  )
}

export const StudioNodeCard = memo(function StudioNodeCard(p: {
  node: Node; skin: StudioSkinDef; showBilling: boolean; showCardRoutes?: boolean; showCardUnlocks?: boolean; showSla?: boolean; slaStripBars?: number
  targetCurrency: TargetCurrency; focusProbes?: FocusProbeItem[]; pushChecks?: PublicPushCheck[]; probeStripBars?: number; pushStripBars?: number
  probePlaceholder?: ProbePlaceholderConfig; onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void
  onHoverEnter?: (node: Node, el: HTMLElement, clientY: number) => void
  onHoverLeave?: (nodeId: number, clientX: number, clientY: number, relatedTarget: EventTarget | null) => void
}) {
  const { node, skin, showBilling, showCardRoutes = false, showCardUnlocks = false, showSla = true, slaStripBars = 30, targetCurrency, focusProbes, pushChecks, probeStripBars = 24, pushStripBars = 24, probePlaceholder, onOpen, onShare, onWarmDetail, onHoverEnter, onHoverLeave } = p
  const { lang } = useI18n()
  const en = lang.startsWith("en"), ja = lang.startsWith("ja")
  const m = node.metrics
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
  const rDays = trafficResetCountdown(node.traffic_reset_day)
  const resetText = en ? (rDays !== null ? `Reset ${rDays}d` : "Monthly") : (rDays !== null ? `${rDays}天重置` : "月度重置")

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
  const r1Bars = push0 ? scaleSamples((push0.samples ?? []).map((s) => ({ ms: s.ping_ms ?? null, ok: s.ok })), n1, lang)
    : probe0 ? scaleSamples((probe0.bars ?? []).map((b) => ({ ms: b.ms, ok: b.ok })), n1, lang)
    : Array.from({ length: n1 }, () => ({ pct: 18, ok: true, tip: en ? "No data" : ja ? "データなし" : "无数据" }))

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
  const r2Bars = probe1 ? normalizeLatencySamples((probe1.bars ?? []).map((b) => ({ ms: b.ms, ok: b.ok })), n2, lang) : Array.from({ length: n2 }, (_, i) => ({ pct: 22 + (i % 3) * 8, ok: true, tip: phLabel }))
  const r2Lat = r2Bound ? latencyGradientFor(probe1!.latest_ms, r2Ok, skin.barTopRgb, skin.barBotRgb, ERR_RGB, skin.dark) : null
  const r2Rgb = r2Lat ? r2Lat.topRgb : phTone.rgb, r2Hex = r2Lat ? r2Lat.hex : phTone.hex
  const slaVal = node.sla_30d ?? null
  const slaBars = buildSlaSamples(node.uptime_bars ?? undefined, slaStripBars, slaVal, lang)

  const telemetryBlock = () => {
    const md = skin.telMode
    const g1 = md === "m4" ? <BarSeries samples={r1Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={28} mode="bold" sharp={skin.sharp} />
      : md === "m5" ? <SparkArea samples={r1Bars} stroke={skin.accent} fillRgb={skin.barTopRgb} h={28} />
      : <BarSeries samples={r1Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={md === "m2" ? 34 : 32} mode="needle" wPx={md === "m2" ? 2.8 : md === "m1" ? 3 : 3.2} sharp={md === "m1" || md === "m2" ? skin.sharp : true} />
    const g2 = !r2Bound ? <CapsuleTrack samples={r2Bars} rgb={r2Rgb} h={10} sharp={skin.sharp} />
      : md === "m2" || md === "m5" ? <BarSeries samples={r2Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={md === "m2" ? skin.glowRgb : null} h={md === "m2" ? 22 : 20} mode="needle" wPx={md === "m2" ? 2.6 : 2.5} sharp={skin.sharp} latColor />
      : <BarSeries samples={r2Bars} rgbTop={skin.barTopRgb} rgbBot={skin.barBotRgb} glowRgb={skin.glowRgb} h={md === "m7" ? 20 : 22} mode="bold" sharp={md === "m7" ? true : skin.sharp} latColor />
    const g3 = <SlaTrack samples={slaBars} rgbTop={skin.barTopRgb} rgbBot={skin.slaRgb} h={md === "m7" ? 11 : md === "m1" || md === "m2" || md === "m5" ? 14 : 13} sharp={md === "m7" ? true : skin.sharp} />

    return (
      <div className="flex flex-col gap-2">
        {r1On && (
          <div className="flex flex-col gap-1.5">
            <Split className="text-[10.5px]">
              <span className="flex min-w-0 items-center gap-1.5"><span className="size-[6px] shrink-0 rounded-full" style={{ backgroundColor: skin.accent, boxShadow: `0 0 6px ${skin.accent}` }} /><span className="truncate font-semibold" style={{ color: skin.fg }} title={r1Name}>{r1Name}</span><span className="tnum shrink-0 font-bold" style={{ color: skin.accent }}>{r1Ms}</span></span>
              <span className="tnum shrink-0 text-[10px]" style={{ color: skin.okHex }}>{r1Loss}</span>
            </Split>
            {g1}
          </div>
        )}
        {r2Show && (
          <div className="flex flex-col gap-1.5" style={r1On ? { paddingTop: "7px", borderTop: `1px solid ${skin.rowBorder}` } : undefined}>
            <Split className="text-[10.5px]">
              <span className="flex min-w-0 items-center gap-1.5"><span className="size-[6px] shrink-0 rounded-full" style={{ backgroundColor: r2Hex }} /><span className="truncate font-semibold" style={{ color: skin.fg }} title={r2Name}>{r2Name}</span>{r2Ms && <span className="tnum shrink-0 font-bold" style={{ color: r2Hex }}>{r2Ms}</span>}</span>
              {r2Bound ? <span className="tnum shrink-0 text-[10px]" style={{ color: r2RightHex }}>{r2Right}</span> : <span className="tnum shrink-0 px-2 py-px text-[9.5px] font-bold" style={{ borderRadius: skin.sharp ? "3px" : "999px", backgroundColor: `rgba(${r2Rgb},0.14)`, color: r2Hex, border: `1px solid rgba(${r2Rgb},0.3)` }}>{r2Right}</span>}
            </Split>
            {g2}
          </div>
        )}
        {showSla && (
          <div className="flex flex-col gap-1.5" style={r1On || r2Show ? { paddingTop: "7px", borderTop: `1px solid ${skin.rowBorder}` } : undefined}>
            <Split className="text-[10.5px]">
              <span className="flex items-center gap-1.5"><span className="size-[6px] shrink-0 rounded-full" style={{ backgroundColor: skin.slaHex }} /><span className="font-semibold" style={{ color: skin.fg }}>{en ? "30d Uptime" : "30 天在线率"}</span></span>
              <span className="tnum font-bold" style={{ color: skin.slaHex }}>{slaVal != null ? `${slaVal.toFixed(2)}%` : "—"}</span>
            </Split>
            {g3}
          </div>
        )}
      </div>
    )
  }

  const shareEl = <button type="button" title={en ? "Share node card" : "生成节点卡片分享"} aria-label={en ? "Share node" : "分享节点"} onClick={(e) => { e.stopPropagation(); onShare(node) }} className="rp-share inline-flex size-6 items-center justify-center rounded-md transition-opacity" style={{ color: skin.muted }}><IconShare className="size-3.5" /></button>
  const chipRad = skin.sharp ? "3px" : "6px"
  const footBilling = showBilling ? (
    <Split className="tnum mt-auto pt-2 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}` }}>
      <Cluster gap={1.5}>
        {priceTag && <span className="px-1.5 py-0.5" style={{ borderRadius: chipRad, backgroundColor: skin.subBg, color: skin.muted }}>{priceTag}</span>}
        {remTag && <span className="px-1.5 py-0.5 font-bold" style={{ borderRadius: chipRad, backgroundColor: `rgba(${skin.okRgb},0.13)`, color: skin.okHex }}>{remTag}</span>}
      </Cluster>
      <span className="shrink-0 px-1.5 py-0.5" style={{ borderRadius: chipRad, backgroundColor: skin.subBg, color: skin.fg }}>{expTag}</span>
    </Split>
  ) : null

  const downMask = down ? (
    <Row gap={0} className="pointer-events-none absolute inset-0 justify-center">
      <span className="rounded-full px-3 py-1 text-xs font-semibold" style={{ backgroundColor: skin.dark ? "rgba(0,0,0,0.75)" : "rgba(255,255,255,0.88)", color: maint ? "#38bdf8" : skin.offHex, border: `1px solid ${maint ? "rgba(56,189,248,0.4)" : `rgba(${skin.offRgb},0.4)`}` }}>
        {maint ? muteRemainingText(node.mute_until) : (en ? "Offline" : ja ? "オフライン" : "节点离线")}
      </span>
    </Row>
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
  const iso = (node.country || "GL").toUpperCase().slice(0, 2)
  const heroGrad = skin.dark ? `linear-gradient(135deg, #ffffff 0%, rgb(${skin.barTopRgb}) 100%)` : `linear-gradient(135deg, ${skin.fg} 0%, rgb(${skin.barTopRgb}) 100%)`
  const barGrad = `linear-gradient(90deg, rgb(${skin.barTopRgb}) 0%, rgb(${skin.barBotRgb}) 100%)`
  const quietFoot = showBilling ? (
    <Split gap={0} className="tnum mt-auto pt-2 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}>
      <Row>{priceTag && <span>{priceTag}</span>}{priceTag && remTag && <span className="opacity-35">/</span>}{remTag && <span className="font-bold" style={{ color: skin.okHex }}>{remTag}</span>}</Row>
      <span>{expTag}</span>
    </Split>
  ) : null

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

  if (skin.arch === "blade-wide") {
    return (
      <article {...cardEvents} style={baseStyle} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col gap-3 p-4 select-none transition-transform duration-150 hover:-translate-y-0.5">
        <Split>
          <Row shrinkable gap={2.5}>
            <CountryFlag code={node.country} />
            <div className="min-w-0">
              <Row gap={1.5}><h3 className="truncate text-[15px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3>{m?.temp && <TempBadge temp={m.temp} />}</Row>
              <Row gap={1.5} className="tnum text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"}</span>{node.virt && node.virt !== "none" && <span>· {node.virt.toUpperCase()}</span>}<span>· {node.cpu_cores}C</span><EdgeTelemetryPills node={node} /></Row>
            </div>
          </Row>
          <Row gap={1} className="shrink-0">{shareEl}<span className="tnum inline-flex items-center gap-1.5 px-2.5 py-0.5 text-[10.5px] font-semibold" style={{ borderRadius: skin.sharp ? "4px" : "999px", backgroundColor: `rgba(${stRgb},0.13)`, color: stHex, border: `1px solid rgba(${stRgb},0.3)` }}><span className="size-1.5 rounded-full" style={{ backgroundColor: stHex }} />{upTxt}</span></Row>
        </Split>
        <RemarkPills node={node} />{routesBlock}
        <div className={cn("grid grid-cols-1 gap-4 md:grid-cols-[1fr_1.42fr]", dimCls)}>
          <div className="flex flex-col justify-between gap-2.5 p-3" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, borderRadius: skin.sharp ? "4px" : "12px" }}>
            <div>
              <Split align="stretch" gap={0} className="text-[10px]" style={{ color: skin.muted }}><span>{node.traffic_limit > 0 ? (en ? "Monthly Quota" : "月流量余量") : (en ? "CPU Headroom" : "算力余量")}</span><span className="tnum">{node.traffic_limit > 0 ? resetText : `${node.cpu_cores}${en ? "C" : " 核"}`}</span></Split>
              <div className="tnum mt-1 text-[26px] font-extrabold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</div>
              <div className="mt-2 h-[5px] w-full overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full transition-all duration-300" style={{ width: `${Math.max(4, remPct ?? 0)}%`, backgroundColor: skin.accent, boxShadow: `0 0 8px ${skin.accent}` }} /></div>
            </div>
            <Tiles columns={3} className="tnum">
              {([["CPU", cpu], [en ? "MEM" : "内存", mem], [en ? "DISK" : "磁盘", disk]] as [string, number | null][]).map(([k, v]) => <div key={k}><div className="text-[9.5px]" style={{ color: skin.muted }}>{k}</div><div className="text-[13px] font-bold">{pctText(v)}</div></div>)}
            </Tiles>
            <Split gap={0} className="tnum pt-1.5 text-[10.5px]" style={{ borderTop: `1px solid ${skin.rowBorder}` }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span style={{ color: skin.accent }}>↑ {m ? rate(m.net_tx) : "—"}</span></Split>
          </div>
          <div className="flex flex-col justify-center">{telemetryBlock()}</div>
        </div>
        {footBilling}{downMask}
      </article>
    )
  }

  if (skin.arch === "terminal-hud") {
    return (
      <article {...cardEvents} style={baseStyle} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col gap-2.5 p-3.5 font-mono select-none transition-transform duration-150 hover:-translate-y-0.5">
        <Split className="pb-2" style={{ borderBottom: `1px dashed ${skin.border}` }}>
          <Row shrinkable gap={1.5}><span style={{ color: skin.accent }}>&gt;</span><CountryFlag code={node.country} /><h3 className="truncate text-[13px] font-bold" style={{ color: skin.fg }}>{node.name}</h3><span className="text-[9.5px]" style={{ color: skin.muted }}>[{node.cpu_cores}C]</span></Row>
          <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>[{node.online ? `OK ${upTxt}` : upTxt}]</span></Row>
        </Split>
        <RemarkPills node={node} />{routesBlock}
        <div className={cn("tnum flex flex-col gap-2 rounded-[4px] p-2.5 text-[10px]", dimCls)} style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, color: skin.fg }}>
          <Tiles gap={0} className="gap-x-3 gap-y-2">
            {([["CPU", cpu, false], ["MEM", mem, false], ["DSK", disk, false], ["REM", remPct, true]] as [string, number | null, boolean][]).map(([k, v, isRem]) => {
              const c = clampPct(v), crit = !isRem && c >= 90, warn = !isRem && c >= 75
              const bg = crit ? "linear-gradient(90deg, rgba(251,113,133,0.42) 0%, #fb7185 68%, #ffe4e6 100%)" : warn ? "linear-gradient(90deg, rgba(251,191,36,0.40) 0%, #fbbf24 68%, #fef3c7 100%)" : isRem ? (skin.dark ? `linear-gradient(90deg, rgba(${skin.okRgb},0.30) 0%, rgba(${skin.okRgb},0.86) 68%, #ecfdf5 100%)` : `linear-gradient(90deg, rgba(${skin.okRgb},0.55) 0%, ${skin.okHex} 100%)`) : (skin.dark ? `linear-gradient(90deg, rgba(${skin.barBotRgb},0.30) 0%, rgba(${skin.barTopRgb},0.88) 68%, #ffffff 100%)` : `linear-gradient(90deg, rgba(${skin.barBotRgb},0.55) 0%, rgb(${skin.barTopRgb}) 100%)`)
              const glow = !skin.dark ? "none" : crit ? "0 0 10px rgba(251,113,133,0.52)" : warn ? "0 0 10px rgba(251,191,36,0.45)" : `0 0 10px rgba(${isRem ? skin.okRgb : skin.barTopRgb},0.46)`
              return (
                <div key={k} className="grid grid-cols-[26px_1fr_28px] items-center gap-1.5">
                  <span className="font-semibold tracking-wider" style={{ color: skin.muted }}>{k}</span>
                  <div className="relative h-[6px] overflow-hidden rounded-[2px]" style={{ backgroundColor: skin.trackBg, boxShadow: skin.dark ? "inset 0 1px 2px rgba(0,0,0,0.55)" : "inset 0 1px 2px rgba(15,23,42,0.12)" }}>
                    {c > 0 && <div className="relative h-full rounded-[2px] transition-all duration-300" style={{ width: `${Math.max(5, c)}%`, background: bg, boxShadow: glow }}>{skin.dark && <span aria-hidden="true" className="absolute inset-y-0 right-0 w-[2px]" style={{ backgroundColor: "#ffffff", boxShadow: "0 0 6px #ffffff" }} />}</div>}
                  </div>
                  <span className="text-right font-bold" style={{ color: skin.fg }}>{v !== null ? `${c}%` : "—"}</span>
                </div>
              )
            })}
          </Tiles>
          <Split gap={0} className="pt-1.5 text-[10px]" style={{ borderTop: `1px dashed ${skin.rowBorder}`, color: skin.muted }}><span>RX {m ? rate(m.net_rx) : "—"} · TX {m ? rate(m.net_tx) : "—"}</span><span>MO {compactBytes(mUsed, base)}</span></Split>
        </div>
        <div className={dimCls}>{telemetryBlock()}</div>
        {footBilling}{downMask}
      </article>
    )
  }

  if (skin.arch === "compact-4col") {
    return (
      <article {...cardEvents} style={baseStyle} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col gap-2 p-3.5 select-none transition-transform duration-150 hover:-translate-y-0.5">
        <Split gap={1.5}>
          <Row shrinkable gap={1.5}><CountryFlag code={node.country} /><h3 className="truncate text-[13px] font-bold" style={{ color: skin.fg }}>{node.name}</h3></Row>
          <Row gap={0.5} className="shrink-0">{shareEl}<span className="tnum text-[9.5px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Row>
        </Split>
        {routesBlock}
        <div className={cn("tnum flex items-baseline justify-between gap-2 rounded-[9px] px-2.5 py-1.5", dimCls)} style={{ backgroundColor: skin.subBg }}>
          <Row align="baseline" gap={1}><span className="text-[18px] font-bold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</span><span className="text-[9.5px]" style={{ color: skin.muted }}>{en ? "REM" : "余量"}</span></Row>
          <div className="text-[10px]" style={{ color: skin.muted }}>C{cpu !== null ? Math.round(cpu) : "—"} M{mem !== null ? Math.round(mem) : "—"} D{disk !== null ? Math.round(disk) : "—"}</div>
        </div>
        <div className={dimCls}>{telemetryBlock()}</div>
        <Split gap={0} className="tnum mt-auto pt-1.5 text-[9.5px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}>
          <span>↓{m ? rate(m.net_rx) : "—"}</span>
          {showBilling && <span className="font-semibold" style={{ color: skin.okHex }}>{remTag ?? priceTag ?? expTag}</span>}
        </Split>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "segmented-16") {
    return (
      <article {...cardEvents} style={{ ...baseStyle, borderTopWidth: skin.topHighlight ? "2px" : "1px" }} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col gap-2.5 p-4 select-none transition-transform duration-150 hover:-translate-y-0.5">
        <Split className="pb-2" style={{ borderBottom: `1px solid ${skin.rowBorder}` }}>
          <Row shrinkable>
            <CountryFlag code={node.country} />
            <div className="min-w-0">
              <Row gap={1.5}><h3 className="truncate text-[14px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3>{m?.temp && <TempBadge temp={m.temp} />}</Row>
              <div className="tnum text-[10px]" style={{ color: skin.muted }}>{node.os ? distroShort(node.os) : (en ? "Pending" : "等待上报")} · {node.cpu_cores}C · {en ? "Mo" : "月"} {compactBytes(mUsed, base)}</div>
            </div>
          </Row>
          <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[10px] font-bold" style={{ color: stHex }}>● {upTxt}</span></Row>
        </Split>
        <RemarkPills node={node} />{routesBlock}
        <div className={cn("tnum flex flex-col gap-2", dimCls)}>
          {([["CPU", cpu, skin.okHex], ["MEM", mem, skin.accent], ["DSK", disk, "#0284c7"], ["REM", remPct, skin.accent]] as [string, number | null, string][]).map(([k, v, col]) => {
            const lit = v === null ? 0 : Math.round((clampPct(v) / 100) * 16)
            return (
              <div key={k} className="grid grid-cols-[30px_1fr_34px] items-center gap-2 text-[10px]">
                <span className="font-semibold" style={{ color: skin.muted }}>{k}</span>
                <div style={{ display: "grid", gridTemplateColumns: "repeat(16, minmax(0, 1fr))", gap: "2px" }}>
                  {Array.from({ length: 16 }, (_, idx) => <span key={idx} className="h-[7px]" style={{ borderRadius: "1px", backgroundColor: idx < lit ? col : skin.trackBg, opacity: idx < lit ? 0.55 + (idx / 16) * 0.45 : 1 }} />)}
                </div>
                <span className="text-right font-bold" style={{ color: skin.fg }}>{pctText(v)}</span>
              </div>
            )
          })}
        </div>
        <Split gap={0} className="tnum py-1 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}><span>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span></Split>
        <div className={dimCls}>{telemetryBlock()}</div>
        {footBilling}{downMask}
      </article>
    )
  }

  if (skin.arch === "raycast-2col") {
    return (
      <article {...cardEvents} style={baseStyle} className="group relative grid flex-1 min-w-0 cursor-pointer grid-cols-1 gap-4 p-4 select-none transition-transform duration-150 hover:-translate-y-0.5 md:grid-cols-[0.95fr_1.25fr]">
        <div className="flex min-w-0 flex-col justify-between gap-2.5">
          <div>
            <Split>
              <Row shrinkable><CountryFlag code={node.country} /><h3 className="truncate text-[14.5px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3></Row>
              <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Row>
            </Split>
            <div className="tnum mt-0.5 text-[10px]" style={{ color: skin.muted }}>{node.os ? distroShort(node.os) : "等待上报"} · {node.cpu_cores}C</div>
            <div className="mt-1"><RemarkPills node={node} />{routesBlock}</div>
          </div>
          <div className={cn("tnum rounded-[11px] p-2.5", dimCls)} style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}` }}>
            <Split align="baseline" gap={0}><span className="text-[10px]" style={{ color: skin.muted }}>{node.traffic_limit > 0 ? (en ? "Monthly Quota" : "月流量余量") : (en ? "Headroom" : "可用余量")}</span><span className="text-[20px] font-bold leading-none" style={{ color: skin.fg }}>{pctText(remPct)}</span></Split>
            <Tiles columns={3} className="mt-2 text-[10px]">
              {([["CPU", cpu], ["MEM", mem], ["DSK", disk]] as [string, number | null][]).map(([k, v]) => <div key={k}><span style={{ color: skin.muted }}>{k} </span><strong style={{ color: skin.fg }}>{pctText(v)}</strong></div>)}
            </Tiles>
            <Split gap={0} className="mt-1.5 pt-1.5 text-[10px]" style={{ borderTop: `1px solid ${skin.rowBorder}`, color: skin.muted }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span><span>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span></Split>
          </div>
          {footBilling}
        </div>
        <div className={cn("flex min-w-0 flex-col justify-center md:border-l md:pl-4", dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "tailscale-wide") {
    const rail = skin.id === "s396" ? { borderLeft: skin.dark ? "3px solid rgba(248,250,252,0.52)" : "3px solid rgba(24,24,27,0.42)" } : skin.id === "s495" ? { borderLeft: `3px solid ${skin.accent}` } : {}
    return (
      <article {...cardEvents} style={{ ...baseStyle, ...rail }} className="group relative grid flex-1 min-w-0 cursor-pointer grid-cols-1 items-center gap-4 px-5 py-3.5 select-none transition-transform duration-150 hover:-translate-y-0.5 lg:grid-cols-[1.1fr_1.15fr_1.45fr]">
        <div className="flex min-w-0 flex-col gap-1.5">
          <Split>
            <Row shrinkable gap={2.5}><CountryFlag code={node.country} /><h3 className="truncate text-[15px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3><span className="tnum shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.13)`, color: stHex }}>● {upTxt}</span></Row>
            {shareEl}
          </Split>
          <Cluster className="tnum text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"} · {node.cpu_cores}C</span>{priceTag && <span>{priceTag}</span>}{remTag && <strong style={{ color: skin.okHex }}>{remTag}</strong>}{showBilling && <span>{expTag}</span>}</Cluster>
          <RemarkPills node={node} />{routesBlock}
        </div>
        <div className={cn("tnum flex flex-col gap-2", dimCls)}>
          <Tiles columns={4}>
            {([["CPU", cpu, skin.okHex], ["MEM", mem, skin.accent], ["DSK", disk, "#94a3b8"], ["REM", remPct, skin.accent]] as [string, number | null, string][]).map(([k, v, c]) => (
              <div key={k} className="px-2 py-1.5" style={{ backgroundColor: skin.subBg, borderRadius: skin.sharp ? "3px" : "8px", border: `1px solid ${skin.rowBorder}` }}>
                <div className="text-[9.5px]" style={{ color: skin.muted }}>{k}</div>
                <div className="mt-0.5 text-[13px] font-bold" style={{ color: skin.fg }}>{pctText(v)}</div>
                <div className="mt-1 h-[3px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(4, v ?? 0)}%`, backgroundColor: c }} /></div>
              </div>
            ))}
          </Tiles>
          <Split gap={0} className="text-[10.5px]" style={{ color: skin.muted }}><span>↓ {m ? rate(m.net_rx) : "—"} · ↑ {m ? rate(m.net_tx) : "—"}</span><span>{en ? "Mo" : "月用"} {compactBytes(mUsed, base)}</span></Split>
        </div>
        <div className={cn("min-w-0 lg:border-l lg:pl-4", dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "flighty-pass") {
    return (
      <article {...cardEvents} style={{ ...baseStyle, borderRadius: "18px" }} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col overflow-hidden select-none transition-transform duration-150 hover:-translate-y-0.5">
        <div className="px-4 py-3" style={{ background: skin.dark ? "linear-gradient(135deg,#1d212b 0%,#14171f 100%)" : "linear-gradient(135deg,#eef2f7 0%,#e5ebf3 100%)", borderBottom: `1px solid ${skin.rowBorder}` }}>
          <Split>
            <Row align="baseline"><span className="tnum text-[20px] font-extrabold leading-none tracking-wider" style={{ color: skin.fg }}>{iso}</span><span className="tnum text-[9.5px] tracking-widest" style={{ color: skin.muted }}>RP-{String(node.id).padStart(2, "0")} · {node.cpu_cores}C</span></Row>
            <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[9.5px] font-bold tracking-wider" style={{ color: stHex }}>● {down ? "OFFLINE" : "ON TIME"}</span></Row>
          </Split>
          <Split className="mt-1.5"><h3 className="truncate text-[13.5px] font-bold" style={{ color: skin.fg }}>{node.name}</h3><span className="tnum shrink-0 text-[9.5px]" style={{ color: skin.muted }}>{upTxt}</span></Split>
        </div>
        <div className={cn("flex flex-col gap-2.5 px-4 pt-3 pb-2", dimCls)}>
          <RemarkPills node={node} />{routesBlock}
          <Row gap={3}>
            <div><div className="tnum text-[8.5px] tracking-widest" style={{ color: skin.muted }}>RESERVE</div><div className="tnum text-[23px] font-extrabold leading-tight" style={{ backgroundImage: heroGrad, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</div></div>
            <div className="min-w-0 flex-1">
              <Split gap={0} className="tnum mb-1 text-[9px]" style={{ color: skin.muted }}><span>HOME</span><span className="font-bold" style={{ color: skin.accent }}>↓{m ? rate(m.net_rx) : "—"}</span><span>{iso}</span></Split>
              <div className="h-[3px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(5, remPct ?? 0)}%`, background: barGrad }} /></div>
            </div>
          </Row>
          <Tiles columns={4} gap={1.5} className="tnum text-[9.8px]" style={{ color: skin.muted }}>
            <div>CPU <strong style={{ color: skin.fg }}>{pctText(cpu)}</strong></div><div>MEM <strong style={{ color: skin.fg }}>{pctText(mem)}</strong></div><div>DSK <strong style={{ color: skin.fg }}>{pctText(disk)}</strong></div><div className="text-right">{compactBytes(mUsed, base)}</div>
          </Tiles>
        </div>
        <Row gap={0} className="relative h-[14px]">
          <span className="absolute -left-[7px] h-[14px] w-[14px] rounded-full" style={{ backgroundColor: skin.pageBg, borderRight: `1px solid ${skin.border}` }} />
          <div className="mx-3 w-full border-t border-dashed" style={{ borderColor: skin.rowBorder }} />
          <span className="absolute -right-[7px] h-[14px] w-[14px] rounded-full" style={{ backgroundColor: skin.pageBg, borderLeft: `1px solid ${skin.border}` }} />
        </Row>
        <div className={cn("flex flex-1 flex-col gap-2.5 px-4 pt-1.5 pb-3.5", dimCls)}>{telemetryBlock()}{quietFoot}</div>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "border-beam-2col") {
    return (
      <article {...cardEvents} className="group relative flex flex-1 min-w-0 cursor-pointer rounded-[18px] p-px select-none transition-transform duration-150 hover:-translate-y-0.5" style={{ background: skin.dark ? "linear-gradient(135deg, rgba(255,255,255,0.28) 0%, rgba(255,255,255,0.06) 35%, rgba(255,255,255,0.04) 70%, rgba(148,163,184,0.22) 100%)" : "linear-gradient(135deg, rgba(15,23,42,0.16) 0%, rgba(15,23,42,0.06) 45%, rgba(14,165,233,0.18) 100%)", boxShadow: skin.dark ? "0 22px 44px -18px rgba(0,0,0,0.8)" : "0 10px 26px -14px rgba(15,23,42,0.12)", color: skin.fg }}>
        <div className="grid flex-1 min-w-0 grid-cols-1 items-center gap-5 rounded-[17px] p-5 md:grid-cols-[0.95fr_1.25fr]" style={{ background: skin.cardBg }}>
          <div className="flex flex-col gap-3">
            <Split>
              <Row shrinkable><span className="tnum shrink-0 rounded-[4px] px-1.5 py-0.5 text-[9.5px] font-bold tracking-wider" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.border}`, color: skin.fg }}>{iso}</span><h3 className="truncate text-[15px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3></Row>
              <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[10px] font-semibold" style={{ color: stHex }}>● {upTxt}</span></Row>
            </Split>
            <RemarkPills node={node} />{routesBlock}
            <div className={cn("flex items-baseline justify-between", dimCls)}>
              <Row align="baseline" gap={1.5}><span className="tnum text-[28px] font-bold leading-none" style={{ backgroundImage: heroGrad, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</span><span className="tnum text-[9.5px]" style={{ color: skin.muted }}>QUOTA</span></Row>
              <span className="tnum text-[10px]" style={{ color: skin.muted }}>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span>
            </div>
            <div className={cn("tnum flex flex-col gap-1.5", dimCls)}>
              {([["CPU", cpu], ["MEM", mem], ["DSK", disk]] as [string, number | null][]).map(([k, v]) => (
                <div key={k} className="grid grid-cols-[30px_1fr_32px] items-center gap-2 text-[9.8px]">
                  <span style={{ color: skin.muted }}>{k}</span>
                  <div className="h-[2.5px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(4, v ?? 0)}%`, background: skin.dark ? "linear-gradient(90deg,#94a3b8,#f8fafc)" : barGrad }} /></div>
                  <span className="text-right font-semibold" style={{ color: skin.fg }}>{pctText(v)}</span>
                </div>
              ))}
            </div>
            {quietFoot}
          </div>
          <div className={cn("min-w-0 md:border-l md:pl-5", dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
        </div>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "linear-cycle-2col") {
    return (
      <article {...cardEvents} style={{ ...baseStyle, borderRadius: "16px" }} className="group relative grid flex-1 min-w-0 cursor-pointer grid-cols-1 items-center gap-5 p-5 select-none transition-transform duration-150 hover:-translate-y-0.5 md:grid-cols-[1fr_1.25fr]">
        <div className="flex flex-col gap-3">
          <Split>
            <Row shrinkable gap={2.5}>
              <DonutGauge pctVal={remPct} size={36} stroke={2.8} track={skin.trackBg} fill={skin.accent} fg={skin.fg} label="" />
              <div className="min-w-0"><h3 className="truncate text-[14.5px] font-bold tracking-tight" style={{ color: skin.fg }}>{node.name}</h3><div className="tnum text-[9.5px]" style={{ color: skin.muted }}>{iso} · {node.cpu_cores}C · {en ? "Mo" : "月"} {compactBytes(mUsed, base)}</div></div>
            </Row>
            <Row gap={1} className="shrink-0">{shareEl}<span className="tnum text-[9.5px] font-semibold" style={{ color: stHex }}>{upTxt}</span></Row>
          </Split>
          <RemarkPills node={node} />{routesBlock}
          <div className={cn("tnum flex flex-col gap-1.5 text-[9.8px]", dimCls)}>
            {([["CPU", cpu, skin.okHex], ["MEM", mem, skin.accent], ["DSK", disk, "#94a3b8"]] as [string, number | null, string][]).map(([k, v, c]) => (
              <div key={k} className="grid grid-cols-[28px_1fr_30px] items-center gap-2">
                <span style={{ color: skin.muted }}>{k}</span>
                <div className="h-[2.5px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full" style={{ width: `${Math.max(4, v ?? 0)}%`, backgroundColor: c }} /></div>
                <strong className="text-right" style={{ color: skin.fg }}>{pctText(v)}</strong>
              </div>
            ))}
          </div>
          {quietFoot}
        </div>
        <div className={cn("min-w-0 md:border-l md:pl-5", dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
        {downMask}
      </article>
    )
  }

  if (skin.arch === "mclaren-mono-2col") {
    const shadow = skin.dark ? "inset 0 1px 0 rgba(255,255,255,0.18), 0 22px 54px -28px rgba(0,0,0,0.92)" : "inset 0 1px 0 rgba(255,255,255,0.98), 0 2px 6px rgba(15,23,42,0.04), 0 22px 48px -28px rgba(15,23,42,0.16)"
    const metal = skin.dark ? "linear-gradient(180deg, #ffffff 0%, #d2d6e0 58%, #7c8394 100%)" : "linear-gradient(180deg, #111318 0%, #3d4350 70%, #6c7382 100%)"
    const dot = skin.dark ? "rgba(255,255,255,0.075)" : "rgba(15,23,42,0.065)"
    return (
      <article {...cardEvents} style={{ ...baseStyle, borderRadius: "22px", boxShadow: shadow }} className="group relative grid flex-1 min-w-0 cursor-pointer grid-cols-1 items-center gap-5 overflow-hidden p-5 select-none transition-all duration-300 hover:-translate-y-0.5 md:grid-cols-[1.02fr_1.18fr]">
        <div aria-hidden="true" className="pointer-events-none absolute top-0 right-0 h-28 w-40" style={{ backgroundImage: `radial-gradient(${dot} 1.2px, transparent 1.2px)`, backgroundSize: "10px 10px", WebkitMaskImage: "radial-gradient(circle at 100% 0%, #000 18%, transparent 74%)", maskImage: "radial-gradient(circle at 100% 0%, #000 18%, transparent 74%)" }} />
        <div className="relative z-10 flex flex-col gap-3">
          <Split align="start">
            <Row shrinkable gap={2.5}>
              <CountryFlag code={node.country} />
              <div className="min-w-0">
                <Row gap={1.5}><h3 className="truncate text-[14.5px] font-semibold tracking-[-0.02em]" style={{ color: skin.fg }}>{node.name}</h3>{m?.temp && <TempBadge temp={m.temp} />}</Row>
                <Row gap={1.5} className="tnum mt-0.5 text-[10.5px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : (en ? "Pending" : "等待上报")}</span><span className="opacity-40">·</span><span>{node.cpu_cores}C</span><span className="opacity-40">·</span><span>{en ? "Mo" : "月"} {compactBytes(mUsed, base)}</span></Row>
              </div>
            </Row>
            <Row gap={1} className="shrink-0">{shareEl}<span className="tnum inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.12)`, color: stHex, border: `1px solid rgba(${stRgb},0.26)` }}><span className="size-1.5 rounded-full" style={{ backgroundColor: stHex }} />{upTxt}</span></Row>
          </Split>
          <Split align="end" gap={3} className="pt-0.5">
            <div>
              <div className="font-mono text-[9.5px] font-semibold uppercase tracking-[0.08em]" style={{ color: skin.muted }}>{node.traffic_limit > 0 ? (en ? "QUOTA RESERVE" : "月流量余量") : (en ? "HEADROOM" : "算力余量")}</div>
              <div className="tnum mt-0.5 text-[30px] font-bold leading-none tracking-[-0.04em]" style={{ backgroundImage: metal, WebkitBackgroundClip: "text", backgroundClip: "text", color: "transparent" }}>{pctText(remPct)}</div>
            </div>
            <div className="tnum flex flex-col items-end gap-0.5 text-[10.5px] font-medium" style={{ color: skin.muted }}><span style={{ color: skin.okHex }}>↓ {m ? rate(m.net_rx) : "—"}</span><span>↑ {m ? rate(m.net_tx) : "—"}</span></div>
          </Split>
          <div className={cn("tnum grid grid-cols-3 gap-2", dimCls)}>
            {([["CPU", cpu, skin.okHex], [en ? "MEM" : "内存", mem, skin.accent], [en ? "DISK" : "磁盘", disk, skin.dark ? "#a78bfa" : "#6366f1"]] as [string, number | null, string][]).map(([lbl, v, col]) => (
              <div key={lbl} className="rounded-[12px] px-2.5 py-2" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}` }}>
                <Split align="baseline" gap={1}><span className="font-mono text-[9.5px] font-medium" style={{ color: skin.muted }}>{lbl}</span><strong className="text-[12.5px] font-semibold tracking-[-0.02em]" style={{ color: skin.fg }}>{pctText(v)}</strong></Split>
                <div className="mt-1.5 h-[3.5px] w-full overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full rounded-full transition-all duration-300" style={{ width: `${Math.max(4, v ?? 0)}%`, backgroundColor: col }} /></div>
              </div>
            ))}
          </div>
          <RemarkPills node={node} />{routesBlock}{quietFoot}
        </div>
        <div className={cn("relative z-10 min-w-0 md:border-l md:pl-5", dimCls)} style={{ borderColor: skin.rowBorder }}>{telemetryBlock()}</div>
        {downMask}
      </article>
    )
  }

  return (
    <article {...cardEvents} style={baseStyle} className="group relative flex flex-1 min-w-0 cursor-pointer flex-col gap-2.5 p-4 select-none transition-transform duration-150 hover:-translate-y-0.5">
      <Split>
        <Row shrinkable>
          <CountryFlag code={node.country} />
          <div className="min-w-0">
            <Row gap={1.5}><h3 className="truncate text-[14px] font-bold" style={{ color: skin.fg }}>{node.name}</h3>{m?.temp && <TempBadge temp={m.temp} />}</Row>
            <Row gap={1} className="tnum text-[10px]" style={{ color: skin.muted }}><span>{node.os ? distroShort(node.os) : "等待上报"}</span>{node.virt && node.virt !== "none" && <span>· {node.virt.toUpperCase()}</span>}<span>· {node.cpu_cores}C</span><WorkloadBadges node={node} /><EdgeTelemetryPills node={node} /></Row>
          </div>
        </Row>
        <Row gap={1} className="shrink-0">{shareEl}<span className="tnum inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold" style={{ backgroundColor: `rgba(${stRgb},0.13)`, color: stHex, border: `1px solid rgba(${stRgb},0.28)` }}>● {upTxt}</span></Row>
      </Split>
      <RemarkPills node={node} />{routesBlock}
      <div className={cn("flex flex-col gap-2.5", dimCls)}>
        {skin.arch === "capsule-rings" ? (
          <Tiles columns={4} gap={1.5}>
            {([["CPU", cpu, skin.okHex], [en ? "MEM" : "内存", mem, skin.accent], [en ? "DISK" : "磁盘", disk, "#8b5cf6"], [en ? "NET" : "流量", tPct, "#f59e0b"]] as [string, number | null, string][]).map(([lbl, v, fill]) => (
              <div key={lbl} className="rounded-[11px] py-1.5" style={{ backgroundColor: skin.subBg }}><DonutGauge pctVal={v} track={skin.trackBg} fill={fill} fg={skin.fg} label={lbl} /></div>
            ))}
          </Tiles>
        ) : (
          <Tiles gap={1.5} className="tnum">
            {([["CPU", cpu, skin.okHex], ["内存", mem, skin.accent], ["磁盘", disk, "#8b5cf6"], ["剩余", remPct, skin.accent]] as [string, number | null, string][]).map(([k, v, c]) => (
              <div key={k} className="rounded-[9px] px-2.5 py-1.5" style={{ backgroundColor: skin.subBg }}>
                <Split align="stretch" gap={0} className="mb-1 text-[10px]"><span style={{ color: skin.muted }}>{k}</span><strong style={{ color: skin.fg }}>{pctText(v)}</strong></Split>
                <div className="h-[4.5px] overflow-hidden rounded-full" style={{ backgroundColor: skin.trackBg }}><div className="h-full rounded-full" style={{ width: `${Math.max(4, v ?? 0)}%`, backgroundColor: c }} /></div>
              </div>
            ))}
          </Tiles>
        )}
        <Tiles className="tnum text-[10.5px] font-semibold">
          <Split gap={0} className="rounded-full px-2.5 py-1" style={{ backgroundColor: `rgba(${skin.okRgb},0.10)`, border: `1px solid rgba(${skin.okRgb},0.22)`, color: skin.okHex }}><span>↓</span><span className="truncate">{m ? rate(m.net_rx) : "—"}</span></Split>
          <Split gap={0} className="rounded-full px-2.5 py-1" style={{ backgroundColor: skin.subBg, border: `1px solid ${skin.rowBorder}`, color: skin.fg }}><span>↑</span><span className="truncate">{m ? rate(m.net_tx) : "—"}</span></Split>
        </Tiles>
        {telemetryBlock()}
      </div>
      {footBilling}{downMask}
    </article>
  )
})
