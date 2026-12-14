import { short as THEME_SHORT } from "../../theme.json"
import { api } from "@/lib/fleetClient"
import {
  getStudioSkin,
  isStudioSkin,
  resolveStudioSkin,
  STUDIO_SKIN_IDS,
  STUDIO_SKINS,
  type StudioSkinDef,
  type StudioSkinId,
} from "@/lib/studioSkins"

export { getStudioSkin, isStudioSkin, resolveStudioSkin, STUDIO_SKIN_IDS, STUDIO_SKINS, type StudioSkinDef, type StudioSkinId }

export type ViewMode = "grid" | "compact" | "table" | "matrix" | "map"
export type TargetCurrency = "CNY" | "USD" | "EUR" | "HKD" | "JPY" | "GBP"
export type LegacyLayoutId = "bento" | "nezha" | "komari" | "terminal" | "glass" | "editorial" | "quitaview"
export type LayoutId = LegacyLayoutId | StudioSkinId
export type PaletteId = "p1" | "p2" | "p3" | "p4" | "p5" | "p6"
export type SkinId = "rustprobe" | "crystal" | "cyber" | "terminal" | "bento" | "obsidian" | "lumina"
export type PlaceholderColor = "red" | "green" | "amber" | "blue" | "cyan" | "violet" | "muted"
export type SlaStyle = "probe_match" | "classic" | "pill_bar" | "dots" | "heatmap" | "badge_only"

export type LayoutMeta = {
  id: LegacyLayoutId
  name: string
  enName: string
  desc: string
}

export type PaletteMeta = {
  id: PaletteId
  name: string
  swatch: [string, string, string]
}

export type SkinMeta = {
  id: SkinId
  swatch: [string, string, string]
}

export const LAYOUTS: readonly LayoutMeta[] = [
  { id: "bento", name: "极光便当", enName: "Bento Grid", desc: "2×2 分段仪表 · 均衡圆角卡片" },
  { id: "nezha", name: "哪吒经典", enName: "Nezha Classic", desc: "左侧状态竖轨 · 四行紧凑横条" },
  { id: "komari", name: "Komari 灵动", enName: "Komari Rings", desc: "四联环形仪表 · 灵动胶囊速率" },
  { id: "terminal", name: "运维终端", enName: "Ops NOC HUD", desc: "等宽工程排版 · 高对比格栅 HUD" },
  { id: "glass", name: "液态玻璃", enName: "Liquid Glass", desc: "极光磨砂质感 · 大字号发丝条" },
  { id: "editorial", name: "瑞士网格", enName: "Linear Editorial", desc: "零阴影 1px 分割 · 瑞士排版网格" },
  { id: "quitaview", name: "QUITAVIEW", enName: "QuitaView", desc: "原生黑曜石面板 · 双栏额度卡 + 荧光进度条" },
] as const

export const LAYOUT_IDS = new Set<string>([...LAYOUTS.map((l) => l.id), ...STUDIO_SKIN_IDS])
export const PALETTE_IDS = new Set<string>(["p1", "p2", "p3", "p4", "p5", "p6"])
export const PLACEHOLDER_COLORS = new Set<string>(["red", "green", "amber", "blue", "cyan", "violet", "muted"])
export const SLA_STYLES = new Set<string>(["probe_match", "classic", "pill_bar", "dots", "heatmap", "badge_only"])

export const PALETTES_BY_LAYOUT: Record<LegacyLayoutId, readonly PaletteMeta[]> = {
  bento: [
    { id: "p1", name: "极光靛蓝", swatch: ["#f4f6fb", "#3b82f6", "#10b981"] },
    { id: "p2", name: "奶油暖纸", swatch: ["#f7f3eb", "#d97745", "#5a8f69"] },
    { id: "p3", name: "翡翠森屿", swatch: ["#eff7f3", "#059669", "#14b8a6"] },
    { id: "p4", name: "曜石黑金", swatch: ["#0d0d10", "#d4af37", "#f5d77f"] },
    { id: "p5", name: "樱花绯红", swatch: ["#fdf2f5", "#e11d48", "#fb7185"] },
    { id: "p6", name: "暮光紫罗兰", swatch: ["#f5f3ff", "#7c3aed", "#a78bfa"] },
  ],
  nezha: [
    { id: "p1", name: "经典海蓝", swatch: ["#f0f5fc", "#2563eb", "#38bdf8"] },
    { id: "p2", name: "深海青碧", swatch: ["#eef8f9", "#0891b2", "#2dd4bf"] },
    { id: "p3", name: "丹霞琥珀", swatch: ["#fdf6ee", "#d97706", "#f59e0b"] },
    { id: "p4", name: "极夜石墨", swatch: ["#14161a", "#64748b", "#94a3b8"] },
    { id: "p5", name: "翠竹清风", swatch: ["#f0f8f2", "#16a34a", "#4ade80"] },
    { id: "p6", name: "玫瑰陶红", swatch: ["#fcf2f3", "#be123c", "#f43f5e"] },
  ],
  komari: [
    { id: "p1", name: "灵动天青", swatch: ["#f0f9ff", "#0284c7", "#38bdf8"] },
    { id: "p2", name: "薰衣草雾", swatch: ["#f6f3ff", "#8b5cf6", "#c084fc"] },
    { id: "p3", name: "蜜桃珊瑚", swatch: ["#fff4f0", "#f97316", "#fb7185"] },
    { id: "p4", name: "薄荷苏打", swatch: ["#ecfdf5", "#10b981", "#34d399"] },
    { id: "p5", name: "星夜靛紫", swatch: ["#111322", "#6366f1", "#a855f7"] },
    { id: "p6", name: "鎏金黑曜", swatch: ["#12100e", "#eab308", "#f59e0b"] },
  ],
  terminal: [
    { id: "p1", name: "矩阵磷绿", swatch: ["#0d1512", "#22c55e", "#4ade80"] },
    { id: "p2", name: "琥珀示波", swatch: ["#14110b", "#f59e0b", "#fbbf24"] },
    { id: "p3", name: "赛博霓虹青", swatch: ["#0b1120", "#06b6d4", "#22d3ee"] },
    { id: "p4", name: "告警赤红", swatch: ["#170d0e", "#ef4444", "#fb7185"] },
    { id: "p5", name: "冰川冷白", swatch: ["#f1f5f9", "#0f172a", "#3b82f6"] },
    { id: "p6", name: "德古拉紫", swatch: ["#15121f", "#a855f7", "#f472b6"] },
  ],
  glass: [
    { id: "p1", name: "琉璃极光", swatch: ["#eef2ff", "#8b5cf6", "#06b6d4"] },
    { id: "p2", name: "冰川晴空", swatch: ["#ecfeff", "#0ea5e9", "#60a5fa"] },
    { id: "p3", name: "晚霞珊瑚", swatch: ["#fff1f2", "#f43f5e", "#fb923c"] },
    { id: "p4", name: "幻彩紫晶", swatch: ["#faf5ff", "#a855f7", "#ec4899"] },
    { id: "p5", name: "碧海晴波", swatch: ["#f0fdfa", "#14b8a6", "#38bdf8"] },
    { id: "p6", name: "暗夜水银", swatch: ["#101318", "#94a3b8", "#e2e8f0"] },
  ],
  editorial: [
    { id: "p1", name: "纯粹黑白", swatch: ["#fafafa", "#171717", "#525252"] },
    { id: "p2", name: "瑞士国际红", swatch: ["#faf9f7", "#dc2626", "#171717"] },
    { id: "p3", name: "克莱因蓝", swatch: ["#f7f9fc", "#1d4ed8", "#3b82f6"] },
    { id: "p4", name: "橄榄纪事", swatch: ["#f8f9f5", "#4d7c0f", "#65a30d"] },
    { id: "p5", name: "焦糖复古", swatch: ["#faf6f0", "#b45309", "#d97706"] },
    { id: "p6", name: "午夜青灰", swatch: ["#f4f6f8", "#334155", "#0284c7"] },
  ],
  quitaview: [
    { id: "p1", name: "黑曜荧光绿", swatch: ["#0b0b0d", "#30d158", "#e5e5ea"] },
    { id: "p2", name: "钴蓝点阵", swatch: ["#0b0c10", "#3b82f6", "#30d158"] },
    { id: "p3", name: "极简银墨", swatch: ["#0c0c0e", "#d4d4d8", "#71717a"] },
    { id: "p4", name: "暖金精工", swatch: ["#0e0c09", "#f59e0b", "#30d158"] },
    { id: "p5", name: "灵动紫晶", swatch: ["#0d0b14", "#8b5cf6", "#30d158"] },
    { id: "p6", name: "石墨薄荷", swatch: ["#0a0f0e", "#14b8a6", "#5eead4"] },
  ],
} as const

export const SKINS: readonly SkinMeta[] = [
  { id: "rustprobe", swatch: ["#f4f6fb", "#3b82f6", "#10b981"] },
  { id: "crystal", swatch: ["#eef2ff", "#8b5cf6", "#06b6d4"] },
  { id: "cyber", swatch: ["#0b1120", "#00e5ff", "#f43f5e"] },
  { id: "terminal", swatch: ["#111820", "#22c55e", "#f59e0b"] },
  { id: "bento", swatch: ["#f7f3eb", "#d97745", "#5a8f69"] },
  { id: "obsidian", swatch: ["#0d0d10", "#d4af37", "#f5d77f"] },
  { id: "lumina", swatch: ["#f5f7fb", "#3b82f6", "#a855f7"] },
] as const

export const SKIN_IDS = new Set<string>(SKINS.map((s) => s.id))

export const LEGACY_SKIN_MAP: Record<SkinId, { layout: LayoutId; palette: PaletteId }> = {
  rustprobe: { layout: "bento", palette: "p1" },
  crystal: { layout: "glass", palette: "p1" },
  cyber: { layout: "terminal", palette: "p3" },
  terminal: { layout: "terminal", palette: "p1" },
  bento: { layout: "bento", palette: "p2" },
  obsidian: { layout: "bento", palette: "p4" },
  lumina: { layout: "komari", palette: "p1" },
}

export function layoutPaletteToLegacySkin(layout: LayoutId, palette: PaletteId): SkinId {
  if (layout === "glass") return "crystal"
  if (layout === "terminal") return palette === "p3" ? "cyber" : "terminal"
  if (layout === "komari") return "lumina"
  if (layout === "bento") {
    if (palette === "p2") return "bento"
    if (palette === "p4") return "obsidian"
  }
  return "rustprobe"
}

export type HoverPanoramaConfig = {
  hover_enabled: boolean
  hover_show_latency: boolean
  hover_show_routes: boolean
  hover_show_unlocks: boolean
  hover_show_resources: boolean
  hover_show_hardware: boolean
  hover_show_traffic: boolean
  hover_show_containers: boolean
  hover_show_alerts: boolean
  hover_show_billing: boolean
  hover_show_tags: boolean
}

export type ProbePlaceholderConfig = {
  probe_placeholder_enabled: boolean
  probe_placeholder_title: string
  probe_placeholder_label: string
  probe_placeholder_color: PlaceholderColor
}

export type ThemeConfig = {
  layout: LayoutId
  palette: PaletteId
  skin: SkinId
  show_summary: boolean
  default_view: ViewMode
  show_billing: boolean
  card_show_routes: boolean
  card_show_unlocks: boolean
  target_currency: TargetCurrency
  probe_strip_bars: number
  push_strip_bars: number
  show_sla: boolean
  sla_style: SlaStyle
  sla_strip_bars: number
  notice: string
  wallpaper_url: string
  wallpaper_blur: number
  card_opacity: number
  custom_css: string
} & ProbePlaceholderConfig &
  HoverPanoramaConfig

const VIEWS = new Set<string>(["grid", "compact", "table", "matrix", "map"])
const CURRENCIES = new Set<string>(["CNY", "USD", "EUR", "HKD", "JPY", "GBP"])

export const MAX_CUSTOM_CSS_LEN = 16_384

export const DEFAULT_CONFIG: ThemeConfig = {
  layout: "s317",
  palette: "p1",
  skin: "rustprobe",
  show_summary: true,
  default_view: "grid",
  show_billing: true,
  card_show_routes: false,
  card_show_unlocks: false,
  target_currency: "CNY",
  probe_strip_bars: 24,
  push_strip_bars: 24,
  probe_placeholder_enabled: true,
  probe_placeholder_title: "OpenAI 响应",
  probe_placeholder_label: "关闭",
  probe_placeholder_color: "red",
  show_sla: true,
  sla_style: "probe_match",
  sla_strip_bars: 30,
  hover_enabled: true,
  hover_show_latency: true,
  hover_show_routes: true,
  hover_show_unlocks: true,
  hover_show_resources: false,
  hover_show_hardware: false,
  hover_show_traffic: false,
  hover_show_containers: false,
  hover_show_alerts: false,
  hover_show_billing: false,
  hover_show_tags: false,
  notice: "",
  wallpaper_url: "",
  wallpaper_blur: 16,
  card_opacity: 0.82,
  custom_css: "",
}

export function isValidWallpaperUrl(raw?: string | null): boolean {
  if (!raw) return false
  const u = raw.trim()
  if (!u || /[\s\x00-\x1f\x7f"'()\\]/.test(u)) return false
  if (u.startsWith("https://")) {
    try {
      const parsed = new URL(u)
      return parsed.protocol === "https:" && parsed.hostname.length > 0
    } catch {
      return false
    }
  }
  return u.startsWith("/") && !u.startsWith("//")
}

/**
 * Decodes CSS escape sequences (`\\HHHHHH ` hex escapes and `\\x` char escapes)
 * solely for security pattern detection so obfuscated keywords cannot slip through.
 */
function stripCssEscapes(s: string): string {
  return s
    .replace(/\\(?:\r\n|\r|\n|\f)/g, "")
    .replace(/\\([0-9a-fA-F]{1,6})(?:\r\n|[ \t\r\n\f])?/g, (_, hex: string) => {
      const cp = parseInt(hex, 16)
      if (!Number.isFinite(cp) || cp === 0 || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) {
        return "\uFFFD"
      }
      return String.fromCodePoint(cp)
    })
    .replace(/\\([\s\S])/g, "$1")
}

function readCssIdent(s: string, start: number): number {
  let i = start
  while (i < s.length) {
    const ch = s[i]
    if (ch === "\\") {
      i++
      if (i >= s.length) break
      const hexStart = i
      while (i < s.length && i - hexStart < 6 && /[0-9a-fA-F]/.test(s[i])) i++
      if (i > hexStart) {
        if (s[i] === "\r" && s[i + 1] === "\n") i += 2
        else if (i < s.length && /[ \t\r\n\f]/.test(s[i])) i++
      } else {
        if (s[i] === "\r" && s[i + 1] === "\n") i += 2
        else i++
      }
      continue
    }
    if (/[a-zA-Z0-9_-]/.test(ch)) {
      i++
      continue
    }
    break
  }
  return i
}

function skipWs(s: string, start: number): number {
  let i = start
  while (i < s.length && /[ \t\r\n\f]/.test(s[i])) i++
  return i
}

function findMatchingParen(s: string, openIdx: number): { endIdx: number; closed: boolean } {
  let j = openIdx + 1
  let depth = 1
  let quote: string | null = null
  while (j < s.length) {
    const c = s[j]
    if (quote) {
      if (c === "\\") {
        j += 2
        continue
      }
      if (c === quote) quote = null
      j++
      continue
    }
    if (c === '"' || c === "'") {
      quote = c
      j++
      continue
    }
    if (c === "(") {
      depth++
      j++
      continue
    }
    if (c === ")") {
      depth--
      if (depth === 0) return { endIdx: j, closed: true }
      j++
      continue
    }
    if (c === ";" || c === "}") {
      return { endIdx: j, closed: false }
    }
    j++
  }
  return { endIdx: j, closed: false }
}

function sanitizeCssTokens(css: string): string {
  let out = ""
  let i = 0
  while (i < css.length) {
    const ch = css[i]
    if (/[a-zA-Z_-]/.test(ch) || ch === "\\") {
      const identEnd = readCssIdent(css, i)
      if (identEnd > i) {
        const rawIdent = css.slice(i, identEnd)
        const decoded = stripCssEscapes(rawIdent).toLowerCase()
        const afterWs = skipWs(css, identEnd)

        if (decoded === "url" && css[afterWs] === "(") {
          const { endIdx, closed } = findMatchingParen(css, afterWs)
          const rawArg = css.slice(afterWs + 1, endIdx).trim()
          let unwrapped = rawArg
          if (
            rawArg.length >= 2 &&
            ((rawArg[0] === '"' && rawArg[rawArg.length - 1] === '"') ||
              (rawArg[0] === "'" && rawArg[rawArg.length - 1] === "'"))
          ) {
            unwrapped = rawArg.slice(1, -1).trim()
          }
          const unescapedArg = stripCssEscapes(unwrapped).trim()
          const safe = closed && unwrapped === unescapedArg && isValidWallpaperUrl(unescapedArg)
          if (safe) {
            out += rawIdent.toLowerCase() === "url" ? css.slice(i, endIdx + 1) : `url("${unescapedArg}")`
          } else {
            out += "none"
          }
          i = closed ? endIdx + 1 : endIdx
          continue
        }

        if (decoded === "expression" && css[afterWs] === "(") {
          const { endIdx, closed } = findMatchingParen(css, afterWs)
          i = closed ? endIdx + 1 : endIdx
          continue
        }

        if (decoded === "-moz-binding" || decoded === "behavior") {
          if (css[afterWs] === ":") {
            let j = afterWs + 1
            while (j < css.length && css[j] !== ";" && css[j] !== "}" && css[j] !== "\n" && css[j] !== "\r") j++
            if (css[j] === ";") j++
            i = j
            continue
          }
          if (decoded === "-moz-binding") {
            i = identEnd
            continue
          }
        }

        if ((decoded === "javascript" || decoded === "vbscript") && css[afterWs] === ":") {
          i = afterWs + 1
          continue
        }

        out += rawIdent
        i = identEnd
        continue
      }
    }
    out += ch
    i++
  }
  return out
}

/**
 * Safely sanitizes admin-supplied custom CSS before injecting into `<style>`:
 * - Caps length to 16,384 chars.
 * - Converges (up to 64 passes) while stripping `<`, CSS comments, escaped/plain `@import` & `@charset`,
 *   disallowed `url(...)` targets (only valid `https://` URLs with hostnames or single-slash `/` paths),
 *   and legacy XSS vectors (`expression(`, `-moz-binding`, `behavior:`, `javascript:`, `vbscript:`).
 */
export function sanitizeCustomCss(raw: string): string {
  if (typeof raw !== "string") return ""
  let css = raw.slice(0, MAX_CUSTOM_CSS_LEN)

  for (let iter = 0; iter < 64; iter++) {
    let next = css
      .replace(/</g, "")
      .replace(/\/\*[\s\S]*?(?:\*\/|$)/g, "")

    next = next.replace(/@[^;{}]*(?:;|(?=[{}])|$)/gm, (match) => {
      const decoded = stripCssEscapes(match)
      return /^@\s*(?:import|charset)\b/i.test(decoded) ? "" : match
    })

    next = sanitizeCssTokens(next)

    if (next === css) break
    css = next
  }

  return css.trim().slice(0, MAX_CUSTOM_CSS_LEN)
}

export function hasAnyHoverSection(cfg: HoverPanoramaConfig): boolean {
  return (
    cfg.hover_enabled &&
    (cfg.hover_show_latency ||
      cfg.hover_show_routes ||
      cfg.hover_show_unlocks ||
      cfg.hover_show_resources ||
      cfg.hover_show_hardware ||
      cfg.hover_show_traffic ||
      cfg.hover_show_containers ||
      cfg.hover_show_alerts ||
      cfg.hover_show_billing ||
      cfg.hover_show_tags)
  )
}

function clampNum(val: unknown, fallback: number, min: number, max: number): number {
  const n = typeof val === "number" ? val : typeof val === "string" && val.trim() !== "" ? Number(val) : NaN
  if (!Number.isFinite(n)) return fallback
  return Math.min(max, Math.max(min, n))
}

function pickBool(val: unknown, fallback: boolean): boolean {
  return typeof val === "boolean" ? val : fallback
}

function pickNonEmptyString(val: unknown, fallback: string): string {
  if (typeof val !== "string") return fallback
  const trimmed = val.trim()
  return trimmed ? trimmed : fallback
}

export function normalizeConfig(saved: Record<string, unknown>): ThemeConfig {
  const rawWp = typeof saved.wallpaper_url === "string" ? saved.wallpaper_url.trim() : ""
  const hasExplicitLayout = typeof saved.layout === "string" && LAYOUT_IDS.has(saved.layout)
  const hasExplicitPalette = typeof saved.palette === "string" && PALETTE_IDS.has(saved.palette)
  const hasValidLegacySkin = typeof saved.skin === "string" && SKIN_IDS.has(saved.skin)

  // Skin-only preferences predate layouts. Their original default was Bento, not Studio.
  const legacyMapped = typeof saved.skin === "string" && saved.skin
    ? LEGACY_SKIN_MAP[hasValidLegacySkin ? saved.skin as SkinId : "rustprobe"]
    : null
  const layout: LayoutId = hasExplicitLayout
    ? (saved.layout as LayoutId)
    : (legacyMapped?.layout ?? DEFAULT_CONFIG.layout)
  const palette: PaletteId = hasExplicitPalette
    ? (saved.palette as PaletteId)
    : !hasExplicitLayout && legacyMapped
      ? legacyMapped.palette
      : DEFAULT_CONFIG.palette
  const skin: SkinId = hasValidLegacySkin ? (saved.skin as SkinId) : layoutPaletteToLegacySkin(layout, palette)

  return {
    layout,
    palette,
    skin,
    show_summary: pickBool(saved.show_summary, DEFAULT_CONFIG.show_summary),
    default_view:
      typeof saved.default_view === "string" && VIEWS.has(saved.default_view)
        ? (saved.default_view as ViewMode)
        : DEFAULT_CONFIG.default_view,
    show_billing: pickBool(saved.show_billing, DEFAULT_CONFIG.show_billing),
    card_show_routes: pickBool(saved.card_show_routes, DEFAULT_CONFIG.card_show_routes),
    card_show_unlocks: pickBool(saved.card_show_unlocks, DEFAULT_CONFIG.card_show_unlocks),
    target_currency:
      typeof saved.target_currency === "string" && CURRENCIES.has(saved.target_currency)
        ? (saved.target_currency as TargetCurrency)
        : DEFAULT_CONFIG.target_currency,
    probe_strip_bars: Math.round(clampNum(saved.probe_strip_bars, DEFAULT_CONFIG.probe_strip_bars, 12, 60)),
    push_strip_bars: Math.round(clampNum(saved.push_strip_bars, DEFAULT_CONFIG.push_strip_bars, 12, 60)),
    probe_placeholder_enabled: pickBool(saved.probe_placeholder_enabled, DEFAULT_CONFIG.probe_placeholder_enabled),
    probe_placeholder_title: pickNonEmptyString(saved.probe_placeholder_title, DEFAULT_CONFIG.probe_placeholder_title),
    probe_placeholder_label: pickNonEmptyString(saved.probe_placeholder_label, DEFAULT_CONFIG.probe_placeholder_label),
    probe_placeholder_color:
      typeof saved.probe_placeholder_color === "string" && PLACEHOLDER_COLORS.has(saved.probe_placeholder_color)
        ? (saved.probe_placeholder_color as PlaceholderColor)
        : DEFAULT_CONFIG.probe_placeholder_color,
    show_sla: pickBool(saved.show_sla, DEFAULT_CONFIG.show_sla),
    sla_style:
      typeof saved.sla_style === "string" && SLA_STYLES.has(saved.sla_style)
        ? (saved.sla_style as SlaStyle)
        : DEFAULT_CONFIG.sla_style,
    sla_strip_bars: Math.round(clampNum(saved.sla_strip_bars, DEFAULT_CONFIG.sla_strip_bars, 7, 60)),
    hover_enabled: pickBool(saved.hover_enabled, DEFAULT_CONFIG.hover_enabled),
    hover_show_latency: pickBool(saved.hover_show_latency, DEFAULT_CONFIG.hover_show_latency),
    hover_show_routes: pickBool(saved.hover_show_routes, DEFAULT_CONFIG.hover_show_routes),
    hover_show_unlocks: pickBool(saved.hover_show_unlocks, DEFAULT_CONFIG.hover_show_unlocks),
    hover_show_resources: pickBool(saved.hover_show_resources, DEFAULT_CONFIG.hover_show_resources),
    hover_show_hardware: pickBool(saved.hover_show_hardware, DEFAULT_CONFIG.hover_show_hardware),
    hover_show_traffic: pickBool(saved.hover_show_traffic, DEFAULT_CONFIG.hover_show_traffic),
    hover_show_containers: pickBool(saved.hover_show_containers, DEFAULT_CONFIG.hover_show_containers),
    hover_show_alerts: pickBool(saved.hover_show_alerts, DEFAULT_CONFIG.hover_show_alerts),
    hover_show_billing: pickBool(saved.hover_show_billing, DEFAULT_CONFIG.hover_show_billing),
    hover_show_tags: pickBool(saved.hover_show_tags, DEFAULT_CONFIG.hover_show_tags),
    notice: typeof saved.notice === "string" ? saved.notice.trim() : DEFAULT_CONFIG.notice,
    wallpaper_url: isValidWallpaperUrl(rawWp) ? rawWp : "",
    wallpaper_blur: clampNum(saved.wallpaper_blur, DEFAULT_CONFIG.wallpaper_blur, 0, 64),
    card_opacity: clampNum(saved.card_opacity, DEFAULT_CONFIG.card_opacity, 0.3, 1),
    custom_css: typeof saved.custom_css === "string" ? sanitizeCustomCss(saved.custom_css) : DEFAULT_CONFIG.custom_css,
  }
}

export function loadConfig(): Promise<ThemeConfig> {
  return api<Record<string, unknown>>(`/themes/${THEME_SHORT}/config`)
    .then(normalizeConfig)
    .catch(() => DEFAULT_CONFIG)
}
