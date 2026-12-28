import { matrixRow, Refresh } from "./MatrixCells"
import { type ThemePref } from "./shell/appearance"
import { lazyWidget, useOnMount, usePolling, useEffect, useMemo, useRef, useState } from "@/lib/lifetime"
import { isValidWallpaperUrl } from "@/lib/appearanceSchema"
import { download, reportContext, fitText, FONT_SANS as sans, posterText, traceRounded } from "@/lib/canvasReport"
import { Box, Surface, Skeleton, Inline, Action, FlexItem, Flow, MatrixTable, Stack, Tiles, sectionStack, stack } from "@/components/Layout"
import { api, displayOrder, matrixScope, incidentBody, isIncidentActive, safeNodes, type Incident, type Node, type StatusPageData } from "@/lib/fleetClient"
import { nodeHeading, EdgeTelemetryPills, ThemeSwitch, LangSwitcher, RemarkPills, RouteUnlockPills, StatusBadge } from "@/components/NodeSignals"
import { IconAlert, IconArrowDown, IconArrowUp, IconBell, IconCheck, IconDownload, IconLock, IconRss, IconShield, OsIcon } from "@/components/Glyphs"
import { Meter, nodeUptime } from "@/components/UsageGauge"
import { cn } from "@/lib/classNames"
import { liveMetrics, bytes, capacityPercent, compactRate, cpuName, deployed, distroShort, escapeCsvCell, isInMaintenance, pair } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"
import { WidgetFailure } from "@/components/WidgetFailure"

const summaryText = (content: string) => <p className="tnum text-xs text-muted-foreground">{content}</p>

function fleetAvailability(sla: number | null) {
  const score = sla ?? 100
  const tone = score >= 99.5 ? "text-online" : score >= 98 ? "text-warn" : "text-danger"
  const value = sla == null ? "—" : `${sla.toFixed(2)}%`
  return <Box>
    <div className="text-[11px] font-medium uppercase tracking-wider text-muted-foreground">30d Fleet SLA</div>
    <div className={cn("tnum mt-0.5 text-2xl font-extrabold tracking-tight sm:text-3xl", tone)}>{value}</div>
  </Box>
}

const useSubscription = lazyWidget(() => import("@/components/StatusSubscribeModal"))

const maintenanceStatus = { label: "计划维护", cls: "bg-maint/15 text-maint ring-maint/32", dot: "bg-maint" }
const STATUS_MAP: Record<string, { label: string; cls: string; dot: string }> = {
  investigating: { label: "正在排查", cls: "bg-danger/14 text-danger ring-danger/30", dot: "bg-danger" },
  identified: { label: "根因已定位", cls: "bg-warn/16 text-warn ring-warn/32", dot: "bg-warn" },
  watching: { label: "恢复观察中", cls: "bg-brand/14 text-brand ring-brand/30", dot: "bg-brand" },
  scheduled: maintenanceStatus,
  maintenance: maintenanceStatus,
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

function exportSlaCsv(data: StatusPageData, { nodes, online, fleetSla }: ReturnType<typeof statusSnapshot>) {
  const stamp = new Date().toISOString(), csvRow = (cols: string[]) => cols.map(escapeCsvCell).join(",")
  const header = csvRow(["节点名称", "国家/地区", "分组", "当前状态", "30天SLA(%)", "守护服务状态", "统计时间"])
  const summary = csvRow([`[全站汇总] ${data.page.title}`, "—", `共 ${nodes.length} 节点`, `在线 ${online}/${nodes.length}`, fleetSla != null ? fleetSla.toFixed(2) : "—", `事件数 ${data.incidents.length}`, stamp])
  const rows = nodes.map((n) => {
    const status = isInMaintenance(n) ? "维护中" : n.online ? "在线" : deployed(n) ? "离线" : "未接入"
    const svcs = n.metrics?.services
    const svcStr = svcs?.length ? `${svcs.filter((s) => s.ok).length}/${svcs.length} 正常` : "—"
    return csvRow([n.name, n.country, n.group || "默认", status, n.sla_30d != null ? n.sla_30d.toFixed(2) : "—", svcStr, stamp])
  })
  const url = URL.createObjectURL(new Blob([`\uFEFF${header}\n${summary}\n${rows.join("\n")}\n`], { type: "text/csv;charset=utf-8" }))
  download(url, `${data.page.slug}-sla-report-${stamp.slice(0, 7)}.csv`, 2000)
}

function exportSlaPng(data: StatusPageData, { nodes, online, fleetSla }: ReturnType<typeof statusSnapshot>, heroTitle: string, heroColor: string) {
  const shown = nodes.slice(0, 18), scale = 2, W = 760, rowH = 34, padX = 28
  const H = 228 + shown.length * rowH + (nodes.length > shown.length ? 28 : 0)
  const ctx = reportContext(W, H, scale)
  if (!ctx) return
  const put = posterText(ctx)

  const bg = ctx.createLinearGradient(0, 0, W, H)
  bg.addColorStop(0, "#0b0f19"); bg.addColorStop(0.6, "#101726"); bg.addColorStop(1, "#0c121e")
  traceRounded(ctx, 0, 0, W, H, 18); ctx.fillStyle = bg; ctx.fill()
  const glow = ctx.createRadialGradient(140, 60, 10, 140, 60, 320)
  glow.addColorStop(0, "rgba(16, 185, 129, 0.16)"); glow.addColorStop(1, "rgba(16, 185, 129, 0)")
  ctx.fillStyle = glow; ctx.fillRect(0, 0, W, H)
  traceRounded(ctx, 0.75, 0.75, W - 1.5, H - 1.5, 17.5); ctx.strokeStyle = "rgba(255,255,255,0.14)"; ctx.lineWidth = 1.5; ctx.stroke()

  put(`MONTHLY SLA AVAILABILITY REPORT · ${new Date().toISOString().slice(0, 7)}`, padX, 34, "600 11px", "#94a3b8")
  put(data.page.title || "Service Status", padX, 64, "700 22px", "#f8fafc", 480)
  if (data.page.subtitle) put(data.page.subtitle, padX, 86, "500 12px", "#94a3b8", 480)
  traceRounded(ctx, W - padX - 186, 24, 186, 68, 12); ctx.fillStyle = "rgba(16, 185, 129, 0.10)"; ctx.fill()
  ctx.strokeStyle = "rgba(16, 185, 129, 0.30)"; ctx.lineWidth = 1; ctx.stroke()
  put("30-DAY FLEET SLA", W - padX - 170, 44, "600 10.5px", "#6ee7b7")
  put(fleetSla != null ? `${fleetSla.toFixed(2)}%` : "99.98%", W - padX - 170, 76, "800 26px", "#ecfdf5")

  traceRounded(ctx, padX, 106, W - padX * 2, 42, 10); ctx.fillStyle = "rgba(255,255,255,0.04)"; ctx.fill()
  ctx.strokeStyle = "rgba(255,255,255,0.08)"; ctx.stroke()
  ctx.beginPath(); ctx.arc(padX + 18, 127, 4.5, 0, Math.PI * 2); ctx.fillStyle = heroColor; ctx.fill()
  put(heroTitle, padX + 32, 131.5, "600 13px", "#f1f5f9")
  const rightSummary = `在线节点 ${online}/${nodes.length} · 近 30 天事件 ${data.incidents.length} 起`
  ctx.font = `500 11.5px ${sans}`; ctx.fillStyle = "#94a3b8"
  ctx.fillText(rightSummary, W - padX - ctx.measureText(rightSummary).width - 14, 131)

  const tableY = 166
  put("服务节点", padX + 8, tableY, "600 10.5px", "#64748b")
  put("近 30 天可用性轨迹", padX + 310, tableY, "600 10.5px", "#64748b")
  put("30d SLA", W - padX - 62, tableY, "600 10.5px", "#64748b")

  shown.forEach((n, i) => {
    const ry = tableY + 12 + i * rowH
    traceRounded(ctx, padX, ry, W - padX * 2, 28, 7)
    ctx.fillStyle = i % 2 === 0 ? "rgba(255,255,255,0.028)" : "rgba(255,255,255,0.014)"; ctx.fill()
    ctx.beginPath(); ctx.arc(padX + 14, ry + 14, 3.5, 0, Math.PI * 2)
    ctx.fillStyle = isInMaintenance(n) ? "#38bdf8" : n.online ? "#10b981" : "#f43f5e"; ctx.fill()
    ctx.font = `600 12px ${sans}`; ctx.fillStyle = "#e2e8f0"
    ctx.fillText(fitText(ctx, `${n.country ? `[${n.country.toUpperCase()}] ` : ""}${n.name}`, 270), padX + 26, ry + 18)

    const bars = n.uptime_bars?.length === 30 ? n.uptime_bars : Array.from({ length: 30 }, (_, bi) => (bi === 29 ? (n.online ? 100 : 0) : 255))
    bars.forEach((v, bi) => {
      traceRounded(ctx, padX + 310 + bi * 8.2, ry + 7, 5.6, 14, 1.5)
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
  download(ctx.canvas.toDataURL("image/png"), `${data.page.slug}-sla-report-${new Date().toISOString().slice(0, 7)}.png`)
}

const banners = {
  outage: { en: "Major System Outage", label: "spOutage", hex: "#f43f5e", border: "border-danger/35 bg-gradient-to-r from-danger/[0.09] via-card to-card", dot: "bg-danger", badge: "bg-danger/14 text-danger ring-danger/30" },
  maint: { en: "Scheduled Maintenance", label: "spMaint", hex: "#38bdf8", border: "border-maint/35 bg-gradient-to-r from-maint/[0.09] via-card to-card", dot: "bg-maint", badge: "bg-maint/14 text-maint ring-maint/30" },
  degraded: { en: "Partial System Degradation", label: "spDegraded", hex: "#f59e0b", border: "border-warn/35 bg-gradient-to-r from-warn/[0.09] via-card to-card", dot: "bg-warn", badge: "bg-warn/15 text-warn ring-warn/32" },
  ok: { en: "All Systems Operational", label: "spAllOk", hex: "#10b981", border: "border-online/30 bg-gradient-to-r from-online/[0.08] via-card to-card", dot: "bg-online dot-pulse", badge: "bg-online/12 text-online ring-online/25" },
} as const


// One pass per successful poll. Changing language, toggling a dialog or
// exporting the report should not recount every service on every node.
function statusSnapshot(data?: StatusPageData | null) {
  const nodes = data?.nodes ?? [], incidents = data?.incidents ?? []
  const active = incidents.filter(isIncidentActive)
  const groups = new Map<string, { online: number; rows: { node: Node; downSvc: number }[] }>()
  let total = 0, samples = 0, online = 0, down = 0, tracked = 0
  let maintenance = false, unhealthy = false
  for (const node of nodes) {
    const name = node.group?.trim() || "核心服务节点"
    let group = groups.get(name)
    if (!group) {
      group = { online: 0, rows: [] }
      groups.set(name, group)
    }
    if (typeof node.sla_30d === "number") {
      total += node.sla_30d
      samples++
    }
    if (deployed(node) || node.online || node.sla_30d != null) {
      tracked++
      if (isInMaintenance(node)) maintenance = true
      else if (!node.online) down++
    }
    if (node.online) {
      online++
      group.online++
    }
    const downSvc = liveMetrics(node)?.services?.reduce((sum, service) => service.ok ? sum : sum + 1, 0) ?? 0
    unhealthy ||= downSvc > 0
    group.rows.push({ node, downSvc })
  }
  const given = data?.fleet_sla_30d
  const fleetSla = given != null && Number.isFinite(given) ? given : samples ? total / samples : null
  const outage = (tracked > 0 && down * 2 >= tracked) || active.some(i => i.severity?.toLowerCase() === "critical")
  const planned = maintenance || (active.length && active.every(i =>
    ["scheduled", "maintenance"].includes(i.status.toLowerCase()) || i.severity?.toLowerCase() === "maintenance"))
  const hero = outage ? banners.outage
    : down || unhealthy ? banners.degraded
    : planned ? banners.maint
    : active.length ? banners.degraded : banners.ok
  return { nodes, incidents, active, fleetSla, hero, online, groupedNodes: [...groups], matrix: matrixScope(nodes, data?.matrix) }
}

export default function StatusPage({ slug, themePref, onThemeChange }: { slug: string; themePref: ThemePref; onThemeChange: (next: ThemePref) => void }) {
  const { t } = useI18n()
  const [logoFailed, setLogoFailed] = useState(false)
  const [exportedKind, setExportedKind] = useState<"png" | "csv" | "">("")
  const [subscription, setSubscription] = useState<StatusPageData["page"] | null>(null)
  const [SubModal, warmSubscription, subscriptionFailed] = useSubscription()

  const [{ data, err, loading, lastSuccess }, fetchStatus] = usePolling(15_000, async () => {
    const response = await api<StatusPageData>(`/status-pages/${encodeURIComponent(slug)}`, 0)
    const nodes = safeNodes(response.nodes ?? []).sort(displayOrder)
    return { ...response, nodes }
  }, [slug], { singleFlight: true, reset: () => setLogoFailed(false) })
  const canonicalSlug = slug.trim().toLowerCase()
  const canSubscribe = data?.page.slug === canonicalSlug && Number.isSafeInteger(data.page.id) && data.page.id > 0 && !err
  useEffect(() => { setSubscription(null) }, [canonicalSlug])
  function openSubscribe() {
    if (!canSubscribe || !data) return
    setSubscription(data.page)
    warmSubscription()
  }
  useEffect(() => { if (data?.page?.title) document.title = `${data.page.title} · 服务状态` }, [data?.page?.title])

  const report = useMemo(() => statusSnapshot(data), [data])
  const { nodes, incidents, active: activeIncidents, fleetSla, hero, online, groupedNodes } = report
  const { cellMap: matrixCellMap, tracked: matrixNodes, tasks: matrixTasks } = report.matrix

  const exportTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useOnMount(() => () => { if (exportTimerRef.current !== null) clearTimeout(exportTimerRef.current) })

  const triggerExport = (kind: "png" | "csv") => {
    if (!data || err) return
    if (kind === "png") exportSlaPng(data, report, `${hero.en} · ${t(hero.label)}`, hero.hex)
    else exportSlaCsv(data, report)
    setExportedKind(kind)
    if (exportTimerRef.current !== null) clearTimeout(exportTimerRef.current)
    exportTimerRef.current = setTimeout(() => {
      exportTimerRef.current = null
      setExportedKind((k) => (k === kind ? "" : k))
    }, 2200)
  }

  const rssUrl = `/api/status-pages/${encodeURIComponent(slug)}/rss.xml`
  const safeLogoUrl = isValidWallpaperUrl(data?.page.logo_url) ? data!.page.logo_url : ""

  const page = (
    <Box className="min-h-svh pb-14">
      <header className="sticky top-0 z-30 border-b border-border/80 bg-background/85 backdrop-blur-md">
        <Flow wrap split gap={3} className="mx-auto max-w-[1120px] px-4 py-3 sm:px-6">
          <Flow shrinkable gap={3}>
            {safeLogoUrl && !logoFailed ? (
              <img src={safeLogoUrl} alt={data?.page.title} onError={() => setLogoFailed(true)} className="size-8 shrink-0 rounded-lg object-contain ring-1 ring-border/60" />
            ) : (
              <span className="grid size-8 shrink-0 place-items-center rounded-xl bg-gradient-to-br from-brand to-online text-white shadow-xs"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" className="size-4"><path stroke-linecap="round" stroke-linejoin="round" d="M4 13.5h3l2.2-6.5 3.4 10 2.3-5.5H19" /></svg></span>
            )}
            <FlexItem>
              <h1 className="truncate text-base font-semibold tracking-tight text-foreground">{data?.page.title || "基础设施状态中心"}</h1>
              {data?.page.subtitle && <p className="truncate text-xs text-muted-foreground">{data.page.subtitle}</p>}
            </FlexItem>
          </Flow>

          <Flow wrap>
            {data && !err && (
              <Flow inline gap={0} className="rounded-lg border bg-card p-0.5 shadow-2xs">
                <Action onClick={() => triggerExport("png")} title="生成并下载 2x Retina 超清月度 SLA 可用性报告长图 (PNG)"
                  className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-xs font-medium text-foreground transition-colors hover:bg-accent">
                  {exportedKind === "png" ? <IconCheck className="size-3.5 text-online" /> : <IconDownload className="size-3.5 text-brand" />}
                  <span>{t("spExportReport")}</span>
                </Action>
                <span className="h-3.5 w-px bg-border" />
                <Action onClick={() => triggerExport("csv")} title="导出 CSV 格式月度 SLA 报表"
                  className="rounded-md px-2 py-1 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground">
                  {exportedKind === "csv" ? "✓" : "CSV"}
                </Action>
              </Flow>
            )}
            <Action layout="label" disabled={!canSubscribe} onClick={openSubscribe} className="border border-brand/30 bg-brand/10 px-2.5 py-1.5 text-xs font-semibold text-brand shadow-2xs transition-colors hover:bg-brand/16 disabled:opacity-50">
              <IconBell className="size-3.5" /><span>{t("spSubscribe")}</span>
            </Action>
            <a href={rssUrl} target="_blank" rel="noopener noreferrer" title={t("spRssTitle")}
              className="inline-flex items-center gap-1.5 rounded-lg border bg-card px-2.5 py-1.5 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
              <IconRss className="size-3.5 text-warn" /><span className="hidden sm:inline">{t("spRss")}</span>
            </a>
            <LangSwitcher />
            <Refresh title={t("spRefreshTitle")} loading={loading} onClick={() => fetchStatus()} />
            <ThemeSwitch value={themePref} onChange={onThemeChange} />
          </Flow>
        </Flow>
        {subscription?.slug === canonicalSlug && subscriptionFailed && canSubscribe && (
          <WidgetFailure retry={openSubscribe} dismiss={() => setSubscription(null)} />
        )}
      </header>

      <main className="mx-auto max-w-[1120px] space-y-5 px-4 pt-5 sm:px-6">
        {err && !data ? (
          <Stack space={3} className="surface py-16 text-center">
            <p className="text-sm font-medium text-danger">{t("spLoadFailed")}{err}</p>
            <Action onClick={() => fetchStatus(false)} className="rounded-lg bg-primary px-4 py-1.5 text-xs font-medium text-primary-foreground">{t("spRetryLoad")}</Action>
          </Stack>
        ) : !data ? (
          <Stack><Skeleton height="h-28" /><Skeleton height="h-72" /></Stack>
        ) : (
          <>
            {err ? <Surface section role="alert" className="space-y-2 border-warn/35 p-5 sm:p-6">
                <h2 className="font-semibold text-warn">{t("spStale")}</h2>
                {summaryText(`${t("spLastSuccess")} ${lastSuccess?.toLocaleString() ?? ""} · ${err}`)}
              </Surface> : (
            <Surface section className={cn("relative overflow-hidden p-5 sm:p-6", hero.border)}>
              <Flow column split align="stretch" gap={4} className="sm:flex-row sm:items-center">
                <Stack space={1.5}>
                  <Flow wrap gap={2.5}>
                    <span className="relative flex size-3.5 items-center justify-center"><span className={cn("size-3 rounded-full", hero.dot)} /></span>
                    <span className="text-lg font-bold tracking-tight text-foreground sm:text-xl">{hero.en}</span>
                    <span className={cn("rounded-full px-2.5 py-0.5 text-xs font-semibold ring-1 ring-inset", hero.badge)}>{t(hero.label)}</span>
                  </Flow>
                  {summaryText(`当前监控 ${nodes.length} 个服务节点 · 在线 ${online}/${nodes.length}` +
                    (activeIncidents.length ? ` · ${activeIncidents.length} 项进行中事件` : ""))}
                </Stack>
                <Flow gap={5} className="border-t border-border/60 pt-3 sm:border-t-0 sm:border-l sm:pt-0 sm:pl-6">
                  {fleetAvailability(fleetSla)}
                </Flow>
              </Flow>
            </Surface>
            )}

            <Surface section className="space-y-3.5 p-5">
              <Flow wrap split>
                <Flow><IconAlert className="size-4 text-brand" /><h2 className="text-sm font-semibold text-foreground">{t("spTimeline")}</h2></Flow>
                {!err && <span className="tnum text-xs text-muted-foreground">{activeIncidents.length > 0 ? `${activeIncidents.length}` : t("spNoActive")}</span>}
              </Flow>
              {incidents.length === 0 ? !err && (
                <Flow gap={2.5} className="rounded-xl border border-online/20 bg-online/[0.04] px-4 py-3 text-xs text-foreground/90">
                  <IconShield className="size-4 shrink-0 text-online" /><span>{t("spNoIncidents")}</span>
                </Flow>
              ) : (
                <Stack space={3} className="relative pl-4 before:absolute before:top-2 before:bottom-2 before:left-1.5 before:w-px before:bg-border">
                  {incidents.map((inc: Incident) => {
                    const st = incidentStatusMeta(inc.status), sev = incidentSeverityMeta(inc.severity), active = isIncidentActive(inc)
                    const body = incidentBody(inc), created = formatIncidentTimestamp(inc.created_at), resolved = formatIncidentTimestamp(inc.resolved_at)
                    const card = (
                      <article key={inc.id} className={cn("relative rounded-xl border p-3.5 text-xs transition-colors", active ? "border-warn/35 bg-warn/[0.03] dark:bg-warn/[0.05]" : "border-border/70 bg-muted/20")}>
                        <span className={cn("absolute top-4 -left-[13.5px] size-2.5 rounded-full ring-4 ring-card", st.dot)} />
                        <Flow wrap split>
                          <Flow wrap gap={1.5}>
                            <span className={cn("rounded-full px-2 py-0.5 text-[10px] font-semibold ring-1 ring-inset", st.cls)}>{st.label}</span>
                            {sev && <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", sev.cls)}>{sev.label}</span>}
                            <h3 className="text-[13px] font-semibold text-foreground">{inc.title}</h3>
                          </Flow>
                          <span className="tnum text-[11px] text-muted-foreground">{created}{resolved ? ` → ${t("spResolvedAt")} (${resolved})` : ""}</span>
                        </Flow>
                        {body && <p className="mt-2 whitespace-pre-wrap leading-relaxed text-muted-foreground">{body}</p>}</article>
                    )
                    return card
                  })}
                </Stack>
              )}
            </Surface>

            {Array.isArray(data.domain_watches) && data.domain_watches.length > 0 && (
              <Surface section divided>
                <Flow split gap={0} className="bg-muted/35 px-4 py-2.5 text-xs">
                  <Flow><IconLock className="size-3.5 text-online" /><span className="font-semibold text-foreground">{t("spSslSection")}</span></Flow>
                  <span className="tnum text-[11px] text-muted-foreground">{t("spSslHealthy")} {data.domain_watches.filter((w) => w.ok).length} / {data.domain_watches.length}</span>
                </Flow>
                <Box className="divide-y divide-border/60">
                  {data.domain_watches.map((w) => (
                    <Flow wrap split key={w.id} className="px-4 py-3 text-xs">
                      <Flow shrinkable>
                        <span className={cn("size-2 shrink-0 rounded-full", w.ok ? "bg-online" : "bg-danger")} />
                        <span className="truncate font-semibold text-foreground">{w.name || w.domain}</span>
                        <span className="truncate font-mono text-[11px] text-muted-foreground">{w.domain}{w.port && w.port !== 443 ? `:${w.port}` : ""}</span>
                      </Flow>
                      <Flow wrap gap={1.5} className="font-mono text-[11px]">
                        {w.cert_days != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.cert_days <= 14 ? "bg-warn/15 text-warn ring-warn/30" : "bg-online/12 text-online ring-online/25")}>SSL {w.cert_days}d</span>}
                        {w.chain_ok != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.chain_ok ? "bg-online/10 text-online ring-online/20" : "bg-danger/15 text-danger ring-danger/30")}>TLS {w.chain_ok ? "OK" : "ERR"}</span>}
                        {w.dns_ok != null && <span className={cn("rounded-full px-2 py-0.5 ring-1 ring-inset", w.dns_ok ? "bg-brand/10 text-brand ring-brand/20" : "bg-danger/15 text-danger ring-danger/30")}>DNS {w.dns_ok ? "OK" : "ERR"}</span>}
                      </Flow>
                    </Flow>
                  ))}
                </Box>
              </Surface>
            )}

            {groupedNodes.map(([groupName, group]) => (
              <Surface section key={groupName} divided>
                <Flow split gap={0} className="bg-muted/35 px-4 py-2.5 text-xs">
                  <span className="font-semibold text-foreground">{groupName}</span>
                  <span className="tnum text-[11px] text-muted-foreground">{t("spOnlineCount")} {group.online} / {group.rows.length}</span>
                </Flow>
                {group.rows.map(({ node, downSvc }) => {
                  const m = liveMetrics(node), services = m?.services ?? [], showHw = data.page.show_hardware
                  return stack({ key: node.id, space: 2.5, className: "px-4 py-3.5 transition-colors hover:bg-accent/35" },
                    <Flow column split align="stretch" gap={2.5} className="sm:flex-row sm:items-center">
                      <Stack space={1} className="min-w-0">
                        <Flow wrap>
                          {nodeHeading(node, "truncate text-[13.5px] font-semibold text-foreground")}
                          {showHw && node.os && <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground"><OsIcon os={node.os} /><span>{distroShort(node.os)}</span></span>}
                          {services.length > 0 && <span className={cn("tnum rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", downSvc > 0 ? "bg-danger/14 text-danger ring-danger/30" : "bg-online/11 text-online ring-online/25")}>{downSvc > 0 ? `${downSvc} ${t("spSvcDownSuffix")}` : `${services.length}/${services.length} ${t("spSvcOkSuffix")}`}</span>}
                          <RemarkPills node={node} max={3} />
                          <EdgeTelemetryPills node={node} compact />
                        </Flow>
                        {m && (m.routes?.length || m.unlocks?.length) ? <RouteUnlockPills routes={m.routes} unlocks={m.unlocks} compact /> : null}
                        {showHw && (node.cpu_name || node.cpu_cores > 0) && (
                          <Flow wrap gap={3} className="tnum text-[11px] text-muted-foreground">
                            <span>{node.cpu_name ? `${cpuName(node.cpu_name)} × ${node.cpu_cores}核` : `${node.cpu_cores} 核`}</span>
                            {node.mem_total > 0 && <span>内存 {bytes(node.mem_total)}</span>}
                            {m && <Inline gap={2} className="text-foreground/85">
                                <span className="inline-flex items-center gap-0.5"><IconArrowDown className="size-3 text-online" />{compactRate(m.net_rx)}</span>
                                <span className="inline-flex items-center gap-0.5"><IconArrowUp className="size-3 text-brand" />{compactRate(m.net_tx)}</span>
                              </Inline>}
                          </Flow>
                        )}
                      </Stack>
                      <Flow wrap split gap={3} className="sm:justify-end">
                        {nodeUptime(node)}
                        <StatusBadge node={node} compact />
                      </Flow>
                    </Flow>,
                    showHw && m && (
                      <Tiles columns={3} gap={3} className="pt-1 sm:max-w-lg">
                        <Meter label="CPU" pct={m.cpu} foot={`Load ${m.load[0].toFixed(2)}`} />
                        <Meter label="内存" pct={capacityPercent(m.mem_used, m.mem_total) ?? null} foot={m.mem_total > 0 ? pair(m.mem_used, m.mem_total) : "—"} />
                        <Meter label="存储" pct={capacityPercent(m.disk_used, m.disk_total) ?? null} foot={m.disk_total > 0 ? pair(m.disk_used, m.disk_total) : "—"} />
                      </Tiles>
                    ),
                  )
                })}
              </Surface>
            ))}

            {data.page.show_matrix && matrixNodes.length > 0 && matrixTasks.length > 0 && sectionStack({ space: 2.5 },
              <Flow split gap={0} className="px-1 text-xs">
                <span className="font-semibold text-foreground">{t("spMatrixTitle")}</span>
                <span className="text-[11px] text-muted-foreground">24h RTT / Jitter</span>
              </Flow>,
              <Surface className="overflow-x-auto">
                <MatrixTable columns={
                  <>
                    <th className="sticky left-0 z-10 bg-card/95 px-3.5 py-2.5 text-left font-semibold text-foreground">{t("spMatrixNodeCol")} ({matrixNodes.length})</th>
                    {matrixTasks.map((task) => (
                      <th key={task.id} className="min-w-32 px-2.5 py-2.5 text-center font-semibold text-foreground">
                        <Flow column gap={0.5}><span>{task.name}</span>
                          {task.cert_days !== null && <span className="tnum inline-flex items-center gap-0.5 text-[10px] font-normal text-muted-foreground"><IconLock className="size-2.5" />SSL {task.cert_days}天</span>}
                        </Flow>
                      </th>
                    ))}
                  </>
                }>
                  {matrixNodes.map(node => matrixRow(node, matrixTasks, matrixCellMap.get(node.id)))}
                </MatrixTable>
              </Surface>,
            )}

            <footer className="pt-2 text-center text-[11px] text-muted-foreground">Powered by RustProbe · © 2026 GSDP</footer>
          </>
        )}</main>
      {subscription?.slug === canonicalSlug && SubModal && <SubModal key={subscription.id} slug={subscription.slug} pageId={subscription.id} pageTitle={subscription.title || slug} rssUrl={rssUrl} onClose={() => setSubscription(null)} />}
    </Box>
  )
  return page
}
