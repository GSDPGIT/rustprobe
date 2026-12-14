import { Cluster, Row, Stack, Toolbar } from "@/components/Layout"
import { useEffect, useMemo, useRef, useState } from "preact/hooks"
import { api, type LatencyMatrixResponse, type Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { carrierName, ipNativeStatus, unlockShortLabel } from "@/components/NodeSignals"
import { IconCheck, IconCopy, IconDownload, IconShare, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import {
  baseOf, bytes, compactRate, cpuName, cycle, expiresIn, FOREVER, isInMaintenance,
  money, monthlyCost, monthUsage, osName, pair, remainingValue, shortMoney, splitRemarks, useLiveRates,
} from "@/lib/readings"

const CURRENCIES: TargetCurrency[] = ["CNY", "USD", "HKD", "EUR", "GBP", "JPY"]
const FONT_SANS = `"Inter", -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", sans-serif`
type ProbeSnap = { name: string; ms: number | null; jitter?: number | null; loss: number }

function traceRounded(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  ctx.beginPath(); ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r)
  ctx.arcTo(x + w, y + h, x, y + h, r); ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath()
}

function fitText(ctx: CanvasRenderingContext2D, text: string, maxW: number): string {
  if (ctx.measureText(text).width <= maxW) return text
  let out = text
  while (out.length > 1 && ctx.measureText(`${out}…`).width > maxW) out = out.slice(0, -1)
  return `${out}…`
}

function drawPoster(
  canvas: HTMLCanvasElement, node: Node, currency: TargetCurrency, probes: ProbeSnap[],
  siteName: string, includeWatermark: boolean, flagImg: HTMLImageElement | null,
) {
  const ctx = canvas.getContext("2d")
  if (!ctx) return
  const m = node.online ? node.metrics : null, routes = m?.routes ?? []
  const unlocks = (m?.unlocks ?? []).filter((u) => u.status === "ok" || u.status === "org")
  const hasRibbon = routes.length > 0 || unlocks.length > 0
  const scale = 2, W = 660, H = hasRibbon ? 444 : 400, padX = 26
  if (canvas.width !== W * scale || canvas.height !== H * scale) { canvas.width = W * scale; canvas.height = H * scale }
  else ctx.clearRect(0, 0, W * scale, H * scale)
  ctx.save(); ctx.scale(scale, scale)

  const txt = (s: string, x: number, y: number, font: string, color: string, maxW?: number) => {
    ctx.font = `${font} ${FONT_SANS}`; ctx.fillStyle = color; ctx.fillText(maxW ? fitText(ctx, s, maxW) : s, x, y)
  }
  const box = (x: number, y: number, w: number, h: number, r: number, fill: string | CanvasGradient, stroke?: string, lw = 1) => {
    traceRounded(ctx, x, y, w, h, r); ctx.fillStyle = fill; ctx.fill()
    if (stroke) { ctx.strokeStyle = stroke; ctx.lineWidth = lw; ctx.stroke() }
  }

  const bg = ctx.createLinearGradient(0, 0, W, H)
  bg.addColorStop(0, "#0b0e17"); bg.addColorStop(0.55, "#111624"); bg.addColorStop(1, "#0d121d")
  box(0, 0, W, H, 18, bg)
  for (const [cx, cy, rad, c0, c1] of [[110, 50, 260, "rgba(59, 130, 246, 0.18)", "rgba(59, 130, 246, 0)"], [W - 120, 160, 250, "rgba(16, 185, 129, 0.16)", "rgba(16, 185, 129, 0)"]] as const) {
    const g = ctx.createRadialGradient(cx, cy, 10, cx, cy, rad); g.addColorStop(0, c0); g.addColorStop(1, c1); ctx.fillStyle = g; ctx.fillRect(0, 0, W, H)
  }
  ctx.strokeStyle = "rgba(255, 255, 255, 0.026)"; ctx.lineWidth = 1
  for (let gx = 24; gx < W; gx += 24) { ctx.beginPath(); ctx.moveTo(gx, 0); ctx.lineTo(gx, H); ctx.stroke() }
  for (let gy = 24; gy < H; gy += 24) { ctx.beginPath(); ctx.moveTo(0, gy); ctx.lineTo(W, gy); ctx.stroke() }
  const bGrad = ctx.createLinearGradient(0, 0, W, H)
  bGrad.addColorStop(0, "rgba(255, 255, 255, 0.22)"); bGrad.addColorStop(0.5, "rgba(59, 130, 246, 0.32)"); bGrad.addColorStop(1, "rgba(16, 185, 129, 0.35)")
  traceRounded(ctx, 0.75, 0.75, W - 1.5, H - 1.5, 17.5); ctx.strokeStyle = bGrad; ctx.lineWidth = 1.5; ctx.stroke()

  let curX = padX
  if (flagImg) {
    ctx.save(); traceRounded(ctx, curX, 24, 27, 18, 3.5); ctx.clip(); ctx.drawImage(flagImg, curX, 24, 27, 18); ctx.restore()
    traceRounded(ctx, curX, 24, 27, 18, 3.5); ctx.strokeStyle = "rgba(255,255,255,0.2)"; ctx.lineWidth = 1; ctx.stroke(); curX += 35
  } else if (node.country) {
    box(curX, 24, 28, 18, 4, "rgba(255,255,255,0.1)"); txt(node.country.toUpperCase(), curX + 6, 36.5, "600 10px", "#cbd5e1"); curX += 36
  }
  txt(node.name, curX, 39.5, "700 19px", "#f8fafc", 370)

  const inMaint = isInMaintenance(node)
  const stText = inMaint ? "维护中" : node.online ? "在线运行" : "当前离线"
  const stCol = inMaint ? "#38bdf8" : node.online ? "#10b981" : "#f43f5e"
  const stBg = inMaint ? "rgba(56, 189, 248, 0.14)" : node.online ? "rgba(16, 185, 129, 0.14)" : "rgba(244, 63, 94, 0.15)"
  ctx.font = `600 11px ${FONT_SANS}`; const stW = ctx.measureText(stText).width + 26
  box(W - padX - stW, 22, stW, 22, 11, stBg, stCol, 0.8)
  ctx.beginPath(); ctx.arc(W - padX - stW + 11, 33, 3.2, 0, Math.PI * 2); ctx.fillStyle = stCol; ctx.fill()
  ctx.fillText(stText, W - padX - stW + 19, 37)

  const tags = splitRemarks(node.public_remark || node.remark).slice(0, 4)
  if (tags.length) {
    let tx = padX; ctx.font = `600 10.5px ${FONT_SANS}`
    for (const tag of tags) {
      const tw = ctx.measureText(tag).width + 16; if (tx + tw > W - padX) break
      box(tx, 52, tw, 19, 5, "rgba(59, 130, 246, 0.14)", "rgba(96, 165, 250, 0.3)", 0.8)
      ctx.fillStyle = "#93c5fd"; ctx.fillText(tag, tx + 8, 65); tx += tw + 6
    }
  } else if (node.group) txt(`分组: ${node.group}`, padX, 65, "500 11px", "#94a3b8")

  const boxY = 82, boxH = 192, leftW = 368, base = baseOf(node), mUsed = monthUsage(node)
  box(padX, boxY, leftW, boxH, 12, "rgba(255, 255, 255, 0.035)", "rgba(255, 255, 255, 0.08)")
  const specRows: [string, string][] = [
    ["系统架构", [osName(node.os) || "Linux", node.virt && node.virt !== "none" ? node.virt.toUpperCase() : "", node.arch].filter(Boolean).join(" · ")],
    ["处理器", node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}核` : `${node.cpu_cores} 核处理器`],
    ["内存 / 交换", `${m ? pair(m.mem_used, m.mem_total) : bytes(node.mem_total)}${node.swap_total > 0 ? ` (Swap ${bytes(node.swap_total)})` : ""}`],
    ["存储池", `${m ? pair(m.disk_used, m.disk_total) : bytes(node.disk_total)}${m?.smart?.[0] ? ` · SMART ${m.smart[0].health.toUpperCase()}` : m?.gpus?.[0] ? ` · ${m.gpus[0].name}` : ""}`],
    ["实时负载", m ? `CPU ${m.cpu.toFixed(1)}% · Load ${m.load[0].toFixed(2)}${m.temp ? ` · ${Math.round(m.temp)}°C` : ""}` : "等待实时遥测"],
    ["月度流量", node.traffic_limit > 0 ? `${pair(mUsed, node.traffic_limit, base)}${node.traffic_reset_day > 0 ? ` (${node.traffic_reset_day}日重置)` : ""}` : `${bytes(mUsed, undefined, base)} / ${FOREVER}`],
  ]
  specRows.forEach(([k, v], i) => { const ry = boxY + 25 + i * 28.5; txt(k, padX + 14, ry, "500 11.5px", "#94a3b8"); txt(v, padX + 82, ry, "600 11.5px", "#f1f5f9", leftW - 96) })

  const rightX = padX + leftW + 14, rightW = W - rightX - padX
  const valGrad = ctx.createLinearGradient(rightX, boxY, rightX + rightW, boxY + boxH)
  valGrad.addColorStop(0, "rgba(16, 185, 129, 0.11)"); valGrad.addColorStop(0.6, "rgba(59, 130, 246, 0.07)"); valGrad.addColorStop(1, "rgba(245, 158, 11, 0.09)")
  box(rightX, boxY, rightW, boxH, 12, valGrad, "rgba(16, 185, 129, 0.28)")
  txt(`ASSET VALUATION · 剩余价值 (${currency})`, rightX + 16, boxY + 25, "600 10.5px", "#6ee7b7")
  const rem = remainingValue(node, currency), mCost = monthlyCost(node, currency), days = expiresIn(node)
  const bigVal = rem !== null ? shortMoney(rem, currency) : node.billing_cycle === "once" && node.price > 0 ? "买断传家宝" : node.price > 0 ? money(node.price, node.currency) : "免费 / 自持"
  txt(bigVal, rightX + 16, boxY + 66, "800 30px", "#ecfdf5", rightW - 32)
  const billRows: [string, string][] = [
    ["续费方案", node.price > 0 ? `${money(node.price, node.currency)} / ${cycle(node.billing_cycle)}` : "免费节点"],
    ["折算月均", mCost > 0 ? `${shortMoney(mCost, currency)} / 月` : "—"],
    ["到期时间", node.expires_at ? `${node.expires_at} (${days !== null ? (days < 0 ? `过期${-days}天` : `剩 ${days} 天`) : ""})` : "永久有效 (∞)"],
    ["实时速率", m ? `↓ ${compactRate(m.net_rx)} · ↑ ${compactRate(m.net_tx)}` : "—"],
  ]
  billRows.forEach(([k, v], i) => { const ry = boxY + 98 + i * 23; txt(k, rightX + 16, ry, "500 11px", "#94a3b8"); txt(v, rightX + 70, ry, "600 11px", "#e2e8f0", rightW - 82) })

  if (hasRibbon) {
    const ribY = 285
    box(padX, ribY, W - padX * 2, 38, 10, "rgba(255, 255, 255, 0.032)", "rgba(255, 255, 255, 0.08)")
    let rx = padX + 12; txt("线路与解锁", rx, ribY + 23, "600 10.5px", "#94a3b8"); rx += ctx.measureText("线路与解锁").width + 10
    const drawPill = (label: string, fill: string, fg: string) => {
      ctx.font = `600 10.5px ${FONT_SANS}`; const pw = ctx.measureText(label).width + 14
      if (rx + pw > W - padX - 10) return false
      box(rx, ribY + 8.5, pw, 21, 5.5, fill); ctx.fillStyle = fg; ctx.fillText(label, rx + 7, ribY + 22.5); rx += pw + 6; return true
    }
    for (const r of routes.slice(0, 3)) {
      const up = r.line.toUpperCase(), gia = /GIA|CN2/.test(up), c99 = /9929|CUII/.test(up)
      if (!drawPill(`${carrierName(r.carrier)} ${r.line}${r.rtt_ms != null ? ` ${r.rtt_ms}ms` : ""}`, gia ? "rgba(245, 158, 11, 0.17)" : c99 ? "rgba(56, 189, 248, 0.16)" : "rgba(129, 140, 248, 0.16)", gia ? "#fcd34d" : c99 ? "#7dd3fc" : "#c7d2fe")) break
    }
    for (const u of unlocks.slice(0, 5)) {
      const org = u.status === "org"
      if (!drawPill(`✓ ${unlockShortLabel(u)}${org ? " 自制" : ""}`, org ? "rgba(245, 158, 11, 0.15)" : "rgba(16, 185, 129, 0.15)", org ? "#fcd34d" : "#6ee7b7")) break
    }
  }

  const slaY = hasRibbon ? 332 : 286
  box(padX, slaY, W - padX * 2, 68, 12, "rgba(255, 255, 255, 0.03)", "rgba(255, 255, 255, 0.075)")
  txt("近 30 天 SLA 可用性", padX + 14, slaY + 21, "600 11px", "#cbd5e1")
  txt(node.sla_30d != null ? `${node.sla_30d.toFixed(2)}%` : "统计中", padX + 132, slaY + 21.5, "700 13px", "#34d399")
  const bars = node.uptime_bars?.length === 30 ? node.uptime_bars : Array.from({ length: 30 }, (_, i) => (i === 29 ? (node.online ? 100 : 0) : 255))
  bars.forEach((v, i) => box(padX + 14 + i * 6.2, slaY + 32, 4.2, 22, 1.5, v === 255 ? "rgba(148,163,184,0.22)" : v >= 99 ? "#10b981" : v >= 95 ? "rgba(16,185,129,0.72)" : v >= 80 ? "#f59e0b" : "#ef4444"))

  const pStart = padX + 216
  txt("多网实时拨测延迟", pStart, slaY + 21, "600 10.5px", "#94a3b8")
  if (probes.length) {
    let px = pStart
    for (const p of probes) {
      const label = p.ms !== null ? `${p.name} ${p.ms}ms${p.jitter != null ? ` ±${Math.round(p.jitter)}` : ""}` : `${p.name} 超时`
      ctx.font = `600 10.5px ${FONT_SANS}`; const pw = ctx.measureText(label).width + 16
      if (px + pw > W - padX - 8) break
      const good = p.ms !== null && p.ms < 80, mid = p.ms !== null && p.ms < 180
      box(px, slaY + 31, pw, 23, 6, p.ms === null ? "rgba(239,68,68,0.16)" : good ? "rgba(16,185,129,0.15)" : mid ? "rgba(56,189,248,0.15)" : "rgba(245,158,11,0.16)")
      ctx.fillStyle = p.ms === null ? "#fca5a5" : good ? "#6ee7b7" : mid ? "#7dd3fc" : "#fcd34d"; ctx.fillText(label, px + 8, slaY + 46); px += pw + 6
    }
  } else txt(`累计流量: ↓ ${bytes(node.total_rx, undefined, base)} · ↑ ${bytes(node.total_tx, undefined, base)}`, pStart, slaY + 47, "500 11px", "#64748b")

  txt(`${siteName || "RustProbe"} · 实时节点体检报告`, padX, H - 16, "500 10.5px", "#64748b")
  if (includeWatermark) { const stamp = "Powered by RustProbe · rustprobe.com"; ctx.fillText(stamp, W - padX - ctx.measureText(stamp).width, H - 16) }
  ctx.restore()
}

export function ShareModal({ node, siteName, defaultCurrency, onClose }: { node: Node | null; siteName: string; defaultCurrency: TargetCurrency; onClose: () => void }) {
  const ratesMeta = useLiveRates()
  const [posterNode, setPosterNode] = useState<Node | null>(node), [tab, setTab] = useState<"poster" | "badge">(node ? "poster" : "badge")
  const [currency, setCurrency] = useState<TargetCurrency>(defaultCurrency), [badgeTheme, setBadgeTheme] = useState<"dark" | "light">("dark")
  const [includeWatermark, setIncludeWatermark] = useState(true), [copiedKey, setCopiedKey] = useState("")
  const [probes, setProbes] = useState<ProbeSnap[]>([]), [svgPreviewUrl, setSvgPreviewUrl] = useState("")
  const canvasRef = useRef<HTMLCanvasElement>(null)

  useEffect(() => { setPosterNode(node) }, [node?.id])
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose() }
    addEventListener("keydown", onKey); return () => removeEventListener("keydown", onKey)
  }, [onClose])

  useEffect(() => {
    if (!node) return
    let active = true
    api<LatencyMatrixResponse>("/latency-matrix?hours=24").then((res) => {
      if (!active) return
      const row = res.nodes.find((r) => r.node_id === node.id)
      if (!row) return
      setProbes(res.tasks.slice(0, 4).map((t) => {
        const c = row.cells[String(t.id)]
        return { name: t.name, ms: c && c.latest !== null && c.latest >= 0 && c.loss < 100 ? Math.round(c.latest) : null, jitter: c?.jitter ?? null, loss: c?.loss ?? 0 }
      }))
    }).catch(() => {})
    return () => { active = false }
  }, [node?.id])

  const badgePath = node ? `/api/badge/node/${node.id}.svg?theme=${badgeTheme}` : `/api/badge/summary.svg?theme=${badgeTheme}`
  const fullBadgeUrl = `${location.origin}${badgePath}`

  useEffect(() => {
    if (tab !== "badge") return
    let active = true, objectUrl = ""
    fetch(badgePath).then((r) => (r.ok ? r.text() : Promise.reject())).then((svgText) => {
      if (!active) return
      objectUrl = URL.createObjectURL(new Blob([svgText], { type: "image/svg+xml" })); setSvgPreviewUrl(objectUrl)
    }).catch(() => { if (active) setSvgPreviewUrl("") })
    return () => { active = false; if (objectUrl) URL.revokeObjectURL(objectUrl) }
  }, [tab, badgePath])

  useEffect(() => {
    const target = posterNode, canvas = canvasRef.current
    if (!target || tab !== "poster" || !canvas) return
    let cancelled = false
    const render = (img: HTMLImageElement | null) => { if (!cancelled) drawPoster(canvas, target, currency, probes, siteName, includeWatermark, img) }
    if (target.country && /^[A-Za-z]{2}$/.test(target.country.trim())) {
      const img = new Image(); img.crossOrigin = "anonymous"; img.onload = () => render(img); img.onerror = () => render(null)
      img.src = `/assets/flags/${target.country.trim().toUpperCase()}.svg`
    } else render(null)
    return () => { cancelled = true }
  }, [posterNode, tab, currency, probes, siteName, includeWatermark, ratesMeta.updatedAt])

  const flashCopied = (key: string, ms = 2000) => { setCopiedKey(key); setTimeout(() => setCopiedKey((k) => (k === key ? "" : k)), ms) }
  const copyText = async (key: string, val: string) => { try { await navigator.clipboard.writeText(val); flashCopied(key) } catch {} }
  const downloadPoster = () => {
    if (!canvasRef.current || !node) return
    const a = document.createElement("a"); a.download = `${node.name.replace(/[^\w\u4e00-\u9fa5-]+/g, "_")}-card.png`; a.href = canvasRef.current.toDataURL("image/png"); a.click()
  }
  const copyPosterImage = () => {
    if (!canvasRef.current || typeof ClipboardItem === "undefined") return
    canvasRef.current.toBlob(async (blob) => {
      if (!blob) return
      try { await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]); flashCopied("poster-img", 2200) } catch {}
    }, "image/png")
  }
  const copyNodeMarkdown = () => {
    if (!posterNode) return
    const m = posterNode.online ? posterNode.metrics : null, safe = (v: string | number) => String(v).replace(/[\r\n]+/g, " ").trim()
    const days = expiresIn(posterNode), rem = remainingValue(posterNode, currency)
    const unlocks = (m?.unlocks ?? []).map((u) => `- ${safe(unlockShortLabel(u))}: ${u.status === "ok" ? "解锁" : u.status === "org" ? "仅自制内容" : "未解锁"}`)
    const latency = probes.map((p) => p.ms !== null ? `- ${safe(p.name)}: ${p.ms} ms · 丢包 ${p.loss}%${p.jitter != null ? ` · 抖动 ${Math.round(p.jitter)} ms` : ""}` : `- ${safe(p.name)}: 超时 · 丢包 ${p.loss}%`)
    void copyText("node-markdown", [
      `# ${safe(posterNode.name)}`, "", `- 地区：${safe(posterNode.country || "未知")}`, `- 状态：${posterNode.online ? "在线" : "离线"}`, "",
      "## 节点配置", `- CPU：${safe(cpuName(posterNode.cpu_name) || "未知")} × ${posterNode.cpu_cores} 核`,
      `- 内存：${m ? pair(m.mem_used, m.mem_total) : bytes(posterNode.mem_total)}`, `- 磁盘：${m ? pair(m.disk_used, m.disk_total) : bytes(posterNode.disk_total)}`,
      `- 系统：${safe([osName(posterNode.os), posterNode.virt && posterNode.virt !== "none" ? posterNode.virt.toUpperCase() : "", posterNode.arch].filter(Boolean).join(" · ") || "未知")}`, "",
      "## 三网延迟", ...(latency.length ? latency : ["- 暂无近期探测数据"]), "",
      "## 流媒体 / AI 解锁", ...(unlocks.length ? unlocks : ["- 暂无解锁数据"]), `- IP 属性：${safe(ipNativeStatus(posterNode)?.label ?? "未知")}`, "",
      "## 到期与剩余价值",
      `- 续费：${posterNode.price > 0 ? `${money(posterNode.price, posterNode.currency)} / ${cycle(posterNode.billing_cycle)}` : "免费 / 自持"}`,
      `- 到期：${safe(posterNode.expires_at ? `${posterNode.expires_at}${days !== null ? `（${days < 0 ? `已过期 ${-days} 天` : `剩余 ${days} 天`}）` : ""}` : "永久有效")}`,
      `- 剩余价值：${rem !== null ? shortMoney(rem, currency) : posterNode.billing_cycle === "once" && posterNode.price > 0 ? "买断" : "—"}`,
      ...(includeWatermark ? ["", "---", "Powered by RustProbe · rustprobe.com"] : []),
    ].join("\n"))
  }

  const snippets = useMemo(() => {
    const title = node ? `${node.name} 状态` : `${siteName || "Server"} 状态总览`
    return [
      { key: "md", label: "Markdown (GitHub / 博客)", code: `![${title}](${fullBadgeUrl})` },
      { key: "bb", label: "BBCode (NodeSeek / HostLoc 论坛签名档)", code: `[img]${fullBadgeUrl}[/img]` },
      { key: "html", label: "HTML 嵌入代码", code: `<img src="${fullBadgeUrl}" alt="${title}" />` },
    ]
  }, [node, siteName, fullBadgeUrl])

  return (
    <div role="dialog" aria-modal="true" onClick={onClose} className="fixed inset-0 z-50 grid place-items-center bg-black/60 p-4 backdrop-blur-xs">
      <Stack onClick={(e) => e.stopPropagation()} className="surface w-full max-w-[710px] overflow-hidden p-5 shadow-2xl">
        <Toolbar className="border-b border-border/70 pb-3">
          <Row><IconShare className="size-4 text-brand" /><h3 className="text-sm font-semibold text-foreground">{node ? `${node.name} · 体检海报与状态徽章` : "全站动态 SVG 状态徽章"}</h3></Row>
          <Row>
            {node && (
              <div className="inline-flex rounded-lg bg-muted p-0.5 text-xs">
                {([["poster", "出鸡体检海报"], ["badge", "动态 SVG 徽章"]] as const).map(([k, label]) => (
                  <button key={k} type="button" onClick={() => setTab(k)} className={cn("rounded-md px-2.5 py-1 font-medium transition-colors", tab === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{label}</button>
                ))}
              </div>
            )}
            <button type="button" onClick={onClose} aria-label="关闭弹窗" className="inline-flex size-7 items-center justify-center rounded-lg text-muted-foreground hover:bg-muted hover:text-foreground"><IconX className="size-4" /></button>
          </Row>
        </Toolbar>

        {node && tab === "poster" ? (
          <Stack space={3.5}>
            <Toolbar className="text-xs">
              <span className="text-muted-foreground">2x Retina 超清渲染 · 适用于论坛剩余价值交易与主机体检分享</span>
              <div className="inline-flex items-center gap-1.5">
                <span className="text-muted-foreground">折算币种:</span>
                <div className="inline-flex rounded-lg border bg-muted/50 p-0.5 text-[11px]">
                  {CURRENCIES.map((c) => <button key={c} type="button" onClick={() => setCurrency(c)} className={cn("rounded px-1.5 py-0.5 font-medium transition-colors", currency === c ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{c}</button>)}
                </div>
              </div>
              <label className="inline-flex cursor-pointer items-center gap-1.5 text-muted-foreground">
                <input type="checkbox" checked={includeWatermark} onChange={(e) => setIncludeWatermark((e.target as HTMLInputElement).checked)} className="size-3.5 accent-brand" /><span>保留 RustProbe 水印</span>
              </label>
            </Toolbar>
            <div className="overflow-hidden rounded-2xl border border-border/80 bg-[#0b0e17] shadow-inner"><canvas ref={canvasRef} className="block h-auto w-full" /></div>
            <Cluster gap={2.5} className="justify-end pt-1">
              <button type="button" onClick={copyNodeMarkdown} className="inline-flex items-center gap-1.5 rounded-lg border bg-card px-3.5 py-2 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
                {copiedKey === "node-markdown" ? <><IconCheck className="size-3.5 text-online" /><span className="text-online">Markdown 已复制</span></> : <><IconCopy className="size-3.5 text-muted-foreground" /><span>一键复制 NodeSeek 格式 (Markdown)</span></>}
              </button>
              <button type="button" onClick={copyPosterImage} className="inline-flex items-center gap-1.5 rounded-lg border bg-card px-3.5 py-2 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
                {copiedKey === "poster-img" ? <><IconCheck className="size-3.5 text-online" /><span className="text-online">已复制图片到剪贴板</span></> : <><IconCopy className="size-3.5 text-muted-foreground" /><span>一键复制海报图片</span></>}
              </button>
              <button type="button" onClick={downloadPoster} className="inline-flex items-center gap-1.5 rounded-lg bg-primary px-4 py-2 text-xs font-medium text-primary-foreground shadow-xs transition-opacity hover:opacity-90">
                <IconDownload className="size-3.5" />下载高清 PNG 海报
              </button>
            </Cluster>
          </Stack>
        ) : (
          <Stack>
            <Toolbar className="text-xs">
              <span className="text-muted-foreground">实时服务端 SVG 矢量状态卡（15 秒缓存刷新），可嵌入论坛签名档或 GitHub README</span>
              <div className="inline-flex rounded-lg border bg-muted/50 p-0.5 text-[11px]">
                {([["dark", "曜石暗色"], ["light", "清透亮色"]] as const).map(([t, label]) => (
                  <button key={t} type="button" onClick={() => setBadgeTheme(t)} className={cn("rounded px-2 py-0.5 font-medium transition-colors", badgeTheme === t ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground")}>{label}</button>
                ))}
              </div>
            </Toolbar>
            <div className={cn("grid min-h-24 place-items-center rounded-xl border p-5 transition-colors", badgeTheme === "dark" ? "bg-[#0d1117]" : "bg-[#f8fafc]")}>
              <img src={svgPreviewUrl || badgePath} alt="Live SVG Status Badge" className="max-h-16 w-auto" />
            </div>
            <Stack space={2.5}>
              {snippets.map((s) => (
                <Stack key={s.key} space={1}>
                  <div className="text-[11px] font-medium text-muted-foreground">{s.label}</div>
                  <Row>
                    <input type="text" readOnly value={s.code} onFocus={(e) => (e.target as HTMLInputElement).select()} className="h-8 flex-1 rounded-lg border bg-muted/40 px-2.5 font-mono text-[11px] text-foreground focus:outline-none" />
                    <button type="button" onClick={() => copyText(s.key, s.code)} className="inline-flex h-8 shrink-0 items-center gap-1 rounded-lg border bg-card px-3 text-xs font-medium text-foreground hover:bg-accent">
                      {copiedKey === s.key ? <><IconCheck className="size-3.5 text-online" /><span className="text-online">已复制</span></> : <><IconCopy className="size-3.5 text-muted-foreground" /><span>复制</span></>}
                    </button>
                  </Row>
                </Stack>
              ))}
            </Stack>
          </Stack>
        )}
      </Stack>
    </div>
  )
}
