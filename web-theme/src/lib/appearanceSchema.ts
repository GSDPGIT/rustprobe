import { short as THEME_SHORT } from "../../theme.json"
import { api } from "@/lib/fleetClient"
import { STUDIO_SKIN_IDS, type StudioSkinId } from "@/lib/studioSkins"
export { getStudioSkin, isStudioSkin, resolveStudioSkin, STUDIO_SKIN_IDS, STUDIO_SKINS, type StudioSkinDef, type StudioSkinId } from "@/lib/studioSkins"

const viewModes = ["grid", "compact", "table", "matrix", "map"] as const
export type ViewMode = typeof viewModes[number]
const currencies = ["CNY", "USD", "EUR", "HKD", "JPY", "GBP"] as const
export type TargetCurrency = typeof currencies[number]
// Runtime validation needs only the identifiers, not the localized skin catalog.
const legacyLayouts = ["bento", "nezha", "komari", "terminal", "glass", "editorial", "quitaview"] as const
export type LegacyLayoutId = typeof legacyLayouts[number]
export type LayoutId = LegacyLayoutId | StudioSkinId
const paletteIds = ["p1", "p2", "p3", "p4", "p5", "p6"] as const
export type PaletteId = typeof paletteIds[number]
export type SkinId = "rustprobe" | "crystal" | "cyber" | "terminal" | "bento" | "obsidian" | "lumina"
const placeholderColors = ["red", "green", "amber", "blue", "cyan", "violet", "muted"] as const
export type PlaceholderColor = typeof placeholderColors[number]
const slaStyles = ["probe_match", "classic", "pill_bar", "dots", "heatmap", "badge_only"] as const
export type SlaStyle = typeof slaStyles[number]

type Named<T> = { id: T; name: string }
type Swatch = { swatch: [string, string, string] }
export type LayoutMeta = Named<LegacyLayoutId> & { enName: string; desc: string }
export type PaletteMeta = Named<PaletteId> & Swatch
export type SkinMeta = { id: SkinId } & Swatch

export const LAYOUTS: readonly LayoutMeta[] = [
  { id: "bento", name: "极光便当", enName: "Bento Grid", desc: "2×2 分段仪表 · 均衡圆角卡片" },
  { id: "nezha", name: "哪吒经典", enName: "Nezha Classic", desc: "左侧状态竖轨 · 四行紧凑横条" },
  { id: "komari", name: "Komari 灵动", enName: "Komari Rings", desc: "四联环形仪表 · 灵动胶囊速率" },
  { id: "terminal", name: "运维终端", enName: "Ops NOC HUD", desc: "等宽工程排版 · 高对比格栅 HUD" },
  { id: "glass", name: "液态玻璃", enName: "Liquid Glass", desc: "极光磨砂质感 · 大字号发丝条" },
  { id: "editorial", name: "瑞士网格", enName: "Linear Editorial", desc: "零阴影 1px 分割 · 瑞士排版网格" },
  { id: "quitaview", name: "QUITAVIEW", enName: "QuitaView", desc: "原生黑曜石面板 · 双栏额度卡 + 荧光进度条" },
] as const

export const LAYOUT_IDS = new Set<string>([...legacyLayouts, ...STUDIO_SKIN_IDS])
export const PALETTE_IDS = new Set<string>(paletteIds)
export const PLACEHOLDER_COLORS = new Set<string>(placeholderColors)
export const SLA_STYLES = new Set<string>(slaStyles)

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


export const LEGACY_SKIN_MAP: Record<SkinId, { layout: LayoutId; palette: PaletteId }> = {
  rustprobe: { layout: "bento", palette: "p1" },
  crystal: { layout: "glass", palette: "p1" },
  cyber: { layout: "terminal", palette: "p3" },
  terminal: { layout: "terminal", palette: "p1" },
  bento: { layout: "bento", palette: "p2" },
  obsidian: { layout: "bento", palette: "p4" },
  lumina: { layout: "komari", palette: "p1" },
}

export const SKIN_IDS = new Set(Object.keys(LEGACY_SKIN_MAP))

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

const VIEWS = new Set<string>(viewModes)
const CURRENCIES = new Set<string>(currencies)

export const MAX_CUSTOM_CSS_LEN = 16_384

const hoverSections = {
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
}
const hoverKeys = Object.keys(hoverSections) as (keyof typeof hoverSections)[]

export const DEFAULT_CONFIG = {
  layout: "s317" as LayoutId,
  palette: "p1" as PaletteId,
  skin: "rustprobe" as SkinId,
  show_summary: true,
  default_view: "grid" as ViewMode,
  show_billing: true,
  card_show_routes: false,
  card_show_unlocks: false,
  target_currency: "CNY" as TargetCurrency,
  probe_strip_bars: 24,
  push_strip_bars: 24,
  probe_placeholder_enabled: true,
  probe_placeholder_title: "OpenAI 响应",
  probe_placeholder_label: "关闭",
  probe_placeholder_color: "red" as PlaceholderColor,
  show_sla: true,
  sla_style: "probe_match" as SlaStyle,
  sla_strip_bars: 30,
  hover_enabled: true,
  ...hoverSections,
  notice: "",
  wallpaper_url: "",
  wallpaper_blur: 16,
  card_opacity: 0.82,
  custom_css: "",
}

export type ThemeConfig = typeof DEFAULT_CONFIG
export type HoverPanoramaConfig = Pick<ThemeConfig, `hover_${string}` & keyof ThemeConfig>
export type ProbePlaceholderConfig = Pick<ThemeConfig, `probe_placeholder_${string}` & keyof ThemeConfig>

type Flag = { [K in keyof ThemeConfig]: ThemeConfig[K] extends boolean ? K : never }[keyof ThemeConfig]
const flags = (Object.keys(DEFAULT_CONFIG) as (keyof ThemeConfig)[])
  .filter((key): key is Flag => typeof DEFAULT_CONFIG[key] === "boolean")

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
const stripCssEscapes = (s: string): string =>
  s
    .replace(/\\(?:\r\n|\r|\n|\f)/g, "")
    .replace(/\\([0-9a-fA-F]{1,6})(?:\r\n|[ \t\r\n\f])?/g, (_, hex: string) => {
      const cp = parseInt(hex, 16)
      if (!Number.isFinite(cp) || cp === 0 || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) {
        return "\uFFFD"
      }
      return String.fromCodePoint(cp)
    })
    .replace(/\\([\s\S])/g, "$1")

// A hex escape consumes up to six digits and one optional whitespace
// terminator. A non-hex escape consumes one character (CRLF counts as one).
function escapeEnd(css: string, start: number) {
  let end = start
  while (end < css.length && end - start < 6 && /[0-9a-fA-F]/.test(css[end])) end++
  if (end === css.length || (end !== start && !/[ \t\r\n\f]/.test(css[end]))) return end
  return end + (css.startsWith("\r\n", end) ? 2 : 1)
}

function readCssIdent(css: string, at: number) {
  while (at < css.length) {
    const ch = css[at]
    if (ch === "\\") at = escapeEnd(css, at + 1)
    else if (/[a-zA-Z0-9_-]/.test(ch)) at++
    else break
  }
  return at
}

// Stop at the outer ')' or the first unquoted declaration boundary.
function argumentEnd(css: string, open: number) {
  let depth = 1, quote = "", at = open + 1
  for (; at < css.length; at++) {
    const ch = css[at]
    if (quote) {
      if (ch === "\\") at++
      else if (ch === quote) quote = ""
    } else if (ch === '"' || ch === "'") quote = ch
    else if (ch === "(") depth++
    else if (ch === ")" && --depth === 0) break
    else if (ch === ";" || ch === "}") break
  }
  return at
}

function wallpaperToken(arg: string, token: string, plain: boolean) {
  const quoted = arg.length >= 2 && (arg[0] === '"' || arg[0] === "'") && arg.at(-1) === arg[0]
  const url = quoted ? arg.slice(1, -1).trim() : arg
  if (url !== stripCssEscapes(url).trim() || !isValidWallpaperUrl(url)) return "none"
  return plain ? token : `url("${url}")`
}

function stripBlockedAtRules(css: string): string {
  let out = "", i = 0
  while (i < css.length) {
    if (css[i] === '"' || css[i] === "'") {
      const q = css[i++]
      out += q
      while (i < css.length) {
        const ch = css[i++]
        out += ch
        if (ch === "\\" && i < css.length) out += css[i++]
        else if (ch === q || ch === "\n" || ch === "\r" || ch === "\f") break
      }
      continue
    }
    if (css[i] !== "@") {
      out += css[i++]
      continue
    }
    const start = i++
    let j = i
    while (j < css.length && /[ \t\r\n\f]/.test(css[j])) j++
    const nameEnd = readCssIdent(css, j)
    const ruleName = stripCssEscapes(css.slice(j, nameEnd)).toLowerCase()
    if (ruleName !== "import" && ruleName !== "charset" && ruleName !== "namespace") {
      out += "@"
      continue
    }
    let quote = ""
    let cursor = nameEnd
    while (cursor < css.length) {
      const ch = css[cursor++]
      if (quote) {
        if (ch === "\\" && cursor < css.length) cursor++
        else if (ch === quote || ch === "\n" || ch === "\r" || ch === "\f") quote = ""
      } else if (ch === '"' || ch === "'") quote = ch
      else if (ch === ";") break
      else if (ch === "{" || ch === "}") { cursor--; break }
    }
    i = cursor > start ? cursor : start + 1
  }
  return out
}

const STRIPPED_URL_FNS = new Set([
  "image-set", "-webkit-image-set", "src", "image", "cross-fade", "-webkit-cross-fade",
])

function sanitizeCssTokens(css: string): string {
  let result = "", cursor = 0
  while (cursor < css.length) {
    const start = cursor
    if (!/[a-zA-Z_\\-]/.test(css[start])) {
      result += css[cursor++]
      continue
    }
    cursor = readCssIdent(css, start)
    const ident = css.slice(start, cursor)
    const key = stripCssEscapes(ident).toLowerCase()
    let next = cursor
    while (next < css.length && /[ \t\r\n\f]/.test(css[next])) next++

    if ((key === "url" || key === "expression" || STRIPPED_URL_FNS.has(key)) && css[next] === "(") {
      const end = argumentEnd(css, next)
      const closed = css[end] === ")"
      cursor = closed ? end + 1 : end
      if (key === "url") {
        result += closed
          ? wallpaperToken(css.slice(next + 1, end).trim(), css.slice(start, cursor), ident.toLowerCase() === "url")
          : "none"
      } else if (STRIPPED_URL_FNS.has(key)) {
        result += "none"
      }
    } else if (css[next] === ":" && (key === "-moz-binding" || key === "behavior")) {
      cursor = next + 1
      while (cursor < css.length && !/[;}\n\r]/.test(css[cursor])) cursor++
      if (css[cursor] === ";") cursor++
    } else if (css[next] === ":" && (key === "javascript" || key === "vbscript")) {
      cursor = next + 1
    } else if (key !== "-moz-binding") result += ident
  }
  return result
}

/**
 * Safely sanitizes admin-supplied custom CSS before injecting into `<style>`:
 * - Caps length to 16,384 chars.
 * - Converges (up to 64 passes) while stripping `<`, CSS comments, escaped/plain `@import`, `@charset` & `@namespace`,
 *   disallowed `url(...)` targets (only valid `https://` URLs with hostnames or single-slash `/` paths),
 *   `image-set(...)`/`-webkit-image-set(...)`, and legacy XSS vectors (`expression(`, `-moz-binding`, `behavior:`, `javascript:`, `vbscript:`).
 */
export function sanitizeCustomCss(raw: string): string {
  if (typeof raw !== "string") return ""
  let css = raw.slice(0, MAX_CUSTOM_CSS_LEN)

  for (let iter = 0; iter < 64; iter++) {
    let next = css
      .replace(/</g, "")
      .replace(/\/\*[\s\S]*?(?:\*\/|$)/g, "")

    next = stripBlockedAtRules(next)
    next = sanitizeCssTokens(next)

    if (next === css) break
    css = next
  }

  return css.trim().slice(0, MAX_CUSTOM_CSS_LEN)
}

export function hoverHistory(config: HoverPanoramaConfig | null) {
  const ping = config?.hover_show_latency
  const resources = config?.hover_show_resources
  const series = ping ? resources ? "all" : "ping" : "metrics"
  return { needsHistory: Boolean(ping || resources), series } as const
}

export const hasAnyHoverSection = (cfg: HoverPanoramaConfig): boolean =>
  cfg.hover_enabled && hoverKeys.some(key => cfg[key])

function clampNum(val: unknown, fallback: number, min: number, max: number): number {
  const n = typeof val === "number" ? val : typeof val === "string" && val.trim() !== "" ? Number(val) : NaN
  if (!Number.isFinite(n)) return fallback
  return Math.min(max, Math.max(min, n))
}

const selected = <T extends string>(value: unknown, valid: ReadonlySet<string>) =>
  typeof value === "string" && valid.has(value) ? value as T : undefined

const choice = <T extends string>(value: unknown, valid: ReadonlySet<string>, fallback: T) =>
  selected<T>(value, valid) ?? fallback

function pickNonEmptyString(val: unknown, fallback: string): string {
  if (typeof val !== "string") return fallback
  const trimmed = val.trim()
  return trimmed ? trimmed : fallback
}

export function normalizeConfig(saved: Record<string, unknown>): ThemeConfig {
  const rawWp = typeof saved.wallpaper_url === "string" ? saved.wallpaper_url.trim() : ""
  const explicitLayout = selected<LayoutId>(saved.layout, LAYOUT_IDS)
  const legacy = selected<SkinId>(saved.skin, SKIN_IDS)

  // Invalid, non-empty legacy IDs used Bento. A specified layout resets the palette.
  const preset = typeof saved.skin === "string" && saved.skin
    ? LEGACY_SKIN_MAP[legacy ?? "rustprobe"]
    : DEFAULT_CONFIG
  const layout = explicitLayout ?? preset.layout
  const palette = choice(saved.palette, PALETTE_IDS, explicitLayout ? DEFAULT_CONFIG.palette : preset.palette)
  const skin = legacy ?? layoutPaletteToLegacySkin(layout, palette)

  const cfg = { ...DEFAULT_CONFIG, layout, palette, skin }
  for (const key of flags) {
    const value = saved[key]
    if (typeof value === "boolean") cfg[key] = value
  }
  cfg.default_view = choice(saved.default_view, VIEWS, cfg.default_view)
  cfg.target_currency = choice(saved.target_currency, CURRENCIES, cfg.target_currency)
  cfg.probe_placeholder_color = choice(saved.probe_placeholder_color, PLACEHOLDER_COLORS, cfg.probe_placeholder_color)
  cfg.sla_style = choice(saved.sla_style, SLA_STYLES, cfg.sla_style)
  cfg.probe_placeholder_title = pickNonEmptyString(saved.probe_placeholder_title, cfg.probe_placeholder_title)
  cfg.probe_placeholder_label = pickNonEmptyString(saved.probe_placeholder_label, cfg.probe_placeholder_label)
  for (const key of ["probe_strip_bars", "push_strip_bars", "sla_strip_bars"] as const) {
    cfg[key] = Math.round(clampNum(saved[key], cfg[key], key === "sla_strip_bars" ? 7 : 12, 60))
  }
  cfg.wallpaper_url = isValidWallpaperUrl(rawWp) ? rawWp : ""
  cfg.wallpaper_blur = clampNum(saved.wallpaper_blur, cfg.wallpaper_blur, 0, 64)
  cfg.card_opacity = clampNum(saved.card_opacity, cfg.card_opacity, 0.3, 1)
  if (typeof saved.notice === "string") cfg.notice = saved.notice.trim()
  if (typeof saved.custom_css === "string") cfg.custom_css = sanitizeCustomCss(saved.custom_css)
  return cfg
}

export const loadConfig = async (): Promise<ThemeConfig> => {
  try {
    const settings = await api<Record<string, unknown>>(`/themes/${THEME_SHORT}/config`)
    return normalizeConfig(settings)
  } catch { return DEFAULT_CONFIG }
}
