import { useCallback, useEffect, useState } from "preact/hooks"
import {
  getStudioSkin,
  LAYOUT_IDS,
  layoutPaletteToLegacySkin,
  LEGACY_SKIN_MAP,
  PALETTE_IDS,
  resolveStudioSkin,
  SKIN_IDS,
  type LayoutId,
  type PaletteId,
  type SkinId,
  type StudioSkinDef,
} from "@/lib/appearanceSchema"

export type ThemePref = "light" | "dark" | "system"

const SYSTEM_DARK_MQ = typeof matchMedia === "function" ? matchMedia("(prefers-color-scheme: dark)") : null

function readQueryParam(keys: readonly string[]): string {
  try {
    const sp = new URLSearchParams(window.location.search)
    for (const k of keys) {
      const val = (sp.get(k) ?? "").trim()
      if (val) return val
    }
  } catch {}
  return ""
}

function urlLayoutOverride(): LayoutId | undefined {
  const raw = readQueryParam(["layout", "skin"])
  return raw && LAYOUT_IDS.has(raw) ? (raw as LayoutId) : undefined
}

function urlModeOverride(): ThemePref | undefined {
  const raw = readQueryParam(["mode"]).toLowerCase()
  return raw === "light" || raw === "dark" || raw === "system" ? raw : undefined
}

export function useThemePreference() {
  const [pref, setPref] = useState<ThemePref>(() => {
    const queryMode = urlModeOverride()
    if (queryMode) return queryMode
    const queryLayout = urlLayoutOverride()
    const querySkin = queryLayout ? getStudioSkin(queryLayout) : null
    if (querySkin) return querySkin.defaultDark ? "dark" : "light"
    try {
      const stored = localStorage.getItem("theme")
      if (stored === "light" || stored === "dark") return stored
      const savedLayout = localStorage.getItem("rustprobe_layout")
      const savedSkin = savedLayout ? getStudioSkin(savedLayout) : null
      if (savedSkin) return savedSkin.defaultDark ? "dark" : "light"
    } catch {}
    return "light"
  })

  const [systemDark, setSystemDark] = useState(() => SYSTEM_DARK_MQ?.matches ?? false)

  useEffect(() => {
    if (!SYSTEM_DARK_MQ) return
    const onChange = (ev: MediaQueryListEvent) => setSystemDark(ev.matches)
    SYSTEM_DARK_MQ.addEventListener("change", onChange)
    return () => SYSTEM_DARK_MQ.removeEventListener("change", onChange)
  }, [])

  const isDark = pref === "dark" || (pref === "system" && systemDark)

  useEffect(() => {
    document.documentElement.classList.toggle("dark", isDark)
  }, [isDark])

  const updatePref = useCallback((next: ThemePref) => {
    try {
      if (next === "system") localStorage.removeItem("theme")
      else localStorage.setItem("theme", next)
    } catch {}
    const darkNow = next === "dark" || (next === "system" && (SYSTEM_DARK_MQ?.matches ?? false))
    document.documentElement.classList.toggle("dark", darkNow)
    setPref(next)
  }, [])

  return [pref, updatePref, isDark] as const
}

const STUDIO_TOKENS: readonly [`--${string}`, (skin: StudioSkinDef) => string][] = [
  ["--background", (skin) => skin.pageBg],
  ["--foreground", (skin) => skin.fg],
  ["--card", (skin) => skin.cardSolid],
  ["--card-foreground", (skin) => skin.fg],
  ["--popover", (skin) => skin.cardSolid],
  ["--primary", (skin) => skin.accent],
  ["--primary-foreground", (skin) => skin.dark ? "#090b10" : "#ffffff"],
  ["--secondary", (skin) => skin.subBg],
  ["--secondary-foreground", (skin) => skin.fg],
  ["--muted", (skin) => skin.subBg],
  ["--muted-foreground", (skin) => skin.muted],
  ["--accent", (skin) => skin.subBg],
  ["--accent-foreground", (skin) => skin.fg],
  ["--border", (skin) => skin.border],
  ["--ring", (skin) => skin.accent],
  ["--brand", (skin) => skin.accent],
  ["--online", (skin) => skin.okHex],
  ["--maint", (skin) => skin.dark ? "#38bdf8" : "#0284c7"],
  ["--offline", (skin) => skin.muted],
  ["--warn", (skin) => skin.dark ? "#fbbf24" : "#d97706"],
  ["--danger", (skin) => skin.offHex],
  ["--bar-track", (skin) => skin.trackBg],
  ["--radius", (skin) => skin.sharp ? "0.375rem" : skin.glass ? "1.125rem" : "0.875rem"],
  ["--studio-bg", (skin) => skin.bgCss],
  ["--studio-card", (skin) => skin.cardBg],
  ["--studio-border", (skin) => skin.border],
  ["--studio-sub", (skin) => skin.subBg],
]

export function syncAppearanceDom(layout: LayoutId, palette: PaletteId, isDark: boolean) {
  const el = document.documentElement
  el.dataset.layout = layout
  el.dataset.palette = palette
  el.dataset.skin = layoutPaletteToLegacySkin(layout, palette)

  const skin = resolveStudioSkin(layout, isDark)
  if (!skin) {
    delete el.dataset.studio
    delete el.dataset.studioTone
    for (const [key] of STUDIO_TOKENS) el.style.removeProperty(key)
    return
  }

  el.dataset.studio = "1"
  el.dataset.studioTone = skin.dark ? "dark" : "light"
  el.classList.toggle("dark", skin.dark)
  for (const [key, value] of STUDIO_TOKENS) el.style.setProperty(key, value(skin))
}

export function useAppearanceState(siteLayout: LayoutId, sitePalette: PaletteId, isDark: boolean) {
  const [override, setOverride] = useState<{ layout?: LayoutId; palette?: PaletteId }>(() => {
    const fromUrl = urlLayoutOverride()
    if (fromUrl) return { layout: fromUrl }
    try {
      const savedLayout = localStorage.getItem("rustprobe_layout")
      const savedPalette = localStorage.getItem("rustprobe_palette")
      const validPalette = savedPalette && PALETTE_IDS.has(savedPalette) ? (savedPalette as PaletteId) : undefined
      if (savedLayout && LAYOUT_IDS.has(savedLayout)) {
        return { layout: savedLayout as LayoutId, palette: validPalette }
      }
      if (validPalette) return { palette: validPalette }
      const legacy = localStorage.getItem("skin")
      if (legacy) return LEGACY_SKIN_MAP[SKIN_IDS.has(legacy) ? legacy as SkinId : "rustprobe"]
    } catch {}
    return {}
  })

  const activeLayout: LayoutId = override.layout ?? siteLayout
  const activePalette: PaletteId = override.palette ?? sitePalette
  const isCustom = override.layout !== undefined || override.palette !== undefined

  useEffect(() => {
    syncAppearanceDom(activeLayout, activePalette, isDark)
  }, [activeLayout, activePalette, isDark])

  const selectLayout = useCallback(
    (next: LayoutId) => {
      try {
        localStorage.setItem("rustprobe_layout", next)
        if (override.palette) localStorage.setItem("rustprobe_palette", override.palette)
        localStorage.removeItem("skin")
        const cur = new URL(window.location.href)
        if (cur.searchParams.has("layout") || cur.searchParams.has("skin")) {
          cur.searchParams.delete("skin")
          cur.searchParams.set("layout", next)
          history.replaceState({}, "", cur.pathname + cur.search + cur.hash)
        }
      } catch {}
      syncAppearanceDom(next, activePalette, isDark)
      setOverride((prev) => ({ ...prev, layout: next }))
    },
    [activePalette, isDark, override.palette],
  )

  const resetAppearance = useCallback(() => {
    try {
      for (const k of ["rustprobe_layout", "rustprobe_layout_light", "rustprobe_layout_dark", "rustprobe_palette", "skin"]) {
        localStorage.removeItem(k)
      }
      const url = new URL(location.href)
      if (url.searchParams.has("layout") || url.searchParams.has("skin")) {
        url.searchParams.delete("layout")
        url.searchParams.delete("skin")
        history.replaceState(history.state, "", url.pathname + url.search + url.hash)
      }
    } catch {}
    syncAppearanceDom(siteLayout, sitePalette, isDark)
    setOverride({})
  }, [siteLayout, sitePalette, isDark])

  return { activeLayout, activePalette, isCustom, selectLayout, resetAppearance }
}
