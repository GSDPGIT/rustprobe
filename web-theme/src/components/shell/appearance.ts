import { useOnMount } from "@/lib/lifetime"
import { useCallback, useEffect, useState } from "preact/hooks"
import * as schema from "@/lib/appearanceSchema"

export type ThemePref = "light" | "dark" | "system"

const SYSTEM_DARK_MQ = typeof matchMedia === "function" ? matchMedia("(prefers-color-scheme: dark)") : null

// Storage access itself can throw in a private or embedded browsing context.
type PreferenceStore = "localStorage" | "sessionStorage"
function optional<T>(read: () => T) {
  try { return read() } catch { return undefined }
}

export const readPref = (store: PreferenceStore, key: string) =>
  optional(() => globalThis[store].getItem(key)) ?? ""

export function savePref(store: PreferenceStore, key: string, value: string) {
  optional(() => globalThis[store].setItem(key, value))
}

// Decode once from storage. A blocked write still changes the live view.
export function usePreference<T extends string | null>(
  key: string, decode: (raw: string) => T, store: PreferenceStore = "localStorage",
) {
  const [value, setValue] = useState<T>(() => decode(readPref(store, key)))
  const choose = (next: T & string) => {
    setValue(next)
    savePref(store, key, next)
  }
  return [value, choose] as const
}

export const useDismissed = (key: string) => usePreference(key, value => value, "sessionStorage")

const readQueryParam = (...keys: string[]) =>
  optional(() => {
    const query = new URLSearchParams(window.location.search)
    return keys.map(key => query.get(key)?.trim()).find(Boolean)
  }) ?? ""

const readLayoutId = (key?: string | null) =>
  key && schema.LAYOUT_IDS.has(key) ? key as schema.LayoutId : undefined
const urlLayoutOverride = () => readLayoutId(readQueryParam("layout", "skin"))

function initialTheme(): ThemePref {
  const mode = readQueryParam("mode").toLowerCase()
  if (mode === "light" || mode === "dark" || mode === "system") return mode
  const query = schema.getStudioSkin(urlLayoutOverride())
  if (query) return query.defaultDark ? "dark" : "light"
  const theme = readPref("localStorage", "theme")
  if (theme === "light" || theme === "dark") return theme
  return schema.getStudioSkin(readPref("localStorage", "rustprobe_layout"))?.defaultDark ? "dark" : "light"
}

function followSystem(change: (dark: boolean) => void) {
  const media = SYSTEM_DARK_MQ
  if (!media) return
  const sync = (event: MediaQueryListEvent) => change(event.matches)
  media.addEventListener("change", sync)
  return () => media.removeEventListener("change", sync)
}

const night = (mode: ThemePref, system = SYSTEM_DARK_MQ?.matches ?? false) =>
  mode === "dark" || (mode === "system" && system)

const setDark = (dark: boolean) => { document.documentElement.classList.toggle("dark", dark) }

export function useThemePreference() {
  const [pref, choose] = useState(initialTheme)
  const [system, change] = useState(() => SYSTEM_DARK_MQ?.matches ?? false)
  const isDark = night(pref, system)
  useOnMount(() => followSystem(change))
  useEffect(() => setDark(isDark), [isDark])

  const updatePref = useCallback((next: ThemePref) => {
    optional(() => next === "system" ? localStorage.removeItem("theme") : localStorage.setItem("theme", next))
    setDark(night(next))
    choose(next)
  }, [choose])
  return [pref, updatePref, isDark] as const
}

const STUDIO_TOKENS: readonly [`--${string}`, (skin: schema.StudioSkinDef) => string][] = [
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

export function syncAppearanceDom(layout: schema.LayoutId, palette: schema.PaletteId, isDark: boolean) {
  const el = document.documentElement
  el.dataset.layout = layout
  el.dataset.palette = palette
  el.dataset.skin = schema.layoutPaletteToLegacySkin(layout, palette)

  const skin = schema.resolveStudioSkin(layout, isDark)
  if (!skin) {
    delete el.dataset.studio
    delete el.dataset.studioTone
    for (const [key] of STUDIO_TOKENS) el.style.removeProperty(key)
  } else {
    el.dataset.studio = "1"
    el.dataset.studioTone = skin.dark ? "dark" : "light"
    setDark(skin.dark)
    for (const [key, value] of STUDIO_TOKENS) el.style.setProperty(key, value(skin))
  }
}

type CustomStyle = { layout?: schema.LayoutId; palette?: schema.PaletteId }
function restoreStyle(): CustomStyle {
  const layout = urlLayoutOverride()
  if (layout) return { layout }
  return optional(() => {
    const saved = readLayoutId(localStorage.getItem("rustprobe_layout"))
    const color = localStorage.getItem("rustprobe_palette")
    const palette = color && schema.PALETTE_IDS.has(color) ? color as schema.PaletteId : undefined
    if (saved) return { layout: saved, palette }
    if (palette) return { palette }
    const legacy = localStorage.getItem("skin")
    if (legacy) return schema.LEGACY_SKIN_MAP[schema.SKIN_IDS.has(legacy) ? legacy as schema.SkinId : "rustprobe"]
  }) ?? {}
}

function updateLayoutUrl(layout?: schema.LayoutId) {
  const url = new URL(location.href)
  const params = url.searchParams
  if (!params.has("layout") && !params.has("skin")) return
  params.delete("skin")
  if (layout) params.set("layout", layout)
  else params.delete("layout")
  history.replaceState(layout ? {} : history.state, "", url.pathname + url.search + url.hash)
}

export function useAppearanceState(siteLayout: schema.LayoutId, sitePalette: schema.PaletteId, isDark: boolean) {
  const [override, setOverride] = useState(restoreStyle)
  const activeLayout: schema.LayoutId = override.layout ?? siteLayout
  const activePalette: schema.PaletteId = override.palette ?? sitePalette
  const isCustom = override.layout !== undefined || override.palette !== undefined

  useEffect(() => syncAppearanceDom(activeLayout, activePalette, isDark), [activeLayout, activePalette, isDark])

  const selectLayout = useCallback(
    (next: schema.LayoutId) => {
      optional(() => {
        localStorage.setItem("rustprobe_layout", next)
        if (override.palette) localStorage.setItem("rustprobe_palette", override.palette)
        localStorage.removeItem("skin")
        updateLayoutUrl(next)
      })
      syncAppearanceDom(next, activePalette, isDark)
      setOverride((prev) => ({ ...prev, layout: next }))
    },
    [activePalette, isDark, override.palette],
  )

  const resetAppearance = useCallback(() => {
    optional(() => {
      for (const k of ["rustprobe_layout", "rustprobe_layout_light", "rustprobe_layout_dark", "rustprobe_palette", "skin"]) {
        localStorage.removeItem(k)
      }
      updateLayoutUrl()
    })
    syncAppearanceDom(siteLayout, sitePalette, isDark)
    setOverride({})
  }, [siteLayout, sitePalette, isDark])

  return { activeLayout, activePalette, isCustom, selectLayout, resetAppearance }
}
