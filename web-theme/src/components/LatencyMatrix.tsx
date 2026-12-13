import { Cluster, Row, Split, Stack, Toolbar } from "@/components/Layout"
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks"
import { api, type LatencyMatrixResponse, type MatrixCell, type Node } from "@/lib/api"
import { buildDemoLatencyMatrix, isDemoShowcaseHost } from "@/lib/demoPreviewNodes"
import { CountryFlag } from "@/components/Badges"
import { IconDownload, IconLock, IconRefresh } from "@/components/Glyphs"
import { cn } from "@/lib/cn"
import { isInMaintenance } from "@/lib/format"

const WINDOWS = [{ hours: 1, label: "1 小时" }, { hours: 6, label: "6 小时" }, { hours: 24, label: "24 小时" }, { hours: 168, label: "7 天" }]
export type MatrixCarrierCategory = "all" | "ct" | "cu" | "cm" | "ai" | "other"
export type MatrixSortKey = "default" | "health" | "avg" | number
export type MatrixSortDir = "asc" | "desc"
export type RowAverageSummary = { avg: number; loss: number; validCount: number; totalCount: number }
export type NodeHealthSummary = { score: number; avgMs: number | null; avgJitter: number; avgLoss: number; validCount: number; totalCount: number }

const CARRIERS: readonly { key: MatrixCarrierCategory; label: string }[] = [
  { key: "all", label: "全部" }, { key: "ct", label: "电信" }, { key: "cu", label: "联通" }, { key: "cm", label: "移动" }, { key: "ai", label: "AI / 服务" }, { key: "other", label: "其他" },
]

export function classifyMatrixTask(task: { name: string; target?: string; kind?: string }): Exclude<MatrixCarrierCategory, "all"> {
  const s = `${task.name ?? ""} ${task.target ?? ""}`.toLowerCase()
  if (/电信|chinanet|chinatelecom|cn2|(?:^|[^a-z0-9])ct(?:[^a-z0-9]|$)/i.test(s)) return "ct"
  if (/联通|unicom|9929|4837|(?:^|[^a-z0-9])cu(?:[^a-z0-9]|$)/i.test(s)) return "cu"
  if (/移动|cmcc|cmin2|(?:^|[^a-z0-9])cmi?(?:[^a-z0-9]|$)/i.test(s)) return "cm"
  if (/openai|chatgpt|claude|anthropic|gemini|grok|perplexity|copilot|youtube|netflix|disney|tiktok|spotify|(?:^|[^a-z0-9])ai(?:[^a-z0-9]|$)/i.test(s) || task.kind === "http") return "ai"
  return "other"
}

const CYAN_PILL = "bg-[oklch(0.68_0.14_205/0.14)] text-[oklch(0.46_0.13_210)] dark:text-[oklch(0.78_0.13_205)] ring-[oklch(0.68_0.14_205/0.28)]"
const cellStyle = (c?: MatrixCell) => (!c || c.latest === null || c.latest < 0 || c.loss >= 100) ? "bg-danger/16 text-danger ring-danger/30" : (c.latest >= 220 || c.loss >= 10) ? "bg-danger/14 text-danger ring-danger/28" : (c.latest >= 120 || c.loss >= 3) ? "bg-warn/15 text-warn ring-warn/30" : c.latest >= 50 ? CYAN_PILL : "bg-online/14 text-online ring-online/28"
const httpStyle = (code: number) => (code >= 200 && code < 300 ? "bg-online/14 text-online ring-online/25" : code >= 300 && code < 400 ? "bg-brand/14 text-brand ring-brand/25" : "bg-danger/14 text-danger ring-danger/25")
const protoStyle = (k: string) => (k === "icmp" ? "bg-[oklch(0.68_0.16_165/0.14)] text-online ring-1 ring-inset ring-online/25" : k === "http" ? "bg-brand/12 text-brand ring-1 ring-inset ring-brand/25" : "bg-muted text-muted-foreground")
export const healthTone = (s: number) => (s >= 85 ? "bg-online/14 text-online ring-online/28" : s >= 65 ? CYAN_PILL : s >= 45 ? "bg-warn/15 text-warn ring-warn/30" : "bg-danger/16 text-danger ring-danger/30")
const swatchTone = (s: number) => (s >= 85 ? "bg-online" : s >= 65 ? "bg-[oklch(0.68_0.14_205)]" : s >= 45 ? "bg-warn" : "bg-danger")

export function computeNodeHealth(cells: Record<string, MatrixCell> | undefined, taskIds: readonly number[]): NodeHealthSummary | null {
  if (!cells || !taskIds.length) return null
  let sumMs = 0, sumJit = 0, nJit = 0, sumLoss = 0, valid = 0, total = 0
  for (const tid of taskIds) {
    const c = cells[String(tid)]
    if (!c) continue
    total++
    const loss = Number.isFinite(c.loss) ? Math.max(0, Math.min(100, c.loss)) : 100
    sumLoss += loss
    if (c.latest !== null && Number.isFinite(c.latest) && c.latest >= 0 && loss < 100) {
      sumMs += c.avg !== null && Number.isFinite(c.avg) && c.avg >= 0 ? c.avg : c.latest
      valid++
      if (c.jitter != null && Number.isFinite(c.jitter) && c.jitter >= 0) { sumJit += c.jitter; nJit++ }
    }
  }
  if (!total) return null
  const avgLoss = sumLoss / total
  if (!valid) return { score: 0, avgMs: null, avgJitter: 0, avgLoss, validCount: 0, totalCount: total }
  const avgMs = sumMs / valid
  const avgJitter = nJit ? sumJit / nJit : 0
  const penalty = ((total - valid) / total) * 55 + Math.min(45, avgLoss * 2.2) + Math.min(30, Math.max(0, avgMs - 50) * 0.12) + Math.min(20, Math.max(0, avgJitter - 8) * 0.45)
  return { score: Math.round(Math.max(0, Math.min(100, 100 - penalty))), avgMs, avgJitter, avgLoss, validCount: valid, totalCount: total }
}

export function computeDegradationHighlights<T extends { id: number; name: string }>(nodes: readonly T[], cellMap: ReadonlyMap<number, Record<string, MatrixCell>>, taskIds: readonly number[]) {
  const items = nodes.flatMap((node) => { const h = computeNodeHealth(cellMap.get(node.id), taskIds); return h ? [{ node, health: h }] : [] })
  const fleetAvgScore = items.length ? Math.round(items.reduce((s, it) => s + it.health.score, 0) / items.length) : null
  const topJitter = [...items].filter((it) => it.health.avgJitter >= 5).sort((a, b) => b.health.avgJitter - a.health.avgJitter).slice(0, 3)
  const topLoss = [...items].filter((it) => it.health.avgLoss >= 0.5 || it.health.validCount < it.health.totalCount).sort((a, b) => b.health.avgLoss - a.health.avgLoss || a.health.score - b.health.score).slice(0, 3)
  return { fleetAvgScore, items, topJitter, topLoss }
}

export function computeRowAverage(cells: Record<string, MatrixCell> | undefined, taskIds: readonly number[]): RowAverageSummary | null {
  if (!cells || !taskIds.length) return null
  let sum = 0, valid = 0, lossSum = 0, total = 0
  for (const tid of taskIds) {
    const c = cells[String(tid)]
    if (!c) continue
    total++
    const loss = Number.isFinite(c.loss) ? Math.max(0, Math.min(100, c.loss)) : 100
    lossSum += loss
    if (c.latest !== null && Number.isFinite(c.latest) && c.latest >= 0 && loss < 100) { sum += c.latest; valid++ }
  }
  return total ? { avg: valid ? sum / valid : -1, loss: lossSum / total, validCount: valid, totalCount: total } : null
}

export function sortMatrixNodes<T extends { id: number }>(nodes: readonly T[], cellMap: ReadonlyMap<number, Record<string, MatrixCell>>, taskIds: readonly number[], sortKey: MatrixSortKey, sortDir: MatrixSortDir): T[] {
  if (sortKey === "default") return [...nodes]
  const dir = sortDir === "asc" ? 1 : -1
  if (sortKey === "health") {
    const get = (id: number) => computeNodeHealth(cellMap.get(id), taskIds)?.score ?? null
    return [...nodes].sort((a, b) => {
      const sa = get(a.id), sb = get(b.id)
      return sa === null && sb === null ? 0 : sa === null ? 1 : sb === null ? -1 : (sa - sb) * dir
    })
  }
  if (sortKey === "avg") {
    const get = (id: number) => {
      const r = computeRowAverage(cellMap.get(id), taskIds)
      return !r || !r.validCount ? { deg: 2, ms: null as number | null } : { deg: r.validCount < r.totalCount ? 1 : 0, ms: r.avg }
    }
    return [...nodes].sort((a, b) => {
      const sa = get(a.id), sb = get(b.id)
      if (sa.deg !== sb.deg) return (sa.deg - sb.deg) * dir
      return sa.ms === null && sb.ms === null ? 0 : sa.ms === null ? dir : sb.ms === null ? -dir : (sa.ms - sb.ms) * dir
    })
  }
  const get = (id: number) => {
    const c = cellMap.get(id)?.[String(sortKey)]
    return !c || c.latest === null || c.latest < 0 || c.loss >= 100 ? null : c.latest
  }
  return [...nodes].sort((a, b) => {
    const va = get(a.id), vb = get(b.id)
    return va === null && vb === null ? 0 : va === null ? dir : vb === null ? -dir : (va - vb) * dir
  })
}

function rrect(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  const rad = Math.min(r, w / 2, h / 2)
  ctx.beginPath(); ctx.moveTo(x + rad, y)
  ctx.arcTo(x + w, y, x + w, y + h, rad); ctx.arcTo(x + w, y + h, x, y + h, rad); ctx.arcTo(x, y + h, x, y, rad); ctx.arcTo(x, y, x + w, y, rad)
  ctx.closePath()
}

function ellipsize(ctx: CanvasRenderingContext2D, s: string, maxW: number): string {
  if (ctx.measureText(s).width <= maxW) return s
  let n = s.length
  while (n > 1 && ctx.measureText(`${s.slice(0, n)}…`).width > maxW) n--
  return `${s.slice(0, n)}…`
}

function renderMatrixSnapshotPng(opts: { nodes: readonly Node[]; tasks: readonly LatencyMatrixResponse["tasks"][number][]; cellMap: ReadonlyMap<number, Record<string, MatrixCell>>; taskIds: readonly number[]; hoursLabel: string; carrierLabel: string; fleetAvgScore: number | null }) {
  if (typeof document === "undefined") return
  const root = document.documentElement
  const dark = root.dataset.studioTone ? root.dataset.studioTone === "dark" : root.classList.contains("dark")
  const p = dark
    ? { bg: "#0b1120", card: "#111a2e", head: "#162238", alt: "#0f182a", bd: "#23324d", fg: "#f1f5f9", mut: "#94a3b8", g: ["rgba(16,185,129,0.18)", "#34d399"], c: ["rgba(14,165,233,0.18)", "#38bdf8"], a: ["rgba(245,158,11,0.20)", "#fbbf24"], r: ["rgba(244,63,94,0.20)", "#fb7185"] }
    : { bg: "#f4f7fb", card: "#ffffff", head: "#f1f5f9", alt: "#f8fafc", bd: "#e2e8f0", fg: "#0f172a", mut: "#64748b", g: ["rgba(16,185,129,0.13)", "#047857"], c: ["rgba(14,165,233,0.13)", "#0369a1"], a: ["rgba(245,158,11,0.15)", "#b45309"], r: ["rgba(239,68,68,0.14)", "#be123c"] }

  const pad = 24, hdH = 66, thH = 42, rH = 38, ftH = 34, nW = 196, hW = 78, aW = 92
  const cols = opts.tasks.slice(0, 16)
  const tW = cols.length <= 6 ? 138 : 118
  const W = Math.max(760, nW + hW + aW + cols.length * tW + pad * 2)
  const H = pad * 2 + hdH + thH + opts.nodes.length * rH + ftH
  const dpr = Math.max(0.5, Math.min(2, 16000 / W, 16000 / H, Math.sqrt(16e6 / (W * H))))
  const cvs = document.createElement("canvas")
  cvs.width = Math.round(W * dpr); cvs.height = Math.round(H * dpr)
  const ctx = cvs.getContext("2d")
  if (!ctx) return
  ctx.scale(dpr, dpr)

  const sans = 'system-ui, -apple-system, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif'
  const mono = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
  const cW = W - pad * 2, cH = H - pad * 2, tTop = pad + hdH
  ctx.fillStyle = p.bg; ctx.fillRect(0, 0, W, H)
  rrect(ctx, pad, pad, cW, cH, 14); ctx.fillStyle = p.card; ctx.fill(); ctx.strokeStyle = p.bd; ctx.lineWidth = 1; ctx.stroke()

  ctx.textBaseline = "middle"; ctx.textAlign = "left"; ctx.fillStyle = p.fg; ctx.font = `700 17px ${sans}`
  ctx.fillText("三网延迟与节点健康评分对比图", pad + 20, pad + 26)
  const sub = [`筛选: ${opts.carrierLabel}`, `窗口: ${opts.hoursLabel}`, `${opts.nodes.length} 节点 · ${opts.tasks.length} 线路`, opts.fleetAvgScore !== null ? `全网健康均分 ${opts.fleetAvgScore}` : "", opts.tasks.length > 16 ? "(展示前 16 列)" : ""].filter(Boolean).join("  ·  ")
  ctx.fillStyle = p.mut; ctx.font = `500 11.5px ${sans}`; ctx.fillText(sub, pad + 20, pad + 48)
  ctx.textAlign = "right"; ctx.font = `500 11px ${mono}`; ctx.fillText(new Date().toLocaleString("zh-CN", { hour12: false }), pad + cW - 20, pad + 26)

  ctx.fillStyle = p.head; ctx.fillRect(pad + 1, tTop, cW - 2, thH)
  ctx.strokeStyle = p.bd; ctx.beginPath(); ctx.moveTo(pad, tTop); ctx.lineTo(pad + cW, tTop); ctx.moveTo(pad, tTop + thH); ctx.lineTo(pad + cW, tTop + thH); ctx.stroke()

  const xH = pad + nW, xA = xH + hW, xT = xA + aW
  ctx.fillStyle = p.fg; ctx.font = `600 12px ${sans}`; ctx.textAlign = "left"; ctx.fillText(`监控节点 (${opts.nodes.length})`, pad + 16, tTop + thH / 2)
  ctx.textAlign = "center"; ctx.fillText("健康分", xH + hW / 2, tTop + thH / 2); ctx.fillText("综合均值", xA + aW / 2, tTop + thH / 2)
  cols.forEach((t, i) => {
    const cx = xT + i * tW + tW / 2
    ctx.fillStyle = p.fg; ctx.font = `600 11.5px ${sans}`; ctx.fillText(ellipsize(ctx, String(t.name ?? ""), tW - 14), cx, tTop + 15)
    ctx.fillStyle = p.mut; ctx.font = `500 10px ${mono}`; ctx.fillText(String(t.kind ?? "tcp").toUpperCase(), cx, tTop + 30)
  })

  const cPal = (c?: MatrixCell) => (!c || c.latest === null || c.latest < 0 || c.loss >= 100 || c.latest >= 220 || c.loss >= 10) ? p.r : (c.latest >= 120 || c.loss >= 3) ? p.a : c.latest >= 50 ? p.c : p.g
  const sPal = (s: number) => (s >= 85 ? p.g : s >= 65 ? p.c : s >= 45 ? p.a : p.r)
  const pill = (x: number, y: number, w: number, h: number, [bg, fg]: string[], txt: string, bold = false) => {
    rrect(ctx, x, y, w, h, 6); ctx.fillStyle = bg; ctx.fill(); ctx.fillStyle = fg; ctx.font = `${bold ? 700 : 600} 11px ${mono}`; ctx.textAlign = "center"; ctx.fillText(txt, x + w / 2, y + h / 2 + 0.5)
  }

  opts.nodes.forEach((node, ri) => {
    const ry = tTop + thH + ri * rH
    if (ri % 2 === 1) { ctx.fillStyle = p.alt; ctx.fillRect(pad + 1, ry, cW - 2, rH) }
    ctx.strokeStyle = p.bd; ctx.beginPath(); ctx.moveTo(pad, ry + rH); ctx.lineTo(pad + cW, ry + rH); ctx.stroke()
    const cells = opts.cellMap.get(node.id) ?? {}
    const h = computeNodeHealth(cells, opts.taskIds)
    const avg = computeRowAverage(cells, opts.taskIds)
    ctx.beginPath(); ctx.arc(pad + 18, ry + rH / 2, 3.5, 0, 6.2832); ctx.fillStyle = node.online ? p.g[1] : p.r[1]; ctx.fill()
    const cc = (node.country ?? "").trim().toUpperCase()
    ctx.fillStyle = p.fg; ctx.font = `600 12px ${sans}`; ctx.textAlign = "left"
    ctx.fillText(ellipsize(ctx, cc ? `[${cc}] ${node.name}` : String(node.name ?? ""), nW - 34), pad + 28, ry + rH / 2 + 0.5)

    if (h) pill(xH + 12, ry + 7, hW - 24, rH - 14, sPal(h.score), `${h.score}`, true)
    else { ctx.fillStyle = p.mut; ctx.textAlign = "center"; ctx.fillText("—", xH + hW / 2, ry + rH / 2) }

    if (avg) pill(xA + 10, ry + 7, aW - 20, rH - 14, cPal({ latest: avg.validCount ? avg.avg : null, avg: avg.validCount ? avg.avg : null, loss: avg.validCount ? avg.loss : 100, jitter: null }), avg.validCount ? `${Math.round(avg.avg)}ms` : "超时", true)
    else { ctx.fillStyle = p.mut; ctx.textAlign = "center"; ctx.fillText("—", xA + aW / 2, ry + rH / 2) }

    cols.forEach((t, ci) => {
      const c = cells[String(t.id)]
      const cx = xT + ci * tW
      if (!c) { ctx.fillStyle = p.mut; ctx.textAlign = "center"; ctx.font = `500 11px ${mono}`; ctx.fillText("—", cx + tW / 2, ry + rH / 2); return }
      const ok = c.latest !== null && c.latest >= 0 && c.loss < 100
      const txt = ok ? `${Math.round(c.latest!)}ms${c.loss >= 0.1 ? ` ${c.loss.toFixed(0)}%` : c.jitter != null && c.jitter >= 1 ? ` ±${Math.round(c.jitter)}` : ""}` : "超时"
      pill(cx + 6, ry + 7, tW - 12, rH - 14, cPal(c), txt)
    })
  })

  const fy = pad + cH - ftH / 2
  ctx.fillStyle = p.mut; ctx.font = `500 11px ${sans}`; ctx.textAlign = "left"
  ctx.fillText(`RustProbe · © ${Math.max(2026, new Date().getFullYear())} GSDP${typeof location !== "undefined" && location.host ? ` · ${location.host}` : ""}`, pad + 20, fy)
  ctx.textAlign = "right"; ctx.fillText("健康分 0-100 综合评估延迟 / 抖动 / 丢包率", pad + cW - 20, fy)

  const fname = `rustprobe-matrix-${opts.hoursLabel.replace(/\s+/g, "")}.png`
  const dl = (u: string, rev: boolean) => { const a = document.createElement("a"); a.href = u; a.download = fname; a.click(); if (rev) setTimeout(() => URL.revokeObjectURL(u), 5000) }
  if (typeof cvs.toBlob === "function") cvs.toBlob((b) => (b ? dl(URL.createObjectURL(b), true) : (() => { try { dl(cvs.toDataURL("image/png"), false) } catch {} })()), "image/png")
  else { try { dl(cvs.toDataURL("image/png"), false) } catch {} }
}

export function LatencyMatrix({ nodes, onOpen, onWarmDetail }: { nodes: Node[]; onOpen: (id: number) => void; onWarmDetail: () => void }) {
  const [hours, setHours] = useState(24)
  const [carrier, setCarrier] = useState<MatrixCarrierCategory>("all")
  const [data, setData] = useState<LatencyMatrixResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [err, setErr] = useState("")
  const [sortKey, setSortKey] = useState<MatrixSortKey>("default")
  const [sortDir, setSortDir] = useState<MatrixSortDir>("asc")
  const [overflow, setOverflow] = useState(false)
  const [moreRight, setMoreRight] = useState(false)
  const seqRef = useRef(0)
  const scrollerRef = useRef<HTMLDivElement | null>(null)

  const load = useCallback((h: number, silent = false) => {
    const seq = ++seqRef.current
    if (!silent) setLoading(true)
    setErr("")
    api<LatencyMatrixResponse>(`/latency-matrix?hours=${h}`).then((r) => {
      if (seq !== seqRef.current) return
      setData((!r.tasks?.length && isDemoShowcaseHost()) ? buildDemoLatencyMatrix(h) : r); setLoading(false)
    }).catch((e: Error) => {
      if (seq !== seqRef.current) return
      if (isDemoShowcaseHost()) { setData(buildDemoLatencyMatrix(h)); setLoading(false); return }
      setErr(e.message); setLoading(false)
    })
  }, [])

  useEffect(() => {
    load(hours, false)
    const iv = setInterval(() => load(hours, true), 30_000)
    return () => { seqRef.current++; clearInterval(iv) }
  }, [hours, load])

  const cellMap = useMemo(() => new Map((data?.nodes ?? []).map((r) => [r.node_id, r.cells])), [data])
  const allMonitored = useMemo(() => nodes.filter((n) => Object.keys(cellMap.get(n.id) ?? {}).length > 0), [nodes, cellMap])
  const allTasks = useMemo(() => (!data?.tasks.length || !allMonitored.length) ? [] : data.tasks.filter((t) => allMonitored.some((n) => Boolean(cellMap.get(n.id)?.[String(t.id)]))), [data, allMonitored, cellMap])

  const counts = useMemo(() => {
    const c: Record<MatrixCarrierCategory, number> = { all: allTasks.length, ct: 0, cu: 0, cm: 0, ai: 0, other: 0 }
    for (const t of allTasks) c[classifyMatrixTask(t)]++
    return c
  }, [allTasks])

  const activeCarrier: MatrixCarrierCategory = carrier === "all" || counts[carrier] > 0 ? carrier : "all"
  const tasks = useMemo(() => (activeCarrier === "all" ? allTasks : allTasks.filter((t) => classifyMatrixTask(t) === activeCarrier)), [allTasks, activeCarrier])
  const taskIds = useMemo(() => tasks.map((t) => t.id), [tasks])
  const monitored = useMemo(() => (taskIds.length ? allMonitored.filter((n) => { const c = cellMap.get(n.id); return Boolean(c && taskIds.some((id) => Boolean(c[String(id)]))) }) : []), [allMonitored, cellMap, taskIds])
  const activeSort: MatrixSortKey = typeof sortKey === "number" && !taskIds.includes(sortKey) ? "default" : sortKey
  const sorted = useMemo(() => sortMatrixNodes(monitored, cellMap, taskIds, activeSort, sortDir), [monitored, cellMap, taskIds, activeSort, sortDir])
  const overview = useMemo(() => computeDegradationHighlights(monitored, cellMap, taskIds), [monitored, cellMap, taskIds])

  const toggleSort = useCallback((k: "health" | "avg" | number) => {
    const first: MatrixSortDir = k === "health" ? "desc" : "asc"
    const second: MatrixSortDir = k === "health" ? "asc" : "desc"
    if (activeSort !== k) { setSortKey(k); setSortDir(first) }
    else if (sortDir === first) setSortDir(second)
    else { setSortKey("default"); setSortDir("asc") }
  }, [activeSort, sortDir])

  const ready = !err && Boolean(data) && monitored.length > 0 && tasks.length > 0
  const syncScroll = useCallback(() => {
    const el = scrollerRef.current
    if (!el) { setOverflow(false); setMoreRight(false); return }
    setOverflow(el.scrollWidth - el.clientWidth > 8)
    setMoreRight(el.scrollWidth - el.clientWidth - el.scrollLeft > 8)
  }, [])

  useEffect(() => {
    if (!ready) { setOverflow(false); setMoreRight(false); return }
    syncScroll()
    const el = scrollerRef.current
    if (!el || typeof ResizeObserver === "undefined") return
    const ro = new ResizeObserver(syncScroll)
    ro.observe(el)
    return () => ro.disconnect()
  }, [ready, syncScroll, tasks.length, sorted.length])

  const sortArrow = (on: boolean) => <span aria-hidden="true" className={cn("text-[10px] leading-none transition-opacity", on ? "font-bold text-brand opacity-100" : "text-muted-foreground/45 opacity-0 group-hover:opacity-100")}>{on ? (sortDir === "asc" ? "↑" : "↓") : "↕"}</span>

  return (
    <Stack space={3}>
      <Toolbar gap={3} className="surface px-4 py-2.5 text-xs">
        <Cluster gap={3}>
          <span className="font-semibold text-foreground">三网延迟与服务可用性矩阵</span>
          <Cluster className="text-[11px] text-muted-foreground">
            {([["bg-online", "<50ms 极速"], ["bg-[oklch(0.68_0.14_205)]", "50–120ms 良好"], ["bg-warn", "120–220ms 偏高"], ["bg-danger", "≥220ms / 丢包"]] as const).map(([bg, txt]) => (
              <span key={txt} className="inline-flex items-center gap-1"><span className={`size-2 rounded-xs ${bg}`} /> {txt}</span>
            ))}
            <span className="text-muted-foreground/75">· ±ms 为往返抖动 · 点击列头排序</span>
          </Cluster>
        </Cluster>
        <Cluster>
          {ready && (
            <button type="button" onClick={() => renderMatrixSnapshotPng({ nodes: sorted, tasks, cellMap, taskIds, hoursLabel: WINDOWS.find((w) => w.hours === hours)?.label ?? `${hours}小时`, carrierLabel: CARRIERS.find((c) => c.key === activeCarrier)?.label ?? "全部", fleetAvgScore: overview.fleetAvgScore })} title="导出当前矩阵为高清对比图 (PNG)" className="inline-flex h-7 items-center gap-1.5 rounded-lg border bg-card px-2.5 text-[11px] font-medium text-foreground transition-colors hover:border-brand/50 hover:text-brand">
              <IconDownload className="size-3.5" /><span>导出对比图</span>
            </button>
          )}
          <div role="group" aria-label="统计时间窗口" className="inline-flex rounded-lg bg-muted p-0.5">
            {WINDOWS.map((w) => <button key={w.hours} type="button" aria-pressed={hours === w.hours} onClick={() => setHours(w.hours)} className={cn("rounded-md px-2 py-1 text-[11px] font-medium transition-colors", hours === w.hours ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{w.label}</button>)}
          </div>
          <button type="button" onClick={() => load(hours)} title="刷新矩阵" className="inline-flex size-7 items-center justify-center rounded-lg border bg-card text-muted-foreground transition-colors hover:text-foreground">
            <IconRefresh className={cn("size-3.5", loading && "animate-spin")} />
          </button>
        </Cluster>
      </Toolbar>

      {ready && (
        <div className="surface flex flex-col gap-2.5 px-4 py-2.5 text-xs">
          <Toolbar>
            <Cluster gap={1.5} role="group" aria-label="线路运营商筛选">
              {CARRIERS.filter((c) => c.key === "all" || counts[c.key] > 0).map((c) => {
                const on = activeCarrier === c.key
                return <button key={c.key} type="button" aria-pressed={on} onClick={() => setCarrier(c.key)} className={cn("inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11.5px] font-medium transition-colors", on ? "bg-primary text-primary-foreground shadow-2xs" : "bg-muted/70 text-muted-foreground hover:bg-muted hover:text-foreground")}><span>{c.label}</span><span className={cn("tnum text-[10.5px]", on ? "opacity-85" : "opacity-65")}>{counts[c.key]}</span></button>
              })}
            </Cluster>
            {overview.fleetAvgScore !== null && (
              <Cluster>
                <span className={cn("tnum inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-semibold ring-1 ring-inset", healthTone(overview.fleetAvgScore))}><span>全网健康均分</span><span>{overview.fleetAvgScore}</span></span>
                <Cluster gap={1} title="节点健康热力条（点击直达详情）">
                  {overview.items.map(({ node, health }) => <button key={node.id} type="button" onPointerEnter={onWarmDetail} onClick={() => onOpen(node.id)} title={`${node.name} · 健康分 ${health.score}/100${health.avgMs !== null ? ` · 均延迟 ${Math.round(health.avgMs)}ms` : " · 全超时"} · 抖动 ±${Math.round(health.avgJitter)}ms · 丢包 ${health.avgLoss.toFixed(1)}%`} className={cn("h-4 w-2.5 rounded-[3px] transition-transform hover:scale-125", swatchTone(health.score))} aria-label={`${node.name} 健康分 ${health.score}`} />)}
                </Cluster>
              </Cluster>
            )}
          </Toolbar>
          {(overview.topJitter.length > 0 || overview.topLoss.length > 0) && (
            <Cluster gap={0} className="gap-x-4 gap-y-1.5 border-t border-border/60 pt-2 text-[11px]">
              {overview.topJitter.length > 0 && (
                <Cluster gap={1.5}>
                  <span className="font-medium text-muted-foreground">抖动最大 Top {overview.topJitter.length}:</span>
                  {overview.topJitter.map(({ node, health }) => <button key={`jit-${node.id}`} type="button" onPointerEnter={onWarmDetail} onClick={() => onOpen(node.id)} className="tnum inline-flex items-center gap-1 rounded-md bg-warn/12 px-1.5 py-0.5 font-medium text-warn ring-1 ring-inset ring-warn/25 transition-colors hover:bg-warn/20"><span className="max-w-28 truncate">{node.name}</span><span>±{Math.round(health.avgJitter)}ms</span></button>)}
                </Cluster>
              )}
              {overview.topLoss.length > 0 && (
                <Cluster gap={1.5}>
                  <span className="font-medium text-muted-foreground">丢包偏高 Top {overview.topLoss.length}:</span>
                  {overview.topLoss.map(({ node, health }) => <button key={`loss-${node.id}`} type="button" onPointerEnter={onWarmDetail} onClick={() => onOpen(node.id)} className="tnum inline-flex items-center gap-1 rounded-md bg-danger/12 px-1.5 py-0.5 font-medium text-danger ring-1 ring-inset ring-danger/25 transition-colors hover:bg-danger/20"><span className="max-w-28 truncate">{node.name}</span><span>{health.avgLoss.toFixed(1)}%</span></button>)}
                </Cluster>
              )}
            </Cluster>
          )}
        </div>
      )}

      {err ? (
        <div className="surface py-12 text-center text-sm text-danger">获取延迟矩阵失败：{err}<button type="button" onClick={() => load(hours)} className="ml-2 underline">重试</button></div>
      ) : !data && loading ? <div className="surface h-64 animate-pulse bg-muted/40" />
      : !data || !data.tasks.length ? <div className="surface py-14 text-center text-sm text-muted-foreground">暂未配置探测任务，可在管理后台「探测任务」中添加三网 TCP / ICMP 或 HTTPS 服务监控。</div>
      : !monitored.length || !tasks.length ? <div className="surface py-14 text-center text-sm text-muted-foreground">当前筛选节点暂未绑定探测任务，可在管理后台「探测任务」中为节点勾选监控项。</div>
      : (
        <div className="surface relative overflow-hidden">
          {overflow && <Split gap={0} className="border-b border-border/60 bg-muted/25 px-3 py-1.5 text-[11px] text-muted-foreground sm:hidden"><span>共 {tasks.length} 条线路 · 点击列头可排序</span><span className="font-medium text-brand">{moreRight ? "左右滑动 →" : "已滑到底"}</span></Split>}
          <div ref={scrollerRef} onScroll={syncScroll} className="overflow-x-auto">
            <table className="w-full border-collapse text-xs">
              <thead>
                <tr className="border-b border-border/80 bg-muted/35">
                  <th className="sticky left-0 z-10 bg-card/95 px-3.5 py-3 text-left font-semibold text-foreground backdrop-blur-xs">监控节点 ({sorted.length})</th>
                  {([["health", "健康分", "0–100", "点击按节点综合健康评分 (0–100) 排序", "min-w-20 bg-muted/45 px-2 py-2.5 text-center align-top"], ["avg", "综合均值", "跨线路平均", "点击按各节点综合均延迟排序", "min-w-26 border-r border-border/60 bg-muted/45 px-2.5 py-2.5 text-center align-top"]] as const).map(([key, title, sub, tip, thCls]) => {
                    const on = activeSort === key
                    return (
                      <th key={key} aria-sort={on ? (sortDir === "asc" ? "ascending" : "descending") : "none"} className={thCls}>
                        <button type="button" onClick={() => toggleSort(key)} title={tip} className={cn("group mx-auto flex w-full flex-col items-center gap-0.5 rounded-md px-1 py-0.5 transition-colors hover:bg-accent/70", on && "bg-brand/10 ring-1 ring-inset ring-brand/25")}>
                          <span className="flex items-center gap-1 font-semibold text-foreground"><span>{title}</span>{sortArrow(on)}</span>
                          <span className="text-[10px] font-normal text-muted-foreground">{sub}</span>
                        </button>
                      </th>
                    )
                  })}
                  {tasks.map((t) => {
                    const on = activeSort === t.id
                    return (
                      <th key={t.id} aria-sort={on ? (sortDir === "asc" ? "ascending" : "descending") : "none"} className="min-w-34 px-2 py-2 text-center align-top sm:min-w-36 sm:px-2.5 sm:py-2.5">
                        <button type="button" onClick={() => toggleSort(t.id)} title={`点击按「${t.name}」延迟排序`} className={cn("group mx-auto flex w-full flex-col items-center gap-1 rounded-md px-1 py-0.5 transition-colors hover:bg-accent/70", on && "bg-brand/10 ring-1 ring-inset ring-brand/25")}>
                          <Row gap={1} className="font-semibold text-foreground"><span>{t.name}</span><span className={cn("rounded px-1.5 py-px text-[9px] font-semibold uppercase", protoStyle(t.kind))}>{t.kind}</span>{sortArrow(on)}</Row>
                          {(t.last_status !== null || t.cert_days !== null || t.last_jitter != null) && (
                            <Cluster gap={1} className="tnum justify-center text-[10px]">
                              {t.last_status !== null && <span className={cn("rounded px-1.5 py-px font-medium ring-1 ring-inset", httpStyle(t.last_status))}>{t.last_status} {t.last_status >= 200 && t.last_status < 300 ? "OK" : ""}</span>}
                              {t.cert_days !== null && <span title={`HTTPS TLS 证书剩余有效期 ${t.cert_days} 天`} className={cn("inline-flex items-center gap-0.5 rounded px-1.5 py-px font-medium ring-1 ring-inset", t.cert_days < 0 ? "bg-danger/15 text-danger ring-danger/30" : t.cert_days < 14 ? "bg-warn/18 text-warn ring-warn/35" : "bg-muted/80 text-muted-foreground ring-border")}><IconLock className="size-2.5" />{t.cert_days < 0 ? `过期${-t.cert_days}天` : `${t.cert_days}天`}</span>}
                              {t.last_jitter != null && t.last_status === null && <span className="text-muted-foreground">均值抖动 ±{Math.round(t.last_jitter)}ms</span>}
                            </Cluster>
                          )}
                        </button>
                      </th>
                    )
                  })}
                </tr>
              </thead>
              <tbody className="divide-y divide-border/60">
                {sorted.map((node) => {
                  const cells = cellMap.get(node.id) ?? {}
                  const maint = isInMaintenance(node)
                  const rh = computeNodeHealth(cells, taskIds)
                  const ra = computeRowAverage(cells, taskIds)
                  const avgCell: MatrixCell | undefined = ra ? { latest: ra.validCount ? ra.avg : null, avg: ra.validCount ? ra.avg : null, loss: ra.validCount ? ra.loss : 100, jitter: null } : undefined
                  return (
                    <tr key={node.id} className="transition-colors hover:bg-accent/40">
                      <td onPointerEnter={onWarmDetail} onClick={() => onOpen(node.id)} className="sticky left-0 z-1 cursor-pointer bg-card/95 px-3.5 py-2.5 font-medium text-foreground backdrop-blur-xs hover:text-brand">
                        <Row><span className={cn("size-2 shrink-0 rounded-full", maint ? "bg-maint" : node.online ? "bg-online" : "bg-danger")} /><CountryFlag code={node.country} /><span className="max-w-32 truncate sm:max-w-44" title={node.name}>{node.name}</span></Row>
                      </td>
                      <td className="bg-muted/15 p-1.5 text-center">
                        {rh ? <div onClick={() => onOpen(node.id)} title={`${node.name} 健康评分: ${rh.score}/100${rh.avgMs !== null ? ` · 均值 ${Math.round(rh.avgMs)}ms` : " · 全超时"} · 抖动 ±${Math.round(rh.avgJitter)}ms · 丢包 ${rh.avgLoss.toFixed(1)}%`} className={cn("tnum mx-auto flex cursor-pointer items-center justify-center rounded-md px-2 py-1.5 font-bold ring-1 ring-inset transition-transform hover:scale-[1.03]", healthTone(rh.score))}>{rh.score}</div> : <span className="text-muted-foreground/45">—</span>}
                      </td>
                      <td className="border-r border-border/60 bg-muted/15 p-1.5 text-center">
                        {ra ? <div onClick={() => onOpen(node.id)} title={ra.validCount ? `${node.name} 综合均延迟: ${Math.round(ra.avg)} ms (${ra.validCount}/${ra.totalCount} 条有效线路 · 平均丢包 ${ra.loss.toFixed(1)}%)` : `${node.name} 所有已绑定线路均超时`} className={cn("tnum mx-auto flex cursor-pointer items-center justify-center gap-1 rounded-md px-2 py-1.5 font-semibold ring-1 ring-inset transition-transform hover:scale-[1.02]", cellStyle(avgCell))}><span>{ra.validCount ? `${Math.round(ra.avg)} ms` : "超时"}</span></div> : <span className="text-muted-foreground/45">—</span>}
                      </td>
                      {tasks.map((t) => {
                        const c = cells[String(t.id)]
                        const ok = c && c.latest !== null && c.latest >= 0 && c.loss < 100
                        return (
                          <td key={t.id} className="p-1.5 text-center">
                            {c ? (
                              <div onClick={() => onOpen(node.id)} title={ok ? `${node.name} → ${t.name} (${t.kind.toUpperCase()})\n最新: ${c.latest} ms · 均值: ${c.avg ?? "—"} ms${c.jitter != null ? ` · 抖动: ±${c.jitter} ms` : ""} · 丢包: ${c.loss.toFixed(1)}%` : `${node.name} → ${t.name}\n探测超时或节点离线 (丢包 ${c.loss.toFixed(0)}%)`} className={cn("tnum mx-auto flex cursor-pointer items-center justify-center gap-1 rounded-md px-2 py-1.5 font-medium ring-1 ring-inset transition-transform hover:scale-[1.02]", cellStyle(c))}>
                                <span>{ok ? `${Math.round(c.latest!)} ms` : "超时"}</span>
                                {ok && c.jitter != null && c.jitter >= 0 && <span className="text-[10px] opacity-75">±{Math.round(c.jitter)}</span>}
                                {c.loss >= 0.05 && ok && <span className="text-[10px] font-semibold opacity-90">· {c.loss.toFixed(1)}%</span>}
                              </div>
                            ) : <span className="text-muted-foreground/45">—</span>}
                          </td>
                        )
                      })}
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
          {moreRight && <div aria-hidden="true" className="pointer-events-none absolute inset-y-0 right-0 z-10 w-6 bg-gradient-to-l from-card/90 to-transparent sm:hidden" />}
        </div>
      )}
    </Stack>
  )
}
