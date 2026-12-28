import { lazyWidget, useSearchText, useShortcut, useOnMount, useCallback, useEffect, useMemo, useRef, useState } from "@/lib/lifetime"
import { onWindow, whileVisible } from "../../web-shared/viewport"
import { Box, EmptyPanel, Skeleton, Action, Flow, Columns, Stack, Tracks, sectionStack, stack } from "@/components/Layout"
import type { CSSProperties } from "preact"
import { api, bucketBy, displayOrder, isIncidentActive, speedSeriesKey, useNodes, type FocusProbesMap, type MeResponse, type Node, type PublicPushCheck } from "@/lib/fleetClient"
import { startStripPoll, stripNotice, updateProbes, updateChecks, type Feed } from "@/lib/liveStrips"
import { hoverHistory, resolveStudioSkin, getStudioSkin, hasAnyHoverSection, isValidWallpaperUrl, loadConfig, sanitizeCustomCss, type LayoutId, type ThemeConfig, type ViewMode } from "@/lib/appearanceSchema"
import { CountryFlag } from "@/components/NodeSignals"
import { LinkHealthStrip } from "@/components/LinkHealthStrip"
import { densityOf, TelemetryCard, useCardWindow, type Density } from "@/components/TelemetryCard"
import { FleetOverview } from "@/components/FleetOverview"
import { WidgetFailure } from "@/components/WidgetFailure"
import { cn } from "@/lib/classNames"
import { nextFleetSort, sortFleet, countryDisplayName, expiresIn, fetchLiveRates, normalizeRegionCode, useLiveRates, type FleetSort } from "@/lib/readings"
import { isDemoShowcaseHost, localizeDemoNodes } from "@/lib/demoPreviewNodes"
import { t as translate, useI18n } from "@/lib/i18n"
import { usePreference, useDismissed, useAppearanceState, useThemePreference } from "@/components/shell/appearance"
import { useHoverController } from "@/components/shell/useHoverController"
import { useFleetReturn } from "@/lib/useFleetReturn"
import { SkinDrawerPanel } from "@/components/shell/SkinDrawer"
import { AppHeader, DemoBannerPill, SiteFooter, SystemBanners } from "@/components/shell/HeaderAndBanners"
import { FleetToolbar, type SortOption, type StatusFilter } from "@/components/shell/FleetToolbar"
import type { DetailSelection, DetailTab } from "@/components/detail/HistoryPane"

const useNodeDetail = lazyWidget(() => import("@/components/NodeWorkspace"))
const useSecondary = lazyWidget(() => import("@/components/ViewOutlet"))
const useMapView = lazyWidget(() => import("@/components/WorldMap"))
const useShare = lazyWidget(() => import("@/components/ShareModal"))
const useStatus = lazyWidget(() => import("@/components/StatusPage"))

export function readStatusSlug(pathname = location.pathname, doc: Pick<Document, "querySelector"> | undefined = globalThis.document): string | null {
  const hit = pathname.match(/^\/s\/([a-z0-9-]+)\/?$/i)?.[1]
  if (hit) return hit
  const meta = (pathname === "/" || !pathname)
    ? doc?.querySelector('meta[name="rustprobe-status-slug"]')?.getAttribute("content")?.trim() : undefined
  return meta && /^[a-z0-9-]+$/i.test(meta) ? meta : null
}

function currentRoute() {
  const match = location.pathname.match(/^\/node\/(\d+)/)?.[1]
  const id = match ? Number(match) : null
  return { slug: readStatusSlug(), id, selection: readDetailSelection(id, history.state) }
}

export function readDetailSelection(id: number | null, state: { rustprobeDetail?: { nodeId?: unknown; tab?: unknown; checkId?: unknown } } | null): DetailSelection {
  const saved = state?.rustprobeDetail
  if (id === null || saved?.nodeId !== id) return { tab: "all", checkId: null }
  const { tab, checkId } = saved
  return {
    tab: tab === "system" || tab === "ping" || tab === "e2e" ? tab : "all",
    checkId: typeof checkId === "number" && Number.isSafeInteger(checkId) ? checkId : null,
  }
}

export function useDashboardRoute() {
  const [{ slug, id, selection }, navigate] = useState(currentRoute)
  useOnMount(() => onWindow("popstate", () => navigate(currentRoute())))
  const nav = useCallback((next: number | null, tab: DetailTab = "all", checkId: number | null = null) => {
    const url = next === null ? "/" : `/node/${next}`
    const state = next === null ? {} : { rustprobeDetail: { nodeId: next, tab, checkId } }
    if (location.pathname !== url) history.pushState(state, "", url)
    navigate(route => ({ ...route, id: next, selection: readDetailSelection(next, state) }))
    window.scrollTo({ top: 0, behavior: "instant" as ScrollBehavior })
  }, [navigate])
  // Switching charts updates this entry without adding extra Back steps.
  const setSelection = useCallback((next: DetailSelection) => {
    if (id === null) return
    history.replaceState({ ...history.state, rustprobeDetail: { nodeId: id, ...next } }, "")
    navigate(route => route.id === id ? { ...route, selection: next } : route)
  }, [id, navigate])
  return [slug, id, nav, selection, setSelection] as const
}

export { readPref, savePref } from "@/components/shell/appearance"

function gridSpec(layout: LayoutId) {
  const skin = getStudioSkin(layout)
  if (!skin) return { cls: layout === "quitaview" ? "gap-4 sm:grid-cols-2 xl:grid-cols-3" : "gap-3.5 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4", hairline: false, border: undefined as string | undefined }
  const cols: Record<string, string> = { "grid-1": "grid-cols-1 gap-3", "grid-2": "grid-cols-1 gap-4 lg:grid-cols-2", "grid-4": "grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4", "grid-hairline": "grid-cols-1 gap-px overflow-hidden rounded-xl border sm:grid-cols-2 xl:grid-cols-3" }
  return { cls: cols[skin.gridMode] ?? "grid-cols-1 gap-3.5 sm:grid-cols-2 xl:grid-cols-3", hairline: skin.gridMode === "grid-hairline", border: skin.border }
}

const regionIndex = (nodes: Node[]) => bucketBy(nodes, node => normalizeRegionCode(node.country))
const rankRegions = (index: Map<string, Node[]>) => [...index].sort(([a, x], [b, y]) =>
  Number(!a) - Number(!b) || y.length - x.length || a.localeCompare(b))

const names = (items?: { name: string }[]) => items?.map(item => item.name).join(" ")

const searchIndexCache = new WeakMap<Node, { lang: string; text: string }>()

function nodeSearchText(n: Node, lang: string): string {
  const cached = searchIndexCache.get(n)
  if (cached && cached.lang === lang) return cached.text
  const { metrics: m, country, name, group, os, virt, cpu_name, public_remark, remark } = n
  const text = [
    name, group, country, countryDisplayName(country, "zh-CN"), countryDisplayName(country, lang),
    os, virt, cpu_name, public_remark, remark, names(m?.gpus), names(m?.containers),
    m?.routes?.map(r => `${r.carrier} ${r.line} ${r.detail}`).join(" "),
    m?.unlocks?.filter(u => u.status === "ok" || u.status === "org").map(u => `${u.service} ${u.region}`).join(" "),
    names(m?.services),
  ].join(" ").toLowerCase()
  searchIndexCache.set(n, { lang, text })
  return text
}

function useQuickSearch(enabled: boolean) {
  const field = useRef<HTMLInputElement>(null)
  const focus = useCallback((event: KeyboardEvent) => {
    const tag = (event.target as HTMLElement | null)?.tagName
    if (tag && ["INPUT", "TEXTAREA", "SELECT"].includes(tag)) return
    event.preventDefault()
    field.current?.focus()
  }, [field])
  useShortcut("/", focus, enabled)
  return field
}

const pendingView = (message: string, error = "", retry?: () => void) => (
  <Tracks className="min-h-svh place-items-center p-6 text-sm text-muted-foreground">
    {error
      ? <Stack space={3} className="surface p-6 text-center">
          <p role="alert" className="text-danger">{error}</p>
          <Action onClick={retry} className="rounded-lg bg-primary px-4 py-1.5 text-xs font-medium text-primary-foreground">{translate("retry")}</Action>
        </Stack>
      : <Flow gap={2.5}><span className="size-2 rounded-full bg-brand dot-pulse" /><span>{message}</span></Flow>}
  </Tracks>
)

export const App = () => {
  const { lang, t, en, ja } = useI18n()
  const demoMode = useMemo(() => isDemoShowcaseHost(), [])
  const [hideDemoPill, setHideDemoPill] = useState(false)
  const [themePref, setThemePref, isDark] = useThemePreference()
  const [slug, nodeId, openNode, detailSelection, setDetailSelection] = useDashboardRoute()
  const [StatusView, warmStatus, statusFailed] = useStatus(!!slug)
  const [{ me, meErr }, updateViewer] = useState({ me: null as MeResponse | null, meErr: "" })
  const [cfg, setCfg] = useState<ThemeConfig | null>(null)

  const defaultLayout: LayoutId = cfg?.layout ?? "s317"
  const { activeLayout, isCustom, selectLayout, resetAppearance } = useAppearanceState(defaultLayout, cfg?.palette ?? "p1", isDark)
  const pickLayout = useCallback((next: LayoutId) => { const s = getStudioSkin(next); if (s) setThemePref(s.defaultDark ? "dark" : "light"); selectLayout(next) }, [selectLayout, setThemePref])
  const [density, chooseDensity] = usePreference<Density>("rustprobe_density", densityOf)
  function resetStyle() {
    const preset = getStudioSkin(defaultLayout)
    if (preset) setThemePref(preset.defaultDark ? "dark" : "light")
    chooseDensity("standard")
    resetAppearance()
  }

  const { nodes: rawNodes, incidents, error, closed, lastSyncedAt, syncDegraded, retryNow } = useNodes(!slug)
  const nodes = useMemo(() => (rawNodes && demoMode ? localizeDemoNodes(rawNodes, lang.startsWith("en")) : rawNodes), [rawNodes, demoMode, lang])

  useEffect(function syncCustomCss() {
    const id = "rustprobe-custom-css"
    const css = sanitizeCustomCss(cfg?.custom_css ?? "")
    let el = document.getElementById(id) as HTMLStyleElement | null
    if (!css) { el?.remove(); return }
    if (!el) { el = document.createElement("style"); el.id = id; document.head.appendChild(el) }
    el.textContent = css
    return () => document.getElementById(id)?.remove()
  }, [cfg?.custom_css])

  const fxMeta = useLiveRates()
  const [probeFeed, setProbes] = useState<Feed<FocusProbesMap>>({ rows: {}, failed: false })
  const [pushFeed, setPushes] = useState<Feed<PublicPushCheck[]>>({ rows: [], failed: false })
  const probes = probeFeed.rows, pushes = pushFeed.rows
  const stripWarning = stripNotice(pushFeed.failed, probeFeed.failed && nodeId === null, en, ja,
    nodeId === null ? probeFeed.partial : 0, nodeId === null ? pushFeed.partial : 0)
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [shareNode, setShareNode] = useState<Node | null | undefined>(undefined)

  const [DetailView, warmDetail, detailFailed] = useNodeDetail(nodeId !== null)
  const [ShareView, warmShare, shareFailed] = useShare()

  const { openFromList, goHome } = useFleetReturn(nodeId, openNode)
  const openShare = useCallback((target: Node | null) => {
    setShareNode(target)
    warmShare()
  }, [warmShare])

  const pushByNode = useMemo(
    () => bucketBy(pushes, (pm) => pm.node_id && pm.node_id > 0 ? pm.node_id : null),
    [pushes],
  )

  const stripBars = cfg?.probe_strip_bars ?? 24
  useEffect(function syncProbesAndChecks() {
    if (closed) {
      setProbes({ rows: {}, failed: false })
      setPushes({ rows: [], failed: false })
      return
    }
    if (slug) return
    void fetchLiveRates()
    return whileVisible(() => startStripPoll(stripBars,
      rows => setProbes(previous => updateProbes(previous, rows)),
      rows => setPushes(previous => updateChecks(previous, rows)),
      background => {
        const event = background ? "tick" : "resume"
        setProbes(previous => updateProbes(previous, event))
        setPushes(previous => updateChecks(previous, event))
      },
    )).dispose
  }, [slug, closed, stripBars])

  const [savedView, pickView] = usePreference<ViewMode | null>("view_mode", value =>
    value === "grid" || value === "compact" || value === "table" || value === "matrix" || value === "map" ? value : null,
  )
  const view: ViewMode = savedView ?? cfg?.default_view ?? "grid"
  const [MapView, warmMap, mapFailed] = useMapView(view === "map")
  const [SecondaryView, warmViews, viewsFailed] = useSecondary(view !== "map" && view !== "grid")
  const warmExtra = useCallback(() => { warmViews(); warmMap() }, [warmViews, warmMap])

  const hoverOn = cfg ? hasAnyHoverSection(cfg) : false
  const onlineIdsKey = useMemo(() => {
    const list = nodes ?? []
    if (!hoverOn || list.length > 40) return ""
    return list.filter((n) => n.online).slice(0, 12).map((n) => n.id).join(",")
  }, [nodes, hoverOn])
  const { query, setQuery, term: needle } = useSearchText()
  const [grpMode, setGrpMode] = usePreference<"group" | "region">("rustprobe_group_mode", mode =>
    mode === "region" ? "region" : "group",
  )
  const [grp, setGrp] = useState<string | null>(null)
  const [reg, setReg] = useState<string | null>(null)
  const [stFilter, setStFilter] = useState<StatusFilter>("all")
  const [{ sortBy, asc }, setSort] = useState<FleetSort>({ sortBy: "default", asc: false })
  const chooseSort = (field: SortOption) => setSort(current => nextFleetSort(current, field))
  const searchEl = useQuickSearch(!slug && nodeId === null && shareNode === undefined)
  const [mutedNotice, setMutedNotice] = useDismissed("dismissed_notice")
  const [mutedInc, setMutedInc] = useDismissed("dismissed_incidents")

  const fetchMe = useCallback(() => api<MeResponse>("/me").then(
    me => updateViewer({ me, meErr: "" }),
    error => updateViewer(previous => ({ ...previous, meErr: error.message })),
  ), [])
  const privatePage = me && !me.public_page && !me.authed
  useEffect(() => { if (!slug) { void fetchMe(); void loadConfig().then(setCfg) } }, [fetchMe, slug])
  useEffect(() => { if (!slug && closed) void fetchMe() }, [closed, fetchMe, slug])
  useEffect(() => { if (!slug && privatePage) location.href = "/admin/" }, [privatePage, slug])

  const ordered = useMemo(() => [...(nodes ?? [])].sort(displayOrder), [nodes])
  const current = useMemo(() => ordered.find((n) => n.id === nodeId) ?? null, [ordered, nodeId])
  const siteBrand = !me?.site_name?.trim() || /^rustprobe$/i.test(me.site_name.trim()) ? "RustProbe" : me.site_name.trim()
  useEffect(() => { if (!slug) document.title = [current?.name, siteBrand].filter(Boolean).join(" · ") }, [current?.name, siteBrand, slug])

  const { groups, regions, regionEntries } = useMemo(() => {
    const regions = regionIndex(ordered)
    const groups = bucketBy(ordered, node => node.group ?? "")
    return { groups, regions, regionEntries: rankRegions(regions) }
  }, [ordered])
  const okGrp = grp !== null && groups.has(grp) ? grp : null
  const okReg = reg !== null && regions.has(reg) ? reg : null
  const selection = grpMode === "region" ? okReg : okGrp
  const scopedNodes = selection === null ? ordered : (grpMode === "region" ? regions : groups).get(selection) ?? ordered
  const currency = cfg?.target_currency ?? "CNY"

  const visibleNodes = useMemo(() => {
    if (!needle && stFilter === "all" && sortBy === "default") return scopedNodes
    const hits = scopedNodes.filter((n) => {
      if (stFilter === "online" && !n.online) return false
      if (stFilter === "offline" && n.online) return false
      if (stFilter === "expiring") { const d = expiresIn(n); if (d === null || d > 7) return false }
      return !needle || nodeSearchText(n, lang).includes(needle)
    })
    return sortFleet(hits, sortBy, asc ? 1 : -1, currency)
  }, [scopedNodes, needle, stFilter, sortBy, asc, currency, fxMeta.updatedAt, lang])

  const hover = useHoverController({
    enabled: hoverOn, ...hoverHistory(cfg),
    onlineIdsKey, visibleNodes,
    suspended: Boolean(slug || nodeId !== null || shareNode !== undefined || drawerOpen || view !== "grid"),
  })
  const windowed = useCardWindow(view === "grid" && nodeId === null && !slug ? visibleNodes.length : 0)
  const liveInc = useMemo(() => incidents.filter(isIncidentActive), [incidents])
  const incKey = useMemo(() => liveInc.map((i) => `${i.id}:${i.status}:${i.updated_at ?? ""}`).join("|"), [liveInc])

  const skin = resolveStudioSkin(activeLayout, isDark) ?? resolveStudioSkin("s317", isDark)!
  // Prime two full rows on three-column grids. Taller viewports keep
  // the larger initial window until the first intersection delivery.
  const vh = typeof window !== "undefined" ? window.innerHeight : 900
  const firstRows = skin.gridMode === "grid-3" && vh <= 900 ? 6 : 8
  const cardView = useMemo(() => cfg ? ({
    skin, showBilling: cfg.show_billing, targetCurrency: cfg.target_currency,
    showCardRoutes: cfg.card_show_routes, showCardUnlocks: cfg.card_show_unlocks,
    showSla: cfg.show_sla, slaStripBars: cfg.sla_strip_bars,
    probeStripBars: cfg.probe_strip_bars, pushStripBars: cfg.push_strip_bars,
    probePlaceholder: cfg, onOpen: openFromList, onShare: openShare, onWarmDetail: warmDetail,
    onHoverEnter: hoverOn ? hover.onCardEnter : undefined,
    onHoverLeave: hoverOn ? hover.onCardLeave : undefined,
  }) : null, [
    skin, cfg, openFromList, openShare, warmDetail, hoverOn, hover.onCardEnter, hover.onCardLeave,
  ])
  const cardOptions = useMemo(() => cardView ? ({
    view: cardView, geometry: skin.id + density, windowed, probes, pushByNode,
  }) : null, [cardView, skin.id, density, windowed, probes, pushByNode])
  const eager = useMemo(
    () => new Set(visibleNodes.slice(0, firstRows).map(n => n.id)),
    [visibleNodes, firstRows],
  )
  const gridSpecMemo = useMemo(() => gridSpec(activeLayout), [activeLayout])

  if (slug) return StatusView
    ? <StatusView key={slug} slug={slug} themePref={themePref} onThemeChange={setThemePref} />
    : pendingView(t("spLoading"), statusFailed ? t("viewLoadFailed") : "", warmStatus)
  if (!me) return pendingView(t("connecting"), meErr, fetchMe)
  if (privatePage) return null

  const wpOn = isValidWallpaperUrl(cfg?.wallpaper_url)
  const wpVars = wpOn && cfg ? ({ "--wp-card-opacity": `${Math.round(cfg.card_opacity * 100)}%`, "--wp-blur": `${Math.max(8, Math.round(cfg.wallpaper_blur * 0.85))}px` } as CSSProperties) : undefined

  const cardsOf = (list: Node[]) => (
    <Box data-density={density} className={cn("grid items-stretch", gridSpecMemo.cls)} style={gridSpecMemo.hairline && gridSpecMemo.border ? { background: gridSpecMemo.border, borderColor: gridSpecMemo.border } : undefined}>
      {list.map(n => <TelemetryCard key={n.id} node={n} options={cardOptions!} eager={eager.has(n.id)} />)}
    </Box>
  )

  const gridBody = () => {
    if (grpMode === "region" && okReg === null) {
      const secs = visibleNodes === ordered ? regionEntries : rankRegions(regionIndex(visibleNodes))
      if (secs.length >= 2) {
        return stack({ space: 5 },
          secs.map(([cc, list]) => sectionStack({ key: `sec=${cc}`, space: 2.5 },
            <Flow split className="px-1">
              <Flow className="text-xs font-semibold text-foreground">
                {cc && <CountryFlag code={cc} />}<span>{cc ? countryDisplayName(cc, lang) : t("unknownRegion")}</span>{cc && <span className="font-mono text-[10px] font-normal text-muted-foreground">{cc}</span>}
                <span className="tnum rounded-full bg-muted px-2 py-0.5 text-[10.5px] font-medium text-muted-foreground">{list.filter((n) => n.online).length}/{list.length} {t("online")}</span>
              </Flow>
            </Flow>,
            cardsOf(list),
          )),
        )
      }
    }
    return cardsOf(visibleNodes)
  }

  const { hoveredNode } = hover

  const shell = (
    <Box className={cn("relative flex min-h-svh flex-col pb-4", wpOn && "has-wallpaper")} style={wpVars}>
      {wpOn && cfg && (
        <Box aria-hidden="true" className="pointer-events-none fixed inset-0 z-0 overflow-hidden">
          <div className="absolute -inset-6 bg-cover bg-center bg-no-repeat" style={{ backgroundImage: `url("${cfg.wallpaper_url}")`, filter: cfg.wallpaper_blur > 0 ? `blur(${cfg.wallpaper_blur}px)` : undefined, transform: cfg.wallpaper_blur > 0 ? "scale(1.06)" : undefined }} />
          <div className="absolute inset-0 bg-background/35 dark:bg-background/52" />
        </Box>
      )}
      <Flow column align="stretch" gap={0} className="rp-scale-shell flex-1">
        <AppHeader brandSiteName={siteBrand} selectedNodeName={current?.name} inDetail={nodeId !== null} activeView={view} activeLayout={activeLayout} themePref={themePref} isDarkTheme={isDark} skinDrawerOpen={drawerOpen} me={me} onHome={goHome} onSelectView={pickView} onWarmViews={warmExtra} onOpenShare={() => openShare(null)} onToggleSkinDrawer={() => setDrawerOpen((v) => !v)} onThemeToggle={setThemePref} />
        <main className="relative z-10 mx-auto w-full max-w-[1440px] flex-1 space-y-4 px-4 pt-4 sm:px-6">
          <SystemBanners hasNodes={nodes !== null} syncDegraded={syncDegraded} error={error} lastSyncedAt={lastSyncedAt} onRetry={retryNow} activeIncidents={liveInc} activeIncKey={incKey} dismissedIncKey={mutedInc} onDismissIncidents={() => setMutedInc(incKey)} notice={cfg?.notice} showNotice={Boolean(cfg?.notice && cfg.notice !== mutedNotice)} onDismissNotice={() => { if (cfg) setMutedNotice(cfg.notice) }} />
          {stripWarning && <p role="status" className="text-xs text-warn">{stripWarning}</p>}
          {nodeId !== null ? (
            !nodes || !cfg ? <Stack><Skeleton height="h-20" /><Skeleton height="h-80" /></Stack>
              : current && detailFailed ? <WidgetFailure retry={warmDetail} />
              : current ? (DetailView ? <DetailView node={current} historyDays={me.history_days ?? 30} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} publicPushChecks={pushes} selection={detailSelection} onSelectionChange={setDetailSelection} onBack={() => openNode(null)} onShare={openShare} /> : <Stack><Skeleton height="h-24" /><div className="grid gap-4 lg:grid-cols-2"><Skeleton height="h-52" /><Skeleton height="h-52" /></div></Stack>)
              : <EmptyPanel size="large">{t("nodeNotFound")}<Action onClick={() => openNode(null)} className="ml-2 text-brand underline">{t("backToFleet")}</Action></EmptyPanel>
          ) : !nodes || !cfg ? (
            <Columns gap={3.5} className="lg:grid-cols-3 xl:grid-cols-4">{[0, 1, 2, 3].map((i) => <Skeleton key={i} height="h-64" />)}</Columns>
          ) : (
            <>
              <LinkHealthStrip checks={pushes} onOpenNode={openNode} />
              {cfg.show_summary && <FleetOverview nodes={scopedNodes} group={speedSeriesKey(grpMode, selection)} layout={activeLayout} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} />}
              <FleetToolbar totalCount={ordered.length} groupMode={grpMode} onGroupModeChange={setGrpMode} groups={groups} validGroup={okGrp} onSelectGroup={setGrp} regionEntries={regionEntries} validRegion={okReg} onSelectRegion={setReg} query={query} onQueryChange={setQuery} searchInputRef={searchEl} statusFilter={stFilter} onStatusFilterChange={setStFilter} activeView={view} sortBy={sortBy} onSortByChange={chooseSort} sortAsc={asc} onToggleSortAsc={() => chooseSort(sortBy)} showBilling={cfg.show_billing} />
              {!ordered.length ? <EmptyPanel size="large">{t("noNodes")}</EmptyPanel>
                : !visibleNodes.length ? <EmptyPanel>{t("noMatch")}<Action onClick={() => { setQuery(""); setStFilter("all"); setGrp(null); setReg(null) }} className="ml-2 text-brand underline">{t("resetFilter")}</Action></EmptyPanel>
                : view === "grid" ? gridBody()
                : (view === "map" ? mapFailed : viewsFailed) ? <WidgetFailure retry={view === "map" ? warmMap : warmViews} />
                : view === "map" ? (MapView ? <MapView nodes={visibleNodes} onOpen={openNode} onShare={openShare} onWarmDetail={warmDetail} /> : <Skeleton height="h-96" />)
                : SecondaryView ? <SecondaryView mode={view} nodes={visibleNodes} sortBy={sortBy} sortAsc={asc} onSortByChange={chooseSort} showBilling={cfg.show_billing} targetCurrency={cfg.target_currency} onOpen={view === "matrix" ? openNode : openFromList} onShare={openShare} onWarmDetail={warmDetail} /> : <Skeleton height="h-64" />}
            </>
          )}</main>
        <SiteFooter />
      </Flow>
      {demoMode && !hideDemoPill && <DemoBannerPill onClose={() => setHideDemoPill(true)} />}
      {shareNode !== undefined && shareFailed && (
        <Box className="fixed inset-x-4 bottom-4 z-50 mx-auto max-w-md shadow-lg">
          <WidgetFailure retry={warmShare} dismiss={() => setShareNode(undefined)} />
        </Box>
      )}
      <SkinDrawerPanel open={drawerOpen} setOpen={setDrawerOpen} activeLayout={activeLayout} defaultLayout={defaultLayout} isDark={isDark} isCustom={isCustom || density !== "standard"}
        density={density} onDensity={chooseDensity} onSelectLayout={pickLayout} onReset={resetStyle} />
      {hoveredNode && hover.HoverComp && hover.preview && cfg && <hover.HoverComp key={hoveredNode.id} node={hoveredNode} layout={hover.preview.layout} hoverConfig={cfg} targetCurrency={cfg.target_currency} popoverRef={hover.popoverElRef} onEnter={hover.onPopoverEnter} onLeave={hover.onPopoverLeave} onClose={hover.dismiss} onOpenDetail={openFromList} />}
      {shareNode !== undefined && ShareView && cfg && <ShareView node={shareNode === null ? null : (ordered.find((n) => n.id === shareNode.id) ?? shareNode)} siteName={siteBrand} defaultCurrency={cfg.target_currency} onClose={() => setShareNode(undefined)} />}
    </Box>
  )
  return shell
}
