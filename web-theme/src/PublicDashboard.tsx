import { Action, Flow, Columns, Stack } from "@/components/Layout"
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks"
import type { ComponentType, CSSProperties } from "preact"
import type { ViewsProps } from "@/components/ViewOutlet"
import { api, bucketBy, fetchFocusProbes, fetchPublicPushChecks, isIncidentActive, useNodes, type FocusProbesMap, type MeResponse, type Node, type PublicPushCheck } from "@/lib/fleetClient"
import { resolveStudioSkin, getStudioSkin, hasAnyHoverSection, isValidWallpaperUrl, loadConfig, sanitizeCustomCss, type LayoutId, type TargetCurrency, type ThemeConfig, type ViewMode } from "@/lib/appearanceSchema"
import { CountryFlag } from "@/components/NodeSignals"
import { LinkHealthStrip } from "@/components/LinkHealthStrip"
import { densityOf, TelemetryCard, useCardWindow, type Density } from "@/components/TelemetryCard"
import { FleetOverview } from "@/components/FleetOverview"
import { cn } from "@/lib/classNames"
import { countryDisplayName, expiresIn, fetchLiveRates, monthUsage, normalizeRegionCode, percent, remainingValue, useLiveRates } from "@/lib/readings"
import { isDemoShowcaseHost, localizeDemoNodes } from "@/lib/demoPreviewNodes"
import { useI18n } from "@/lib/i18n"
import { useAppearanceState, useThemePreference, type ThemePref } from "@/components/shell/appearance"
import { useHoverController } from "@/components/shell/useHoverController"
import { SkinDrawerPanel } from "@/components/shell/SkinDrawer"
import { AppHeader, DemoBannerPill, SiteFooter, SystemBanners } from "@/components/shell/HeaderAndBanners"
import { FleetToolbar, type SortOption, type StatusFilter } from "@/components/shell/FleetToolbar"

type DetailTab = "all" | "system" | "ping" | "e2e"
type DetailProps = { node: Node; historyDays: number; showBilling: boolean; targetCurrency: TargetCurrency; publicPushChecks?: PublicPushCheck[]; initialTab?: DetailTab; onBack: () => void; onShare: (node: Node) => void }
type MapProps = { nodes: Node[]; onOpen: (id: number) => void; onShare: (node: Node) => void; onWarmDetail: () => void }
type ShareProps = { node: Node | null; siteName: string; defaultCurrency: TargetCurrency; onClose: () => void }
type StatusProps = { slug: string; themePref: ThemePref; onThemeChange: (next: ThemePref) => void }

const onceLoad = <T,>(fn: () => Promise<T>) => { let p: Promise<T> | null = null; return () => (p ??= fn()) }
const fetchDetail = onceLoad(() => import("@/components/NodeWorkspace").then((m) => m.NodeDetail as ComponentType<DetailProps>))
const fetchViews = onceLoad(() => import("@/components/ViewOutlet").then((m) => m.SecondaryViews))
const fetchMap = onceLoad(() => import("@/components/WorldMap").then((m) => m.WorldMap as ComponentType<MapProps>))
const fetchShare = onceLoad(() => import("@/components/ShareModal").then((m) => m.ShareModal as ComponentType<ShareProps>))
const fetchStatus = onceLoad(() => import("@/components/StatusPage").then((m) => m.StatusPage as ComponentType<StatusProps>))

export function readStatusSlug(pathname = location.pathname, doc: Pick<Document, "querySelector"> | undefined = globalThis.document): string | null {
  const hit = pathname.match(/^\/s\/([a-z0-9-]+)\/?$/i)?.[1]
  if (hit) return hit
  if (pathname === "/" || pathname === "") {
    const meta = doc?.querySelector('meta[name="rustprobe-status-slug"]')?.getAttribute("content")?.trim()
    if (meta && /^[a-z0-9-]+$/i.test(meta)) return meta
  }
  return null
}

function useDetailRoute() {
  const parse = () => { const m = location.pathname.match(/^\/node\/(\d+)/); return m ? Number(m[1]) : null }
  const [id, setId] = useState<number | null>(parse)
  useEffect(() => { const onPop = () => setId(parse()); addEventListener("popstate", onPop); return () => removeEventListener("popstate", onPop) }, [])
  const nav = useCallback((next: number | null) => {
    const url = next === null ? "/" : `/node/${next}`
    if (location.pathname !== url) history.pushState({}, "", url)
    setId(next)
    scrollTo({ top: 0, behavior: "instant" as ScrollBehavior })
  }, [])
  return [id, nav] as const
}

type PreferenceStore = "localStorage" | "sessionStorage"

// Accessing the storage property itself may throw, before getItem is called.
export function readPref(store: PreferenceStore, key: string) {
  try { return globalThis[store].getItem(key) ?? "" } catch { return "" }
}

export function savePref(store: PreferenceStore, key: string, value: string) {
  try { globalThis[store].setItem(key, value) } catch { /* preferences are optional */ }
}

function gridSpec(layout: LayoutId) {
  const skin = getStudioSkin(layout)
  if (!skin) return { cls: layout === "quitaview" ? "gap-4 sm:grid-cols-2 xl:grid-cols-3" : "gap-3.5 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4", hairline: false, border: undefined as string | undefined }
  const cols: Record<string, string> = { "grid-1": "grid-cols-1 gap-3", "grid-2": "grid-cols-1 gap-4 lg:grid-cols-2", "grid-4": "grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4", "grid-hairline": "grid-cols-1 gap-px overflow-hidden rounded-xl border sm:grid-cols-2 xl:grid-cols-3" }
  return { cls: cols[skin.gridMode] ?? "grid-cols-1 gap-3.5 sm:grid-cols-2 xl:grid-cols-3", hairline: skin.gridMode === "grid-hairline", border: skin.border }
}

function sortScore(n: Node, key: SortOption, cur: TargetCurrency): number {
  const m = n.online ? n.metrics : null
  if (key === "speed") return m ? m.net_rx + m.net_tx : -1
  if (key === "cpu") return m?.cpu ?? -1
  if (key === "mem") return m ? percent(m.mem_used, m.mem_total) : -1
  if (key === "traffic") return n.traffic_limit > 0 ? percent(monthUsage(n), n.traffic_limit) : monthUsage(n) / 1e12
  if (key === "expiry") return expiresIn(n) ?? 999999
  return key === "value" ? (remainingValue(n, cur) ?? -1) : 0
}

export function App() {
  const { lang, t } = useI18n()
  const demoMode = useMemo(() => isDemoShowcaseHost(), [])
  const [hideDemoPill, setHideDemoPill] = useState(false)
  const [themePref, setThemePref, isDark] = useThemePreference()
  const [slug, setSlug] = useState<string | null>(() => readStatusSlug())
  const [StatusView, setStatusView] = useState<ComponentType<StatusProps> | null>(null)
  const [me, setMe] = useState<MeResponse | null>(null)
  const [meErr, setMeErr] = useState("")
  const [cfg, setCfg] = useState<ThemeConfig | null>(null)

  useEffect(() => { const onPop = () => setSlug(readStatusSlug()); addEventListener("popstate", onPop); return () => removeEventListener("popstate", onPop) }, [])
  useEffect(() => { if (slug) void fetchStatus().then((C) => setStatusView(() => C)) }, [slug])

  const defaultLayout: LayoutId = cfg?.layout ?? "s317"
  const { activeLayout, isCustom, selectLayout, resetAppearance } = useAppearanceState(defaultLayout, cfg?.palette ?? "p1", isDark)
  const pickLayout = useCallback((next: LayoutId) => { const s = getStudioSkin(next); if (s) setThemePref(s.defaultDark ? "dark" : "light"); selectLayout(next) }, [selectLayout, setThemePref])
  const [density, setDensity] = useState(() => densityOf(readPref("localStorage", "rustprobe_density")))
  function chooseDensity(value: Density) {
    setDensity(value)
    savePref("localStorage", "rustprobe_density", value)
  }
  function resetStyle() {
    const preset = getStudioSkin(defaultLayout)
    if (preset) setThemePref(preset.defaultDark ? "dark" : "light")
    chooseDensity("standard")
    resetAppearance()
  }

  const { nodes: rawNodes, incidents, error, closed, lastSyncedAt, syncDegraded, retryNow } = useNodes(!slug)
  const nodes = useMemo(() => (rawNodes && demoMode ? localizeDemoNodes(rawNodes, lang.startsWith("en")) : rawNodes), [rawNodes, demoMode, lang])

  useEffect(() => {
    const id = "rustprobe-custom-css"
    const css = sanitizeCustomCss(cfg?.custom_css ?? "")
    let el = document.getElementById(id) as HTMLStyleElement | null
    if (!css) { el?.remove(); return }
    if (!el) { el = document.createElement("style"); el.id = id; document.head.appendChild(el) }
    el.textContent = css
    return () => document.getElementById(id)?.remove()
  }, [cfg?.custom_css])

  const fxMeta = useLiveRates()
  const [nodeId, navNode] = useDetailRoute()
  const [tab, setTab] = useState<DetailTab>("all")
  const [probes, setProbes] = useState<FocusProbesMap>({})
  const [pushes, setPushes] = useState<PublicPushCheck[]>([])
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [shareNode, setShareNode] = useState<Node | null | undefined>(undefined)

  const [DetailView, setDetailView] = useState<ComponentType<DetailProps> | null>(null)
  const [SecondaryView, setSecondaryView] = useState<ComponentType<ViewsProps> | null>(null)
  const [MapView, setMapView] = useState<ComponentType<MapProps> | null>(null)
  const [ShareView, setShareView] = useState<ComponentType<ShareProps> | null>(null)

  const openNode = useCallback((id: number | null, nextTab: DetailTab = "all") => { setTab(nextTab); navNode(id) }, [navNode])
  const warmDetail = useCallback(() => void fetchDetail().then((C) => setDetailView(() => C)), [])
  const warmExtra = useCallback(() => { void fetchViews().then((C) => setSecondaryView(() => C)); void fetchMap().then((C) => setMapView(() => C)) }, [])
  const openShare = useCallback((target: Node | null) => { setShareNode(target); void fetchShare().then((C) => setShareView(() => C)) }, [])

  const pushByNode = useMemo(
    () => bucketBy(pushes, (pm) => pm.node_id && pm.node_id > 0 ? pm.node_id : null),
    [pushes],
  )

  const stripBars = cfg?.probe_strip_bars ?? 24
  useEffect(() => {
    if (slug || closed) return
    let live = true
    void fetchLiveRates()
    const pull = () => {
      if (typeof document !== "undefined" && document.hidden) return
      void fetchFocusProbes(stripBars).then((r) => live && r !== null && setProbes(r))
      void fetchPublicPushChecks().then((r) => live && r !== null && setPushes(r))
    }
    pull()
    const iv = window.setInterval(pull, 60_000)
    const onVis = () => !document.hidden && pull()
    document.addEventListener("visibilitychange", onVis)
    return () => { live = false; window.clearInterval(iv); document.removeEventListener("visibilitychange", onVis) }
  }, [slug, closed, stripBars, lang])

  useEffect(() => { if (nodeId !== null) warmDetail() }, [nodeId, warmDetail])

  const [savedView, setSavedView] = useState<ViewMode | null>(() => {
    const v = readPref("localStorage", "view_mode")
    return v === "grid" || v === "compact" || v === "table" || v === "matrix" || v === "map" ? v : null
  })
  const view: ViewMode = savedView ?? cfg?.default_view ?? "grid"
  useEffect(() => { if (view === "map") void fetchMap().then((C) => setMapView(() => C)); else if (view !== "grid") void fetchViews().then((C) => setSecondaryView(() => C)) }, [view])
  const pickView = (next: ViewMode) => { setSavedView(next); savePref("localStorage", "view_mode", next) }

  const hoverOn = cfg ? hasAnyHoverSection(cfg) : false
  const hover = useHoverController({
    enabled: hoverOn, needsHistory: Boolean(cfg && (cfg.hover_show_latency || cfg.hover_show_resources)),
    series: cfg?.hover_show_latency && cfg?.hover_show_resources ? "all" : cfg?.hover_show_latency ? "ping" : "metrics",
    onlineIdsKey: useMemo(() => (nodes ?? []).filter((n) => n.online).map((n) => n.id).join(","), [nodes]),
    suspended: Boolean(slug || nodeId !== null || shareNode !== undefined || drawerOpen || view !== "grid"),
  })

  const [q, setQ] = useState("")
  const [grpMode, setGrpMode] = useState<"group" | "region">(() => (readPref("localStorage", "rustprobe_group_mode") === "region" ? "region" : "group"))
  const [grp, setGrp] = useState<string | null>(null)
  const [reg, setReg] = useState<string | null>(null)
  const [stFilter, setStFilter] = useState<StatusFilter>("all")
  const [sortBy, setSortBy] = useState<SortOption>("default")
  const [asc, setAsc] = useState(false)
  const searchEl = useRef<HTMLInputElement>(null)
  const [mutedNotice, setMutedNotice] = useState(() => readPref("sessionStorage", "dismissed_notice"))
  const [mutedInc, setMutedInc] = useState(() => readPref("sessionStorage", "dismissed_incidents"))

  useEffect(() => {
    if (slug) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "/" || nodeId !== null || shareNode !== undefined) return
      const tag = (e.target as HTMLElement | null)?.tagName
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return
      e.preventDefault(); searchEl.current?.focus()
    }
    addEventListener("keydown", onKey); return () => removeEventListener("keydown", onKey)
  }, [nodeId, shareNode, slug])

  const fetchMe = useCallback(() => api<MeResponse>("/me").then((r) => { setMe(r); setMeErr("") }).catch((e: Error) => setMeErr(e.message)), [])
  useEffect(() => { if (!slug) { void fetchMe(); void loadConfig().then(setCfg) } }, [fetchMe, slug])
  useEffect(() => { if (!slug && closed) void fetchMe() }, [closed, fetchMe, slug])
  useEffect(() => { if (!slug && me && !me.public_page && !me.authed) location.href = "/admin/" }, [me, slug])

  const ordered = useMemo(() => [...(nodes ?? [])].sort((a, b) => a.sort - b.sort || a.id - b.id), [nodes])
  const current = useMemo(() => ordered.find((n) => n.id === nodeId) ?? null, [ordered, nodeId])
  const siteBrand = !me?.site_name?.trim() || /^rustprobe$/i.test(me.site_name.trim()) ? "RustProbe" : me.site_name.trim()
  useEffect(() => { if (!slug) document.title = [current?.name, siteBrand].filter(Boolean).join(" · ") }, [current?.name, siteBrand, slug])

  const { groups, groupCounts, ungroupedCount, regionEntries } = useMemo(() => {
    const gm = new Map<string, number>(); const rm = new Map<string, number>(); let un = 0
    for (const n of ordered) {
      if (n.group) gm.set(n.group, (gm.get(n.group) ?? 0) + 1); else un++
      const rc = normalizeRegionCode(n.country); rm.set(rc, (rm.get(rc) ?? 0) + 1)
    }
    return { groups: [...gm.keys()], groupCounts: gm, ungroupedCount: un, regionEntries: [...rm.entries()].sort((a, b) => (a[0] === "" && b[0] !== "" ? 1 : b[0] === "" && a[0] !== "" ? -1 : b[1] - a[1] || a[0].localeCompare(b[0]))) }
  }, [ordered])

  const okGrp = grp === null || (grp === "" ? ungroupedCount > 0 : groups.includes(grp)) ? grp : null
  const okReg = reg === null || regionEntries.some(([c]) => c === reg) ? reg : null
  const scopedNodes = useMemo(() => (grpMode === "region" ? (okReg === null ? ordered : ordered.filter((n) => normalizeRegionCode(n.country) === okReg)) : (okGrp === null ? ordered : ordered.filter((n) => (n.group ?? "") === okGrp))), [ordered, grpMode, okGrp, okReg])
  const currency = cfg?.target_currency ?? "CNY"

  const visibleNodes = useMemo(() => {
    const needle = q.trim().toLowerCase()
    if (!needle && stFilter === "all" && sortBy === "default") return scopedNodes
    const hits = scopedNodes.filter((n) => {
      if (stFilter === "online" && !n.online) return false
      if (stFilter === "offline" && n.online) return false
      if (stFilter === "expiring") { const d = expiresIn(n); if (d === null || d > 7) return false }
      if (!needle) return true
      const m = n.metrics
      return [n.name, n.group ?? "", n.country, countryDisplayName(n.country, "zh-CN"), countryDisplayName(n.country, lang), n.os, n.virt, n.cpu_name, n.public_remark ?? "", n.remark ?? "", m?.gpus?.map((g) => g.name).join(" ") ?? "", m?.containers?.map((c) => c.name).join(" ") ?? "", m?.routes?.map((r) => `${r.carrier} ${r.line} ${r.detail}`).join(" ") ?? "", m?.unlocks?.filter((u) => u.status === "ok" || u.status === "org").map((u) => `${u.service} ${u.region}`).join(" ") ?? "", m?.services?.map((s) => s.name).join(" ") ?? ""].join(" ").toLowerCase().includes(needle)
    })
    if (sortBy === "default") return hits
    const dir = sortBy === "expiry" ? (asc ? -1 : 1) : (asc ? 1 : -1)
    // Compute time- and currency-dependent scores once, not per comparison.
    return hits.map(node => ({ node, score: sortScore(node, sortBy, currency) }))
      .sort((a, b) => (a.score - b.score) * dir)
      .map(entry => entry.node)
  }, [scopedNodes, q, stFilter, sortBy, asc, currency, fxMeta.updatedAt, lang])

  const windowed = useCardWindow(view === "grid" && nodeId === null && !slug ? visibleNodes.length : 0)
  const liveInc = useMemo(() => incidents.filter(isIncidentActive), [incidents])
  const incKey = useMemo(() => liveInc.map((i) => `${i.id}:${i.status}:${i.updated_at ?? ""}`).join("|"), [liveInc])

  if (slug) {
    return StatusView ? <StatusView key={slug} slug={slug} themePref={themePref} onThemeChange={setThemePref} /> : <div className="grid min-h-svh place-items-center p-6 text-sm text-muted-foreground"><Flow gap={2.5}><span className="size-2 rounded-full bg-brand dot-pulse" /><span>{t("spLoading")}</span></Flow></div>
  }
  if (!me) {
    return (
      <div className="grid min-h-svh place-items-center p-6 text-sm text-muted-foreground">
        {meErr ? <Stack space={3} className="surface p-6 text-center"><p role="alert" className="text-danger">{meErr}</p><Action onClick={fetchMe} className="rounded-lg bg-primary px-4 py-1.5 text-xs font-medium text-primary-foreground">{t("retry")}</Action></Stack> : <Flow gap={2.5}><span className="size-2 rounded-full bg-brand dot-pulse" /><span>{t("connecting")}</span></Flow>}
      </div>
    )
  }
  if (!me.public_page && !me.authed) return null

  const wpOn = isValidWallpaperUrl(cfg?.wallpaper_url)
  const wpVars = wpOn && cfg ? ({ "--wp-card-opacity": `${Math.round(cfg.card_opacity * 100)}%`, "--wp-blur": `${Math.max(8, Math.round(cfg.wallpaper_blur * 0.85))}px` } as CSSProperties) : undefined

  const skin = resolveStudioSkin(activeLayout, isDark) ?? resolveStudioSkin("s317", isDark)!
  // Prime two full rows on three-column grids. Taller viewports keep
  // the larger initial window until the first intersection delivery.
  const firstRows = skin.gridMode === "grid-3" && innerHeight <= 900 ? 6 : 8
  const eager = new Set(visibleNodes.slice(0, firstRows).map(n => n.id))
  const cardsOf = (list: Node[]) => {
    const g = gridSpec(activeLayout)
    const view = {
      skin, showBilling: cfg!.show_billing, targetCurrency: cfg!.target_currency,
      showCardRoutes: cfg!.card_show_routes, showCardUnlocks: cfg!.card_show_unlocks,
      showSla: cfg!.show_sla, slaStripBars: cfg!.sla_strip_bars,
      probeStripBars: cfg!.probe_strip_bars, pushStripBars: cfg!.push_strip_bars,
      probePlaceholder: cfg!, onOpen: openNode, onShare: openShare, onWarmDetail: warmDetail,
      onHoverEnter: hoverOn ? hover.onCardEnter : undefined,
      onHoverLeave: hoverOn ? hover.onCardLeave : undefined,
    }
    const options = { view, density, windowed, probes, pushByNode }
    return (
      <div data-density={density} className={cn("grid items-stretch", g.cls)} style={g.hairline && g.border ? { background: g.border, borderColor: g.border } : undefined}>
        {list.map(n => <TelemetryCard key={n.id} node={n} options={options} eager={eager.has(n.id)} />)}
      </div>
    )
  }

  const gridBody = () => {
    if (grpMode === "region" && okReg === null) {
      const byReg = bucketBy(visibleNodes, (n) => normalizeRegionCode(n.country))
      const secs = [...byReg.entries()].sort((a, b) => (a[0] === "" && b[0] !== "" ? 1 : b[0] === "" && a[0] !== "" ? -1 : b[1].length - a[1].length || a[0].localeCompare(b[0])))
      if (secs.length >= 2) {
        return (
          <Stack space={5}>
            {secs.map(([cc, list]) => (
              <section key={`sec=${cc}`} className="space-y-2.5">
                <Flow split className="px-1">
                  <Flow className="text-xs font-semibold text-foreground">
                    {cc && <CountryFlag code={cc} />}<span>{cc ? countryDisplayName(cc, lang) : t("unknownRegion")}</span>{cc && <span className="font-mono text-[10px] font-normal text-muted-foreground">{cc}</span>}
                    <span className="tnum rounded-full bg-muted px-2 py-0.5 text-[10.5px] font-medium text-muted-foreground">{list.filter((n) => n.online).length}/{list.length} {t("online")}</span>
                  </Flow>
                </Flow>
                {cardsOf(list)}
              </section>
            ))}
          </Stack>
        )
      }
    }
    return cardsOf(visibleNodes)
  }

  const hoveredNode = hoverOn && hover.preview && hover.HoverComp && cfg && nodeId === null && view === "grid" ? ordered.find((n) => n.id === hover.preview!.nodeId) ?? null : null

  return (
    <div className={cn("relative flex min-h-svh flex-col pb-4", wpOn && "has-wallpaper")} style={wpVars}>
      {wpOn && cfg && (
        <div aria-hidden="true" className="pointer-events-none fixed inset-0 z-0 overflow-hidden">
          <div className="absolute -inset-6 bg-cover bg-center bg-no-repeat" style={{ backgroundImage: `url("${cfg.wallpaper_url}")`, filter: cfg.wallpaper_blur > 0 ? `blur(${cfg.wallpaper_blur}px)` : undefined, transform: cfg.wallpaper_blur > 0 ? "scale(1.06)" : undefined }} />
          <div className="absolute inset-0 bg-background/35 dark:bg-background/52" />
        </div>
      )}
      <Flow column align="stretch" gap={0} className="rp-scale-shell flex-1">
        <AppHeader brandSiteName={siteBrand} selectedNodeName={current?.name} inDetail={nodeId !== null} activeView={view} activeLayout={activeLayout} themePref={themePref} isDarkTheme={isDark} skinDrawerOpen={drawerOpen} me={me} onHome={() => openNode(null)} onSelectView={pickView} onWarmViews={warmExtra} onOpenShare={() => openShare(null)} onToggleSkinDrawer={() => setDrawerOpen((v) => !v)} onThemeToggle={setThemePref} />
        <main className="relative z-10 mx-auto w-full max-w-[1440px] flex-1 space-y-4 px-4 pt-4 sm:px-6">
          <SystemBanners hasNodes={nodes !== null} syncDegraded={syncDegraded} error={error} lastSyncedAt={lastSyncedAt} onRetry={retryNow} activeIncidents={liveInc} activeIncKey={incKey} dismissedIncKey={mutedInc} onDismissIncidents={() => { setMutedInc(incKey); savePref("sessionStorage", "dismissed_incidents", incKey) }} notice={cfg?.notice} showNotice={Boolean(cfg?.notice && cfg.notice !== mutedNotice)} onDismissNotice={() => { if (cfg) { setMutedNotice(cfg.notice); savePref("sessionStorage", "dismissed_notice", cfg.notice) } }} />
          {nodeId !== null ? (
            !nodes || !cfg ? <Stack><div className="surface h-20 animate-pulse bg-muted/40" /><div className="surface h-80 animate-pulse bg-muted/40" /></Stack>
              : current ? (DetailView ? <DetailView node={current} historyDays={me.history_days ?? 30} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} publicPushChecks={pushes} initialTab={tab} onBack={() => openNode(null)} onShare={openShare} /> : <Stack><div className="surface h-24 animate-pulse bg-muted/40" /><div className="grid gap-4 lg:grid-cols-2"><div className="surface h-52 animate-pulse bg-muted/40" /><div className="surface h-52 animate-pulse bg-muted/40" /></div></Stack>)
              : <div className="surface py-16 text-center text-sm text-muted-foreground">节点不存在或未公开显示。<Action onClick={() => openNode(null)} className="ml-2 text-brand underline">返回节点列表</Action></div>
          ) : !nodes || !cfg ? (
            <Columns gap={3.5} className="lg:grid-cols-3 xl:grid-cols-4">{[0, 1, 2, 3].map((i) => <div key={i} className="surface h-64 animate-pulse bg-muted/40" />)}</Columns>
          ) : (
            <>
              <LinkHealthStrip checks={pushes} onOpenNode={(id, t) => openNode(id, t ?? "e2e")} />
              {cfg.show_summary && <FleetOverview nodes={scopedNodes} group={grpMode === "region" ? (okReg === null ? null : `__region:${okReg}`) : okGrp} layout={activeLayout} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} />}
              <FleetToolbar totalCount={ordered.length} groupMode={grpMode} onGroupModeChange={(m) => { setGrpMode(m); savePref("localStorage", "rustprobe_group_mode", m) }} groups={groups} groupCounts={groupCounts} ungroupedCount={ungroupedCount} validGroup={okGrp} onSelectGroup={setGrp} regionEntries={regionEntries} validRegion={okReg} onSelectRegion={setReg} query={q} onQueryChange={setQ} searchInputRef={searchEl} statusFilter={stFilter} onStatusFilterChange={setStFilter} activeView={view} sortBy={sortBy} onSortByChange={setSortBy} sortAsc={asc} onToggleSortAsc={() => setAsc((v) => !v)} showBilling={cfg.show_billing} />
              {!ordered.length ? <div className="surface py-16 text-center text-sm text-muted-foreground">{t("noNodes")}</div>
                : !visibleNodes.length ? <div className="surface py-14 text-center text-sm text-muted-foreground">{t("noMatch")}<Action onClick={() => { setQ(""); setStFilter("all"); setGrp(null); setReg(null) }} className="ml-2 text-brand underline">{t("resetFilter")}</Action></div>
                : view === "grid" ? gridBody()
                : view === "map" ? (MapView ? <MapView nodes={visibleNodes} onOpen={(id) => openNode(id, "all")} onShare={openShare} onWarmDetail={warmDetail} /> : <div className="surface h-96 animate-pulse bg-muted/40" />)
                : SecondaryView ? <SecondaryView mode={view} nodes={visibleNodes} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} onOpen={(id) => openNode(id, "all")} onShare={openShare} onWarmDetail={warmDetail} /> : <div className="surface h-64 animate-pulse bg-muted/40" />}
            </>
          )}
        </main>
        <SiteFooter />
      </Flow>
      {demoMode && !hideDemoPill && <DemoBannerPill onClose={() => setHideDemoPill(true)} />}
      <SkinDrawerPanel open={drawerOpen} setOpen={setDrawerOpen} activeLayout={activeLayout} defaultLayout={defaultLayout} isDark={isDark} isCustom={isCustom || density !== "standard"}
        density={density} onDensity={chooseDensity} onSelectLayout={pickLayout} onReset={resetStyle} />
      {hoveredNode && hover.HoverComp && hover.preview && cfg && <hover.HoverComp key={hoveredNode.id} node={hoveredNode} layout={hover.preview.layout} hoverConfig={cfg} targetCurrency={cfg.target_currency} popoverRef={hover.popoverElRef} onEnter={hover.onPopoverEnter} onLeave={hover.onPopoverLeave} onClose={hover.dismiss} onOpenDetail={(id) => openNode(id, "all")} />}
      {shareNode !== undefined && ShareView && cfg && <ShareView node={shareNode === null ? null : (ordered.find((n) => n.id === shareNode.id) ?? shareNode)} siteName={siteBrand} defaultCurrency={cfg.target_currency} onClose={() => setShareNode(undefined)} />}
    </div>
  )
}
