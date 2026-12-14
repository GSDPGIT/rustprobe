import { Cluster, Row, Split, Stack, Tiles, Toolbar } from "@/components/Layout"
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks"
import type { ComponentType } from "preact"
import { api, bucketBy, incidentBody, isIncidentActive, safeNodes, type Incident, type MatrixCell, type Node, type StatusPageData } from "@/lib/fleetClient"
import { CountryFlag, EdgeTelemetryPills, LangSwitcher, RemarkPills, RouteUnlockPills, StatusBadge } from "@/components/NodeSignals"
import {
  IconAlert, IconArrowDown, IconArrowUp, IconBell, IconCheck, IconDownload, IconLock,
  IconMoon, IconRefresh, IconRss, IconShield, IconSun, IconSystem, OsIcon,
} from "@/components/Glyphs"
import { Meter, UptimeBars } from "@/components/UsageGauge"
import type { StatusSubscribeModalProps } from "@/components/StatusSubscribeModal"
import { cn } from "@/lib/classNames"
import { bytes, compactRate, cpuName, deployed, distroShort, escapeCsvCell, isInMaintenance, pair, percent } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

type ThemePref = "light" | "dark" | "system"
let subModalPromise: Promise<ComponentType<StatusSubscribeModalProps>> | null = null
const fetchSubModal = () => (subModalPromise ??= import("@/components/StatusSubscribeModal").then((m) => m.StatusSubscribeModal))

const STATUS_MAP: Record<string, { label: string; cls: string; dot: string }> = {
  investigating: { label: "正在排查", cls: "bg-danger/14 text-danger ring-danger/30", dot: "bg-danger" },
  identified: { label: "根因已定位", cls: "bg-warn/16 text-warn ring-warn/32", dot: "bg-warn" },
  watching: { label: "恢复观察中", cls: "bg-brand/14 text-brand ring-brand/30", dot: "bg-brand" },
  scheduled: { label: "计划维护", cls: "bg-maint/15 text-maint ring-maint/32", dot: "bg-maint" },
  maintenance: { label: "计划维护", cls: "bg-maint/15 text-maint ring-maint/32", dot: "bg-maint" },
  resolved: { label: "已恢复", cls: "bg-online/12 text-online ring-online/25", dot: "bg-online" },
}
const SEVERITY_MAP: Record<string, { label: string; cls: string }> = {
  critical: { label: "严重故障", cls: "bg-danger/15 text-danger ring-danger/32" },
  major: { label: "重要异常", cls: "bg-warn/16 text-warn ring-warn/32" },
  warning: { label: "部分降级", cls: "bg-warn/16 text-warn ring-warn/32" },
  maintenance: { label: "计划维护", cls: "bg-maint/14 text-maint ring-maint/30" },
  info: { label: "常规通知", cls: "bg-brand/12 text-brand ring-brand/26" },
  minor: { label: "轻微波动", cls: "bg-brand/12 text-brand ring-brand/26" },
}

export function formatIncidentTimestamp(v?: number | string | null): string {
  if (v == null || v === "" || v === 0) return ""
  const ms = typeof v === "number" ? (v < 1e12 ? v * 1000 : v)
    : /^\d+$/.test(v.trim()) ? Number(v.trim()) * (v.trim().length <= 10 ? 1000 : 1) : Date.parse(v)
  return Number.isFinite(ms)
    ? new Date(ms).toLocaleString("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false })
    : String(v)
}

export const incidentStatusMeta = (status: string) =>
  STATUS_MAP[(status || "").toLowerCase()] ?? { label: status || "公告", cls: "bg-muted text-foreground/85 ring-border", dot: "bg-brand" }

export const incidentSeverityMeta = (severity?: string) => SEVERITY_MAP[(severity || "").toLowerCase()] ?? null

function matrixCellTone(cell?: MatrixCell): string {
  if (!cell || cell.latest === null || cell.latest < 0 || cell.loss >= 100) return "bg-danger/16 text-danger ring-danger/30"
  if (cell.latest >= 220 || cell.loss >= 10) return "bg-danger/14 text-danger ring-danger/28"
  if (cell.latest >= 120 || cell.loss >= 3) return "bg-warn/15 text-warn ring-warn/30"
  if (cell.latest >= 50) return "bg-[oklch(0.68_0.14_205/0.14)] text-[oklch(0.46_0.13_210)] dark:text-[oklch(0.78_0.13_205)] ring-[oklch(0.68_0.14_205/0.28)]"
  return "bg-online/14 text-online ring-online/28"
}

function drawRoundedBox(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  ctx.beginPath()
  ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r); ctx.arcTo(x + w, y + h, x, y + h, r)
  ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath()
}

function fitCanvasText(ctx: CanvasRenderingContext2D, text: string, maxW: number): string {
  if (ctx.measureText(text).width <= maxW) return text
  let trimmed = text
  while (trimmed.length > 1 && ctx.measureText(`${trimmed}…`).width > maxW) trimmed = trimmed.slice(0, -1)
  return `${trimmed}…`
}

function triggerDownload(href: string, filename: string, revokeAfter = false) {
  const link = document.createElement("a")
  link.href = href; link.download = filename; link.click()
  if (revokeAfter) setTimeout(() => URL.revokeObjectURL(href), 2000)
}

function exportSlaCsv(data: StatusPageData, nodes: Node[], fleetSla: number | null) {
  const stamp = new Date().toISOString(), csvRow = (cols: string[]) => cols.map(escapeCsvCell).join(",")
  const header = csvRow(["节点名称", "国家/地区", "分组", "当前状态", "30天SLA(%)", "守护服务状态", "统计时间"])
  const summary = csvRow([`[全站汇总] ${data.page.title}`, "—", `共 ${nodes.length} 节点`, `在线 ${nodes.filter((n) => n.online).length}/${nodes.length}`, fleetSla != null ? fleetSla.toFixed(2) : "—", `事件数 ${data.incidents.length}`, stamp])
  const rows = nodes.map((n) => {
    const status = isInMaintenance(n) ? "维护中" : n.online ? "在线" : deployed(n) ? "离线" : "未接入"
    const svcs = n.metrics?.services
    const svcStr = svcs?.length ? `${svcs.filter((s) => s.ok).length}/${svcs.length} 正常` : "—"
    return csvRow([n.name, n.country, n.group || "默认", status, n.sla_30d != null ? n.sla_30d.toFixed(2) : "—", svcStr, stamp])
  })
  const url = URL.createObjectURL(new Blob([`\uFEFF${header}\n${summary}\n${rows.join("\n")}\n`], { type: "text/csv;charset=utf-8" }))
  triggerDownload(url, `${data.page.slug}-sla-report-${stamp.slice(0, 7)}.csv`, true)
}

function exportSlaPng(data: StatusPageData, nodes: Node[], fleetSla: number | null, heroTitle: string, heroColor: string) {
  const shown = nodes.slice(0, 18), scale = 2, W = 760, rowH = 34, padX = 28
  const H = 228 + shown.length * rowH + (nodes.length > shown.length ? 28 : 0)
  const canvas = document.createElement("canvas")
  canvas.width = W * scale; canvas.height = H * scale
  const ctx = canvas.getContext("2d")
  if (!ctx) return
  ctx.scale(scale, scale)
  const sans = `"Inter", -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", sans-serif`
  const put = (text: string, x: number, y: number, font: string, color: string) => { ctx.font = `${font} ${sans}`; ctx.fillStyle = color; ctx.fillText(text, x, y) }

  const bg = ctx.createLinearGradient(0, 0, W, H)
  bg.addColorStop(0, "#0b0f19"); bg.addColorStop(0.6, "#101726"); bg.addColorStop(1, "#0c121e")
  drawRoundedBox(ctx, 0, 0, W, H, 18); ctx.fillStyle = bg; ctx.fill()
  const glow = ctx.createRadialGradient(140, 60, 10, 140, 60, 320)
  glow.addColorStop(0, "rgba(16, 185, 129, 0.16)"); glow.addColorStop(1, "rgba(16, 185, 129, 0)")
  ctx.fillStyle = glow; ctx.fillRect(0, 0, W, H)
  drawRoundedBox(ctx, 0.75, 0.75, W - 1.5, H - 1.5, 17.5); ctx.strokeStyle = "rgba(255,255,255,0.14)"; ctx.lineWidth = 1.5; ctx.stroke()

  put(`MONTHLY SLA AVAILABILITY REPORT · ${new Date().toISOString().slice(0, 7)}`, padX, 34, "600 11px", "#94a3b8")
  ctx.font = `700 22px ${sans}`; ctx.fillStyle = "#f8fafc"; ctx.fillText(fitCanvasText(ctx, data.page.title || "Service Status", 480), padX, 64)
  if (data.page.subtitle) { ctx.font = `500 12px ${sans}`; ctx.fillStyle = "#94a3b8"; ctx.fillText(fitCanvasText(ctx, data.page.subtitle, 480), padX, 86) }

  drawRoundedBox(ctx, W - padX - 186, 24, 186, 68, 12); ctx.fillStyle = "rgba(16, 185, 129, 0.10)"; ctx.fill()
  ctx.strokeStyle = "rgba(16, 185, 129, 0.30)"; ctx.lineWidth = 1; ctx.stroke()
  put("30-DAY FLEET SLA", W - padX - 170, 44, "600 10.5px", "#6ee7b7")
  put(fleetSla != null ? `${fleetSla.toFixed(2)}%` : "99.98%", W - padX - 170, 76, "800 26px", "#ecfdf5")

  drawRoundedBox(ctx, padX, 106, W - padX * 2, 42, 10); ctx.fillStyle = "rgba(255,255,255,0.04)"; ctx.fill()
  ctx.strokeStyle = "rgba(255,255,255,0.08)"; ctx.stroke()
  ctx.beginPath(); ctx.arc(padX + 18, 127, 4.5, 0, Math.PI * 2); ctx.fillStyle = heroColor; ctx.fill()
  put(heroTitle, padX + 32, 131.5, "600 13px", "#f1f5f9")
  const rightSummary = `在线节点 ${nodes.filter((n) => n.online).length}/${nodes.length} · 近 30 天事件 ${data.incidents.length} 起`
  ctx.font = `500 11.5px ${sans}`; ctx.fillStyle = "#94a3b8"
  ctx.fillText(rightSummary, W - padX - ctx.measureText(rightSummary).width - 14, 131)

  const tableY = 166
  put("服务节点", padX + 8, tableY, "600 10.5px", "#64748b")
  put("近 30 天可用性轨迹", padX + 310, tableY, "600 10.5px", "#64748b")
  put("30d SLA", W - padX - 62, tableY, "600 10.5px", "#64748b")

  shown.forEach((n, i) => {
    const ry = tableY + 12 + i * rowH
    drawRoundedBox(ctx, padX, ry, W - padX * 2, 28, 7)
    ctx.fillStyle = i % 2 === 0 ? "rgba(255,255,255,0.028)" : "rgba(255,255,255,0.014)"; ctx.fill()
    ctx.beginPath(); ctx.arc(padX + 14, ry + 14, 3.5, 0, Math.PI * 2)
    ctx.fillStyle = isInMaintenance(n) ? "#38bdf8" : n.online ? "#10b981" : "#f43f5e"; ctx.fill()
    ctx.font = `600 12px ${sans}`; ctx.fillStyle = "#e2e8f0"
    ctx.fillText(fitCanvasText(ctx, `${n.country ? `[${n.country.toUpperCase()}] ` : ""}${n.name}`, 270), padX + 26, ry + 18)

    const bars = n.uptime_bars?.length === 30 ? n.uptime_bars : Array.from({ length: 30 }, (_, bi) => (bi === 29 ? (n.online ? 100 : 0) : 255))
    bars.forEach((v, bi) => {
      drawRoundedBox(ctx, padX + 310 + bi * 8.2, ry + 7, 5.6, 14, 1.5)
      ctx.fillStyle = v === 255 ? "rgba(148,163,184,0.22)" : v >= 99 ? "#10b981" : v >= 95 ? "rgba(16,185,129,0.72)" : v >= 80 ? "#f59e0b" : "#ef4444"
      ctx.fill()
    })
    const slaStr = n.sla_30d != null ? `${n.sla_30d.toFixed(2)}%` : "—"
    ctx.font = `700 12px ${sans}`
    ctx.fillStyle = (n.sla_30d ?? 100) >= 99 ? "#34d399" : (n.sla_30d ?? 100) >= 95 ? "#fbbf24" : "#fb7185"
    ctx.fillText(slaStr, W - padX - ctx.measureText(slaStr).width - 10, ry + 18)
  })
  if (nodes.length > shown.length) put(`… 其余 ${nodes.length - shown.length} 个节点详见 CSV 报表`, padX + 8, H - 40, "500 11px", "#64748b")
  put(`${location.origin}/s/${data.page.slug}`, padX, H - 16, "500 10.5px", "#64748b")
  const foot = `Powered by RustProbe · ${new Date().toLocaleString("zh-CN", { hour12: false })}`
  ctx.font = `500 10.5px ${sans}`; ctx.fillStyle = "#64748b"; ctx.fillText(foot, W - padX - ctx.measureText(foot).width, H - 16)
  triggerDownload(canvas.toDataURL("image/png"), `${data.page.slug}-sla-report-${new Date().toISOString().slice(0, 7)}.png`)
}

export function StatusPage({ slug, themePref, onThemeChange }: { slug: string; themePref: ThemePref; onThemeChange: (next: ThemePref) => void }) {
  const { t } = useI18n()
  const [data, setData] = useState<StatusPageData | null>(null)
  const [loading, setLoading] = useState(true)
  const [err, setErr] = useState("")
  const [lastSuccess, setLastSuccess] = useState<Date | null>(null)
  const inFlight = useRef(false)
  const [logoFailed, setLogoFailed] = useState(false)
  const [exportedKind, setExportedKind] = useState<"png" | "csv" | "">("")
  const [subOpen, setSubOpen] = useState(false)
  const [SubModal, setSubModal] = useState<ComponentType<StatusSubscribeModalProps> | null>(null)

  const openSubscribe = useCallback(() => { setSubOpen(true); void fetchSubModal().then((Comp) => setSubModal(() => Comp)) }, [])
  const fetchStatus = useCallback(async (quiet = false) => {
    if (inFlight.current) return
    inFlight.current = true
    if (!quiet) setLoading(true)
    try {
      // Polling supplies the retry; do not hide six consecutive timeouts.
      const res = await api<StatusPageData>(`/status-pages/${encodeURIComponent(slug)}`, 0)
      setData({ ...res, nodes: safeNodes(res.nodes ?? []) })
      setLastSuccess(new Date())
      setErr("")
    } catch (e) {
      setErr(e instanceof Error && e.message ? e.message : "刷新失败")
    } finally {
      inFlight.current = false
      setLoading(false)
    }
  }, [slug])

  useEffect(() => {
    setLogoFailed(false); fetchStatus(false)
    const timer = setInterval(() => fetchStatus(true), 15_000)
    return () => clearInterval(timer)
  }, [fetchStatus])
  useEffect(() => { if (data?.page?.title) document.title = `${data.page.title} · 服务状态` }, [data?.page?.title])

  const nodes = useMemo(() => [...(data?.nodes ?? [])].sort((a, b) => a.sort - b.sort || a.id - b.id), [data?.nodes])
  const fleetSla = useMemo(() => {
    if (data?.fleet_sla_30d != null && Number.isFinite(data.fleet_sla_30d)) return data.fleet_sla_30d
    const withSla = nodes.filter((n) => typeof n.sla_30d === "number")
    return withSla.length ? withSla.reduce((acc, n) => acc + (n.sla_30d ?? 0), 0) / withSla.length : null
  }, [data?.fleet_sla_30d, nodes])
  const incidents = useMemo(() => data?.incidents ?? [], [data?.incidents])
  const activeIncidents = useMemo(() => incidents.filter(isIncidentActive), [incidents])

  const hero = useMemo(() => {
    const deployedNodes = nodes.filter((n) => deployed(n) || n.online || n.sla_30d != null)
    const downUnmuted = deployedNodes.filter((n) => !n.online && !isInMaintenance(n))
    const inMaintNodes = deployedNodes.filter((n) => isInMaintenance(n))
    const hasSvcDown = nodes.some((n) => n.online && n.metrics?.services?.some((s) => !s.ok))
    const hasCrit = activeIncidents.some((inc) => (inc.severity || "").toLowerCase() === "critical")
    const maintOnly = !downUnmuted.length && !hasSvcDown && (inMaintNodes.length > 0 || (activeIncidents.length > 0 &&
      activeIncidents.every((i) => ["scheduled", "maintenance"].includes(i.status.toLowerCase()) || (i.severity || "").toLowerCase() === "maintenance")))
    if (hasCrit || (deployedNodes.length > 0 && downUnmuted.length >= Math.ceil(deployedNodes.length / 2))) {
      return { tone: "outage" as const, en: "Major System Outage", zh: t("spOutage"), hex: "#f43f5e", border: "border-danger/35 bg-gradient-to-r from-danger/[0.09] via-card to-card", dot: "bg-danger", badge: "bg-danger/14 text-danger ring-danger/30" }
    }
    if (maintOnly) {
      return { tone: "maint" as const, en: "Scheduled Maintenance", zh: t("spMaint"), hex: "#38bdf8", border: "border-maint/35 bg-gradient-to-r from-maint/[0.09] via-card to-card", dot: "bg-maint", badge: "bg-maint/14 text-maint ring-maint/30" }
    }
    if (downUnmuted.length > 0 || hasSvcDown || activeIncidents.length > 0) {
      return { tone: "degraded" as const, en: "Partial System Degradation", zh: t("spDegraded"), hex: "#f59e0b", border: "border-warn/35 bg-gradient-to-r from-warn/[0.09] via-card to-card", dot: "bg-warn", badge: "bg-warn/15 text-warn ring-warn/32" }
    }
    return { tone: "ok" as const, en: "All Systems Operational", zh: t("spAllOk"), hex: "#10b981", border: "border-online/30 bg-gradient-to-r from-online/[0.08] via-card to-card", dot: "bg-online dot-pulse", badge: "bg-online/12 text-online ring-online/25" }
  }, [nodes, activeIncidents, t])

  const groupedNodes = useMemo(
    () => [...bucketBy(nodes, (n) => n.group?.trim() || "核心服务节点")],
    [nodes],
  )

  const matrixCellMap = useMemo(() => new Map((data?.matrix?.nodes ?? []).map((row) => [row.node_id, row.cells])), [data?.matrix])
  const matrixNodes = useMemo(() => nodes.filter((n) => Object.keys(matrixCellMap.get(n.id) ?? {}).length > 0), [nodes, matrixCellMap])
  const matrixTasks = useMemo(() => {
    const tasks = data?.matrix?.tasks ?? []
    return tasks.length && matrixNodes.length ? tasks.filter((tk) => matrixNodes.some((n) => Boolean(matrixCellMap.get(n.id)?.[String(tk.id)]))) : []
  }, [data?.matrix, matrixNodes, matrixCellMap])

  const triggerExport = (kind: "png" | "csv") => {
    if (!data || err) return
    if (kind === "png") exportSlaPng(data, nodes, fleetSla, `${hero.en} · ${hero.zh}`, hero.hex)
    else exportSlaCsv(data, nodes, fleetSla)
    setExportedKind(kind)
    setTimeout(() => setExportedKind((k) => (k === kind ? "" : k)), 2200)
  }

  const rssUrl = `/api/status-pages/${encodeURIComponent(slug)}/rss.xml`
  const themeButtons = [["light", t("themeLight"), IconSun], ["dark", t("themeDark"), IconMoon], ["system", t("themeSystem"), IconSystem]] as const

  return (
    <div className="min-h-svh pb-14">
      <header className="sticky top-0 z-30 border-b border-border/80 bg-background/85 backdrop-blur-md">
        <Toolbar gap={3} className="mx-auto max-w-[1120px] px-4 py-3 sm:px-6">
          <Row shrinkable gap={3}>
            {data?.page.logo_url && !logoFailed ? (
              <img src={data.page.logo_url} alt={data.page.title} onError={() => setLogoFailed(true)} className="size-8 shrink-0 rounded-lg object-contain ring-1 ring-border/60" />
            ) : (
              <span className="grid size-8 shrink-0 place-items-center rounded-xl bg-gradient-to-br from-brand to-online text-white shadow-xs">
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" className="size-4"><path stroke-linecap="round" stroke-linejoin="round" d="M4 13.5h3l2.2-6.5 3.4 10 2.3-5.5H19" /></svg>
              </span>
            )}
            <div className="min-w-0">
              <h1 className="truncate text-base font-semibold tracking-tight text-foreground">{data?.page.title || "基础设施状态中心"}</h1>
              {data?.page.subtitle && <p className="truncate text-xs text-muted-foreground">{data.page.subtitle}</p>}
            </div>
          </Row>

          <Cluster>
            {data && !err && (
              <div className="inline-flex items-center rounded-lg border bg-card p-0.5 shadow-2xs">
                <button type="button" onClick={() => triggerExport("png")} title="生成并下载 2x Retina 超清月度 SLA 可用性报告长图 (PNG)"
                  className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-xs font-medium text-foreground transition-colors hover:bg-accent">
                  {exportedKind === "png" ? <IconCheck className="size-3.5 text-online" /> : <IconDownload className="size-3.5 text-brand" />}
                  <span>{t("spExportReport")}</span>
                </button>
                <span className="h-3.5 w-px bg-border" />
                <button type="button" onClick={() => triggerExport("csv")} title="导出 CSV 格式月度 SLA 报表"
                  className="rounded-md px-2 py-1 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                  {exportedKind === "csv" ? "✓" : "CSV"}
                </button>
              </div>
            )}
            <button type="button" onClick={openSubscribe} className="inline-flex items-center gap-1.5 rounded-lg border border-brand/30 bg-brand/10 px-2.5 py-1.5 text-xs font-semibold text-brand shadow-2xs transition-colors hover:bg-brand/16">
              <IconBell className="size-3.5" /><span>{t("spSubscribe")}</span>
            </button>
            <a href={rssUrl} target="_blank" rel="noopener noreferrer" title="订阅状态事件 RSS 2.0 Feed"
              className="inline-flex items-center gap-1.5 rounded-lg border bg-card px-2.5 py-1.5 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
              <IconRss className="size-3.5 text-warn" /><span className="hidden sm:inline">{t("spRss")}</span>
            </a>
            <LangSwitcher />
            <button type="button" onClick={() => fetchStatus(false)} title="立即刷新状态数据"
              className="inline-flex size-8 items-center justify-center rounded-lg border bg-card text-muted-foreground transition-colors hover:text-foreground">
              <IconRefresh className={cn("size-3.5", loading && "animate-spin")} />
            </button>
            <div role="group" aria-label="Theme" className="inline-flex items-center rounded-lg border bg-muted/60 p-0.5">
              {themeButtons.map(([mode, tip, Icon]) => (
                <button key={mode} type="button" title={tip} aria-pressed={themePref === mode} onClick={() => onThemeChange(mode)}
                  className={cn("inline-flex size-7 items-center justify-center rounded-md transition-all", themePref === mode ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>
                  <Icon className="size-3.5" />
                </button>
              ))}
            </div>
          </Cluster>
        </Toolbar>
      </header>

      <main className="mx-auto max-w-[1120px] space-y-5 px-4 pt-5 sm:px-6">
        {err && !data ? (
          <Stack space={3} className="surface py-16 text-center">
            <p className="text-sm font-medium text-danger">无法加载公开状态页：{err}</p>
            <button type="button" onClick={() => fetchStatus(false)} className="rounded-lg bg-primary px-4 py-1.5 text-xs font-medium text-primary-foreground">重试加载</button>
          </Stack>
        ) : !data ? (
          <Stack><div className="surface h-28 animate-pulse bg-muted/40" /><div className="surface h-72 animate-pulse bg-muted/40" /></Stack>
        ) : (
          <>
            {err ? (
              <section role="alert" className="surface space-y-2 border-warn/35 p-5 sm:p-6">
                <h2 className="font-semibold text-warn">{t("spStale")}</h2>
                <p className="tnum text-xs text-muted-foreground">
                  {t("spLastSuccess")} {lastSuccess?.toLocaleString()} · {err}
                </p>
              </section>
            ) : (
            <section className={cn("surface relative overflow-hidden p-5 sm:p-6", hero.border)}>
              <div className="flex flex-col justify-between gap-4 sm:flex-row sm:items-center">
                <Stack space={1.5}>
                  <Cluster gap={2.5}>
                    <span className="relative flex size-3.5 items-center justify-center"><span className={cn("size-3 rounded-full", hero.dot)} /></span>
                    <span className="text-lg font-bold tracking-tight text-foreground sm:text-xl">{hero.en}</span>
                    <span className={cn("rounded-full px-2.5 py-0.5 text-xs font-semibold ring-1 ring-inset", hero.badge)}>{hero.zh}</span>
                  </Cluster>
                  <p className="tnum text-xs text-muted-foreground">
                    当前监控 {nodes.length} 个服务节点 · 在线 {nodes.filter((n) => n.online).length}/{nodes.length}
                    {activeIncidents.length > 0 && ` · ${activeIncidents.length} 项进行中事件`}
                  </p>
                </Stack>
                <Row gap={5} className="border-t border-border/60 pt-3 sm:border-t-0 sm:border-l sm:pt-0 sm:pl-6">
                  <div>
                    <div className="text-[11px] font-medium uppercase tracking-wider text-muted-foreground">30d Fleet SLA</div>
                    <div className={cn("tnum mt-0.5 text-2xl font-extrabold tracking-tight sm:text-3xl", (fleetSla ?? 100) >= 99.5 ? "text-online" : (fleetSla ?? 100) >= 98 ? "text-warn" : "text-danger")}>
                      {fleetSla != null ? `${fleetSla.toFixed(2)}%` : "—"}
                    </div>
                  </div>
                </Row>
              </div>
            </section>
            )}

            <section className="surface space-y-3.5 p-5">
              <Toolbar>
                <Row><IconAlert className="size-4 text-brand" /><h2 className="text-sm font-semibold text-foreground">{t("spTimeline")}</h2></Row>
                {!err && <span className="tnum text-xs text-muted-foreground">{activeIncidents.length > 0 ? `${activeIncidents.length}` : t("spNoActive")}</span>}
              </Toolbar>
              {incidents.length === 0 ? !err && (
                <Row gap={2.5} className="rounded-xl border border-online/20 bg-online/[0.04] px-4 py-3 text-xs text-foreground/90">
                  <IconShield className="size-4 shrink-0 text-online" /><span>{t("spNoIncidents")}</span>
                </Row>
              ) : (
                <Stack space={3} className="relative pl-4 before:absolute before:top-2 before:bottom-2 before:left-1.5 before:w-px before:bg-border">
                  {incidents.map((inc: Incident) => {
                    const st = incidentStatusMeta(inc.status), sev = incidentSeverityMeta(inc.severity), active = isIncidentActive(inc)
                    const body = incidentBody(inc), created = formatIncidentTimestamp(inc.created_at), resolved = formatIncidentTimestamp(inc.resolved_at)
                    return (
                      <article key={inc.id} className={cn("relative rounded-xl border p-3.5 text-xs transition-colors", active ? "border-warn/35 bg-warn/[0.03] dark:bg-warn/[0.05]" : "border-border/70 bg-muted/20")}>
                        <span className={cn("absolute top-4 -left-[13.5px] size-2.5 rounded-full ring-4 ring-card", st.dot)} />
                        <Toolbar>
                          <Cluster gap={1.5}>
                            <span className={cn("rounded-full px-2 py-0.5 text-[10px] font-semibold ring-1 ring-inset", st.cls)}>{st.label}</span>
                            {sev && <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", sev.cls)}>{sev.label}</span>}
                            <h3 className="text-[13px] font-semibold text-foreground">{inc.title}</h3>
                          </Cluster>
                          <span className="tnum text-[11px] text-muted-foreground">{created}{resolved ? ` → 已恢复 (${resolved})` : ""}</span>
                        </Toolbar>
                        {body && <p className="mt-2 whitespace-pre-wrap leading-relaxed text-muted-foreground">{body}</p>}
                      </article>
                    )
                  })}
                </Stack>
              )}
            </section>

            {Array.isArray(data.domain_watches) && data.domain_watches.length > 0 && (
              <section className="surface divide-y divide-border/70 overflow-hidden">
                <Split gap={0} className="bg-muted/35 px-4 py-2.5 text-xs">
                  <Row><IconLock className="size-3.5 text-online" /><span className="font-semibold text-foreground">HTTPS / SSL 拨测与证书监测</span></Row>
                  <span className="tnum text-[11px] text-muted-foreground">正常 {data.domain_watches.filter((w) => w.ok).length} / {data.domain_watches.length}</span>
                </Split>
                <div className="divide-y divide-border/60">
                  {data.domain_watches.map((w) => (
                    <Toolbar key={w.id} className="px-4 py-3 text-xs">
                      <Row shrinkable>
                        <span className={cn("size-2 shrink-0 rounded-full", w.ok ? "bg-online" : "bg-danger")} />
                        <span className="truncate font-semibold text-foreground">{w.name || w.domain}</span>
                        <span className="truncate font-mono text-[11px] text-muted-foreground">{w.domain}{w.port && w.port !== 443 ? `:${w.port}` : ""}</span>
                      </Row>
                      <Cluster gap={1.5} className="font-mono text-[11px]">
                        {w.cert_days != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.cert_days <= 14 ? "bg-warn/15 text-warn ring-warn/30" : "bg-online/12 text-online ring-online/25")}>SSL {w.cert_days}d</span>}
                        {w.chain_ok != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.chain_ok ? "bg-online/10 text-online ring-online/20" : "bg-danger/15 text-danger ring-danger/30")}>TLS {w.chain_ok ? "OK" : "ERR"}</span>}
                        {w.dns_ok != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.dns_ok ? "bg-brand/10 text-brand ring-brand/20" : "bg-danger/15 text-danger ring-danger/30")}>DNS {w.dns_ok ? "OK" : "ERR"}</span>}
                      </Cluster>
                    </Toolbar>
                  ))}
                </div>
              </section>
            )}

            {groupedNodes.map(([groupName, groupList]) => (
              <section key={groupName} className="surface divide-y divide-border/70 overflow-hidden">
                <Split gap={0} className="bg-muted/35 px-4 py-2.5 text-xs">
                  <span className="font-semibold text-foreground">{groupName}</span>
                  <span className="tnum text-[11px] text-muted-foreground">在线 {groupList.filter((n) => n.online).length} / {groupList.length}</span>
                </Split>
                {groupList.map((node) => {
                  const m = node.online ? node.metrics : null, services = m?.services ?? [], downSvc = services.filter((s) => !s.ok).length, showHw = data.page.show_hardware
                  return (
                    <Stack key={node.id} space={2.5} className="px-4 py-3.5 transition-colors hover:bg-accent/35">
                      <div className="flex flex-col justify-between gap-2.5 sm:flex-row sm:items-center">
                        <Stack space={1} className="min-w-0">
                          <Cluster>
                            <CountryFlag code={node.country} />
                            <span className="truncate text-[13.5px] font-semibold text-foreground">{node.name}</span>
                            {showHw && node.os && <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground"><OsIcon os={node.os} /><span>{distroShort(node.os)}</span></span>}
                            {services.length > 0 && (
                              <span className={cn("tnum rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", downSvc > 0 ? "bg-danger/14 text-danger ring-danger/30" : "bg-online/11 text-online ring-online/25")}>
                                {downSvc > 0 ? `${downSvc} 服务异常` : `${services.length}/${services.length} 守护正常`}
                              </span>
                            )}
                            <RemarkPills node={node} max={3} />
                            <EdgeTelemetryPills node={node} compact />
                          </Cluster>
                          {m && (m.routes?.length || m.unlocks?.length) ? <RouteUnlockPills routes={m.routes} unlocks={m.unlocks} compact /> : null}
                          {showHw && (node.cpu_name || node.cpu_cores > 0) && (
                            <Cluster gap={3} className="tnum text-[11px] text-muted-foreground">
                              <span>{node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}核` : `${node.cpu_cores} 核`}</span>
                              {node.mem_total > 0 && <span>内存 {bytes(node.mem_total)}</span>}
                              {m && (
                                <span className="inline-flex items-center gap-2 text-foreground/85">
                                  <span className="inline-flex items-center gap-0.5"><IconArrowDown className="size-3 text-online" />{compactRate(m.net_rx)}</span>
                                  <span className="inline-flex items-center gap-0.5"><IconArrowUp className="size-3 text-brand" />{compactRate(m.net_tx)}</span>
                                </span>
                              )}
                            </Cluster>
                          )}
                        </Stack>
                        <Toolbar gap={3} className="sm:justify-end">
                          <UptimeBars bars={node.uptime_bars} sla={node.sla_30d} online={node.online} />
                          <StatusBadge node={node} compact />
                        </Toolbar>
                      </div>
                      {showHw && m && (
                        <Tiles columns={3} gap={3} className="pt-1 sm:max-w-lg">
                          <Meter label="CPU" pct={m.cpu} foot={`Load ${m.load[0].toFixed(2)}`} />
                          <Meter label="内存" pct={percent(m.mem_used, m.mem_total)} foot={pair(m.mem_used, m.mem_total)} />
                          <Meter label="存储" pct={percent(m.disk_used, m.disk_total)} foot={pair(m.disk_used, m.disk_total)} />
                        </Tiles>
                      )}
                    </Stack>
                  )
                })}
              </section>
            ))}

            {data.page.show_matrix && matrixNodes.length > 0 && matrixTasks.length > 0 && (
              <section className="space-y-2.5">
                <Split gap={0} className="px-1 text-xs">
                  <span className="font-semibold text-foreground">{t("spMatrixTitle")}</span>
                  <span className="text-[11px] text-muted-foreground">24h RTT / Jitter</span>
                </Split>
                <div className="surface overflow-x-auto">
                  <table className="w-full border-collapse text-xs">
                    <thead>
                      <tr className="border-b border-border/80 bg-muted/35">
                        <th className="sticky left-0 z-10 bg-card/95 px-3.5 py-2.5 text-left font-semibold text-foreground">监控节点 ({matrixNodes.length})</th>
                        {matrixTasks.map((task) => (
                          <th key={task.id} className="min-w-32 px-2.5 py-2.5 text-center font-semibold text-foreground">
                            <div className="flex flex-col items-center gap-0.5">
                              <span>{task.name}</span>
                              {task.cert_days !== null && <span className="tnum inline-flex items-center gap-0.5 text-[10px] font-normal text-muted-foreground"><IconLock className="size-2.5" />SSL {task.cert_days}天</span>}
                            </div>
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-border/60">
                      {matrixNodes.map((node) => {
                        const cells = matrixCellMap.get(node.id) ?? {}
                        return (
                          <tr key={node.id} className="hover:bg-accent/30">
                            <td className="sticky left-0 z-1 bg-card/95 px-3.5 py-2 font-medium text-foreground">
                              <Row><CountryFlag code={node.country} /><span className="max-w-44 truncate">{node.name}</span></Row>
                            </td>
                            {matrixTasks.map((task) => {
                              const c = cells[String(task.id)], ok = c && c.latest !== null && c.latest >= 0 && c.loss < 100
                              return (
                                <td key={task.id} className="p-1.5 text-center">
                                  {c ? (
                                    <span className={cn("tnum inline-flex items-center justify-center gap-1 rounded-md px-2 py-1 font-medium ring-1 ring-inset", matrixCellTone(c))}>
                                      <span>{ok ? `${Math.round(c.latest!)} ms` : "超时"}</span>
                                      {ok && c.jitter != null && <span className="text-[10px] opacity-75">±{Math.round(c.jitter)}</span>}
                                    </span>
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
              </section>
            )}

            <footer className="pt-2 text-center text-[11px] text-muted-foreground">Powered by RustProbe · © 2026 GSDP</footer>
          </>
        )}
      </main>
      {subOpen && SubModal && <SubModal slug={slug} pageTitle={data?.page.title || slug} rssUrl={rssUrl} onClose={() => setSubOpen(false)} />}
    </div>
  )
}
