import { Cluster, Row, Split, Stack, Toolbar } from "@/components/Layout"
import { useEffect, useRef, useState } from "preact/hooks"
import { incidentBody, type Incident, type MeResponse } from "@/lib/fleetClient"
import { resolveStudioSkin, type LayoutId, type ViewMode } from "@/lib/appearanceSchema"
import { LangSwitcher } from "@/components/NodeSignals"
import {
  IconAlert, IconChevronDown, IconChevronRight, IconGlobe, IconGrid, IconMatrix, IconMegaphone,
  IconMoon, IconRefresh, IconRows, IconSettings, IconShare, IconSun, IconSystem, IconTable, IconX,
} from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { useI18n } from "@/lib/i18n"
import { SkinDrawerTrigger } from "./SkinDrawer"
import type { ThemePref } from "./appearance"

const SYNC_CLOCK = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false })

function BrandMarkTile({ layout, isDark }: { layout: LayoutId; isDark: boolean }) {
  const skin = resolveStudioSkin(layout, isDark), arch = skin?.arch ?? "capsule-rings"
  const fg = skin?.fg ?? "currentColor", accent = skin?.accent ?? "var(--brand)", border = skin?.border ?? "var(--border)"
  const bg = skin ? (isDark ? "rgba(255,255,255,0.05)" : skin.cardSolid) : "var(--card)"
  const glyph = arch === "terminal-hud" ? (
    <svg viewBox="0 0 16 16" fill="none" className="size-3.5"><path d="M3.5 5L7 8l-3.5 3M8.5 11H12.5" stroke={fg} stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" /></svg>
  ) : arch === "flighty-pass" ? (
    <svg viewBox="0 0 16 16" fill="none" className="size-3.5"><circle cx="8" cy="8" r="5.6" stroke={accent} stroke-width="1.2" opacity="0.45" /><path d="M8 8L11.8 4.2" stroke={accent} stroke-width="1.4" stroke-linecap="round" /><circle cx="8" cy="8" r="1.4" fill={fg} /></svg>
  ) : arch === "border-beam-2col" || arch === "linear-cycle-2col" ? (
    <svg viewBox="0 0 16 16" fill="none" className="size-3.5"><path d="M3 11.2L11.2 3M3 7L7 3M7.5 13L13 7.5" stroke={isDark ? fg : accent} stroke-width="1.45" stroke-linecap="round" /></svg>
  ) : arch === "mclaren-mono-2col" || arch === "segmented-16" ? (
    <svg viewBox="0 0 16 16" fill="none" className="size-3.5"><rect x="2.5" y="3" width="2.4" height="10" rx="0.8" fill={accent} /><path d="M7 5.2h6.5M7 8h4.5M7 10.8h6.5" stroke={fg} stroke-width="1.35" stroke-linecap="round" opacity="0.8" /></svg>
  ) : (
    <svg viewBox="0 0 16 16" fill="none" className="size-3.5"><path d="M1.8 8.8h2.5l1.7-5 2.4 8.2 1.8-3.2h4" stroke={accent} stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round" /></svg>
  )

  return (
    <span className="grid size-7 shrink-0 place-items-center transition-colors" style={{
      borderRadius: skin?.sharp ? "6px" : "9px", backgroundColor: bg, border: `1px solid ${border}`,
      boxShadow: isDark ? "inset 0 1px 0 rgba(255,255,255,0.12)" : "0 1px 3px rgba(15,23,42,0.06), inset 0 1px 0 rgba(255,255,255,0.95)",
    }}>{glyph}</span>
  )
}

export function AppHeader({
  brandSiteName, selectedNodeName, inDetail, activeView, activeLayout, themePref, isDarkTheme,
  skinDrawerOpen, me, onHome, onSelectView, onWarmViews, onOpenShare, onToggleSkinDrawer, onThemeToggle,
}: {
  brandSiteName: string; selectedNodeName?: string; inDetail: boolean; activeView: ViewMode; activeLayout: LayoutId
  themePref: ThemePref; isDarkTheme: boolean; skinDrawerOpen: boolean; me: MeResponse
  onHome: () => void; onSelectView: (v: ViewMode) => void; onWarmViews: () => void
  onOpenShare: () => void; onToggleSkinDrawer: () => void; onThemeToggle: (mode: ThemePref) => void
}) {
  const { t } = useI18n()
  const [menuOpen, setMenuOpen] = useState(false)
  const menuRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    if (!menuOpen) return
    const onOutside = (e: PointerEvent) => { if (menuRef.current && !menuRef.current.contains(e.target as globalThis.Node)) setMenuOpen(false) }
    const onEsc = (e: KeyboardEvent) => { if (e.key === "Escape") setMenuOpen(false) }
    document.addEventListener("pointerdown", onOutside)
    document.addEventListener("keydown", onEsc)
    return () => { document.removeEventListener("pointerdown", onOutside); document.removeEventListener("keydown", onEsc) }
  }, [menuOpen])

  const views = [["grid", t("viewGrid"), IconGrid], ["compact", t("viewCompact"), IconRows], ["table", t("viewTable"), IconTable], ["matrix", t("viewMatrix"), IconMatrix], ["map", t("viewMap"), IconGlobe]] as const
  const themes = [["light", t("themeLight"), IconSun], ["dark", t("themeDark"), IconMoon], ["system", t("themeSystem"), IconSystem]] as const

  return (
    <header className="skin-header sticky top-0 z-30 border-b border-border/80 bg-background/80 backdrop-blur-md">
      <Toolbar gap={0} className="mx-auto max-w-[1440px] gap-x-2.5 gap-y-2 px-3 py-2 sm:flex-nowrap sm:gap-3 sm:px-6 sm:py-2.5">
        <Row shrinkable className="max-w-[55vw] sm:max-w-none">
          <button type="button" onClick={onHome} className="group inline-flex min-w-0 items-center gap-2 text-left sm:gap-2.5">
            <BrandMarkTile layout={activeLayout} isDark={isDarkTheme} />
            <span className="truncate text-[14px] font-semibold tracking-tight text-foreground transition-opacity group-hover:opacity-80 sm:text-[15px]">{brandSiteName}</span>
          </button>
          {selectedNodeName && <span className="hidden truncate text-xs text-muted-foreground sm:inline">/ {selectedNodeName}</span>}
        </Row>

        {!inDetail && (
          <Split role="group" aria-label="View Mode" onPointerEnter={onWarmViews}
            gap={0} className="order-last h-8 w-full rounded-lg border bg-muted/60 p-0.5 sm:order-none sm:ml-auto sm:w-auto sm:justify-start">
            {views.map(([mode, label, Icon]) => (
              <button key={mode} type="button" aria-pressed={activeView === mode} onClick={() => onSelectView(mode)} title={label}
                className={cn("inline-flex h-full flex-1 items-center justify-center gap-1 rounded-md px-2 text-xs leading-none font-medium transition-all sm:flex-none", activeView === mode ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>
                <Icon className="size-3.5" /><span className="hidden lg:inline">{label}</span>
              </button>
            ))}
          </Split>
        )}

        <Row gap={1.5} className="shrink-0 sm:gap-2">
          {!inDetail && (
            <button type="button" title={t("statusBadge")} onClick={onOpenShare}
              className="hidden h-8 items-center gap-1 rounded-lg border bg-card px-2.5 text-xs leading-none font-medium text-foreground shadow-2xs transition-colors hover:bg-accent sm:inline-flex">
              <IconShare className="size-3.5 text-brand" /><span className="hidden xl:inline">{t("statusBadge")}</span>
            </button>
          )}
          <div className="hidden sm:inline-flex"><LangSwitcher /></div>
          <SkinDrawerTrigger activeLayout={activeLayout} open={skinDrawerOpen} onToggle={onToggleSkinDrawer} />
          <div role="group" aria-label="Theme" className="hidden h-8 items-center rounded-lg border bg-muted/60 p-0.5 sm:inline-flex">
            {themes.map(([mode, tip, Icon]) => (
              <button key={mode} type="button" title={tip} aria-pressed={themePref === mode} onClick={() => onThemeToggle(mode)}
                className={cn("inline-flex h-full w-7 items-center justify-center rounded-md transition-all", themePref === mode ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>
                <Icon className="size-3.5" />
              </button>
            ))}
          </div>
          <button type="button" title={isDarkTheme ? t("themeLight") : t("themeDark")} aria-label={isDarkTheme ? t("themeLight") : t("themeDark")}
            onClick={() => onThemeToggle(isDarkTheme ? "light" : "dark")}
            className="inline-flex size-8 items-center justify-center rounded-lg border bg-card text-foreground shadow-2xs transition-colors hover:bg-accent sm:hidden">
            {isDarkTheme ? <IconSun className="size-3.5 text-warn" /> : <IconMoon className="size-3.5 text-brand" />}
          </button>
          <a href="/admin/" className="hidden h-8 items-center gap-1.5 rounded-lg border bg-card px-2.5 text-xs leading-none font-medium text-foreground shadow-2xs transition-colors hover:bg-accent sm:inline-flex">
            <IconSettings className="size-3.5 text-muted-foreground" /><span>{me.authed ? t("console") : t("login")}</span>
          </a>
          <div ref={menuRef} className="relative sm:hidden">
            <button type="button" aria-label="更多操作" aria-expanded={menuOpen} onClick={() => setMenuOpen((v) => !v)}
              className="inline-flex size-8 items-center justify-center rounded-lg border bg-card text-foreground shadow-2xs transition-colors hover:bg-accent">
              <svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true" className="size-3.5"><circle cx="3" cy="8" r="1.4" /><circle cx="8" cy="8" r="1.4" /><circle cx="13" cy="8" r="1.4" /></svg>
            </button>
            {menuOpen && (
              <Stack space={2} className="absolute right-0 top-10 z-50 w-48 rounded-xl border bg-popover p-2.5 text-xs shadow-lg">
                <Split className="px-1"><span className="text-[11px] text-muted-foreground">语言</span><LangSwitcher /></Split>
                {!inDetail && (
                  <button type="button" onClick={() => { setMenuOpen(false); onOpenShare() }} className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left font-medium text-foreground transition-colors hover:bg-accent">
                    <IconShare className="size-3.5 text-brand" /><span>{t("statusBadge")}</span>
                  </button>
                )}
                <a href="/admin/" onClick={() => setMenuOpen(false)} className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 font-medium text-foreground transition-colors hover:bg-accent">
                  <IconSettings className="size-3.5 text-muted-foreground" /><span>{me.authed ? t("console") : t("login")}</span>
                </a>
              </Stack>
            )}
          </div>
        </Row>
      </Toolbar>
    </header>
  )
}

const BANNER_THEMES = [
  { wrap: "border-danger/35 bg-danger/[0.06]", icon: "text-danger", badge: "bg-danger/16 text-danger", label: "严重故障" },
  { wrap: "border-maint/35 bg-maint/[0.06]", icon: "text-maint", badge: "bg-maint/16 text-maint", label: "计划维护" },
  { wrap: "border-brand/35 bg-brand/[0.06]", icon: "text-brand", badge: "bg-brand/14 text-brand", label: "常规通知" },
] as const

export function SystemBanners({
  hasNodes, syncDegraded, error, lastSyncedAt, onRetry, activeIncidents, activeIncKey, dismissedIncKey, onDismissIncidents, notice, showNotice, onDismissNotice,
}: {
  hasNodes: boolean; syncDegraded: boolean; error: string | null; lastSyncedAt: number | null; onRetry: () => void
  activeIncidents: Incident[]; activeIncKey: string; dismissedIncKey: string; onDismissIncidents: () => void
  notice?: string; showNotice: boolean; onDismissNotice: () => void
}) {
  const [collapsed, setCollapsed] = useState(false)
  const low = (v?: string) => (v || "").toLowerCase()
  const isMaint = (inc: Incident) => ["scheduled", "maintenance"].includes(low(inc.status)) || low(inc.severity) === "maintenance"
  const head = activeIncidents[0]
  const theme = head ? (activeIncidents.some((i) => low(i.severity) === "critical") ? BANNER_THEMES[0]
    : activeIncidents.every(isMaint) ? BANNER_THEMES[1]
    : activeIncidents.every((i) => low(i.severity) === "info") ? BANNER_THEMES[2]
    : { wrap: "border-warn/35 bg-warn/[0.06]", icon: "text-warn", badge: "bg-warn/18 text-warn", label: low(head.severity) === "warning" ? "部分降级" : "实时事件" }) : null

  return (
    <>
      {hasNodes && (syncDegraded || error) && (
        <Toolbar role="alert" gap={2.5} className="surface border-warn/40 bg-warn/[0.08] px-4 py-2.5 text-xs text-foreground">
          <Row shrinkable>
            <IconAlert className="size-4 shrink-0 text-warn" />
            <span className="leading-snug">实时状态同步异常，当前展示的是 <strong className="tnum font-semibold text-warn">{lastSyncedAt ? SYNC_CLOCK.format(lastSyncedAt) : "最近"}</strong> 最近缓存（正在自动重连…）</span>
          </Row>
          <button type="button" onClick={onRetry} className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-warn/40 bg-card px-2.5 py-1 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
            <IconRefresh className="size-3.5 text-warn" />立即重试
          </button>
        </Toolbar>
      )}

      {head && theme && activeIncKey !== dismissedIncKey && (
        <div className={cn("surface overflow-hidden px-4 py-2.5 text-xs", theme.wrap)}>
          <Split gap={3}>
            <button type="button" onClick={() => setCollapsed((c) => !c)} className="flex min-w-0 flex-1 items-center gap-2 text-left">
              <IconAlert className={cn("size-4 shrink-0", theme.icon)} />
              <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-semibold", theme.badge)}>{theme.label}</span>
              <span className="truncate font-semibold text-foreground">{head.title}</span>
              {activeIncidents.length > 1 && <span className="tnum shrink-0 text-[11px] text-muted-foreground">(+{activeIncidents.length - 1} 项)</span>}
              {collapsed ? <IconChevronRight className="size-3.5 shrink-0 text-muted-foreground" /> : <IconChevronDown className="size-3.5 shrink-0 text-muted-foreground" />}
            </button>
            <button type="button" title="隐藏当前事件提示" onClick={onDismissIncidents} className="rounded p-0.5 text-muted-foreground hover:bg-muted hover:text-foreground"><IconX className="size-3.5" /></button>
          </Split>
          {!collapsed && (
            <Stack space={1.5} className="mt-2 border-t border-border/60 pt-2">
              {activeIncidents.map((inc) => (
                <div key={inc.id} className="leading-relaxed text-muted-foreground">
                  {activeIncidents.length > 1 && <span className="mr-1.5 font-semibold text-foreground">{inc.title}：</span>}
                  <span>{incidentBody(inc) || "运维团队正在跟进处理中。"}</span>
                </div>
              ))}
            </Stack>
          )}
        </div>
      )}

      {showNotice && notice && (
        <Split align="start" gap={3} className="surface border-brand/25 bg-brand/[0.05] px-4 py-2.5 text-xs dark:border-brand/35 dark:bg-brand/[0.08]">
          <Row align="start" gap={2.5} className="leading-relaxed"><IconMegaphone className="mt-0.5 size-4 shrink-0 text-brand" /><p className="whitespace-pre-wrap text-foreground/95">{notice}</p></Row>
          <button type="button" title="折叠公告" onClick={onDismissNotice} className="rounded p-0.5 text-muted-foreground hover:bg-muted hover:text-foreground"><IconX className="size-3.5" /></button>
        </Split>
      )}

      {!hasNodes && error && <div role="alert" className="rounded-lg border border-danger/30 bg-danger/10 px-3.5 py-2 text-xs text-danger">{error}</div>}
    </>
  )
}

export function SiteFooter() {
  const year = Math.max(2026, new Date().getFullYear())
  return (
    <footer className="relative z-10 mx-auto mt-10 w-full max-w-[1440px] px-4 sm:px-6">
      <div aria-hidden="true" className="h-px w-full" style={{ background: "linear-gradient(90deg, transparent 0%, var(--border) 18%, var(--border) 82%, transparent 100%)" }} />
      <div className="flex flex-col items-center justify-between gap-3 py-5 text-xs text-muted-foreground sm:flex-row">
        <Cluster gap={0} className="justify-center gap-x-2 gap-y-1 sm:justify-start">
          <span className="inline-flex items-center gap-1.5 font-semibold tracking-tight text-foreground"><span className="size-1.5 rounded-full bg-online/90" />RustProbe</span>
          <span aria-hidden="true" className="opacity-35">/</span>
          <span className="tnum">© {year} <strong className="font-semibold tracking-wide text-foreground">GSDP</strong></span>
          <span aria-hidden="true" className="hidden opacity-35 sm:inline">·</span>
          <span className="hidden text-[11px] tracking-wide opacity-80 sm:inline">All rights reserved</span>
        </Cluster>
        <a href="https://github.com/GSDPGIT/rustprobe" target="_blank" rel="noopener noreferrer" title="GitHub Repository · GSDPGIT/rustprobe"
          className="group inline-flex items-center gap-2 rounded-full border border-border/80 bg-card/75 px-3.5 py-1.5 text-[11.5px] font-medium text-foreground/90 shadow-2xs backdrop-blur-xs transition-all duration-200 hover:border-brand/50 hover:bg-card hover:text-foreground hover:shadow-sm">
          <svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground transition-colors group-hover:text-brand">
            <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z" />
          </svg>
          <span className="font-mono text-[11px] tracking-tight">GSDPGIT/rustprobe</span>
          <span aria-hidden="true" className="text-[11px] leading-none text-muted-foreground transition-transform duration-200 group-hover:translate-x-0.5 group-hover:-translate-y-0.5 group-hover:text-brand">↗</span>
        </a>
      </div>
    </footer>
  )
}

export function DemoBannerPill({ onClose }: { onClose: () => void }) {
  const { lang } = useI18n()
  const en = lang.startsWith("en"), ja = lang.startsWith("ja")
  return (
    <aside aria-label={en ? "Demo Environment Notice" : ja ? "デモ環境の案内" : "模拟演示站提示"}
      className="fixed right-3.5 bottom-3.5 z-40 flex items-center gap-2 rounded-full border border-border/80 bg-card/90 px-3 py-1.5 text-[11.5px] text-foreground shadow-lg backdrop-blur-md">
      <span className="size-1.5 shrink-0 rounded-full bg-brand dot-pulse" aria-hidden="true" />
      <span className="font-medium">{en ? "Simulated Demo · Sample Fleet Data" : ja ? "デモ環境 · サンプルデータ表示中" : "仅为模拟演示站 · 非真实服务器数据"}</span>
      <a href={en ? "https://rustprobe.com/en/" : "https://rustprobe.com/"} target="_blank" rel="noopener noreferrer" className="text-[11px] font-semibold text-brand hover:underline">{en ? "Website ↗" : ja ? "公式サイト ↗" : "返回官网 ↗"}</a>
      <button type="button" onClick={onClose} aria-label={en ? "Dismiss notice" : ja ? "案内を閉じる" : "关闭提示"} className="ml-0.5 inline-flex size-4 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-muted hover:text-foreground">×</button>
    </aside>
  )
}
