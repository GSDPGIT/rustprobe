import type { ConfigField, ConfigTitle } from "./types.ts"

const ALLOWED_TYPES = new Set<string>(["string", "text", "number", "boolean", "select"])
const PROTO_KEYS = new Set(["__proto__", "constructor", "prototype"])
const META_KEYS = new Set(["schema", "theme", "exported_at", "version"])
const FORBIDDEN_CSS = ["@import", "@charset", "javascript:", "vbscript:", "expression(", "-moz-binding", "behavior:"]
// oxlint-disable-next-line no-control-regex
const UNSAFE_URL_CHARS = /[\s\x00-\x1f\x7f"'()\\@<>;]/

export const LEGACY_SKIN_MAP: Record<string, { layout: string; palette: string }> = {
  rustprobe: { layout: "bento", palette: "p1" },
  crystal: { layout: "glass", palette: "p1" },
  cyber: { layout: "terminal", palette: "p3" },
  terminal: { layout: "terminal", palette: "p1" },
  bento: { layout: "bento", palette: "p2" },
  obsidian: { layout: "bento", palette: "p4" },
  lumina: { layout: "komari", palette: "p1" },
}

const isOptString = (v: unknown): boolean => v === undefined || typeof v === "string"

function parseStrictNumber(raw: unknown): number {
  if (typeof raw === "number") return raw
  return typeof raw === "string" && raw.trim() !== "" ? Number(raw) : NaN
}

export function fits(field: ConfigField, value: unknown): boolean {
  if (field.type === "boolean") return typeof value === "boolean"
  if (field.type === "number") {
    return (
      typeof value === "number" &&
      Number.isFinite(value) &&
      (field.min === undefined || value >= field.min) &&
      (field.max === undefined || value <= field.max)
    )
  }
  if (field.type === "select") {
    return Boolean(field.options?.some((opt) => opt.value === value))
  }
  return typeof value === "string"
}

export function configForm(config: unknown): (ConfigField | ConfigTitle)[] {
  if (!Array.isArray(config)) return []
  const usedKeys = new Set<string>()

  const valid = config.filter((raw): raw is ConfigField | ConfigTitle => {
    if (!raw || typeof raw !== "object") return false
    const entry = raw as Record<string, unknown>
    if (entry.type === "title") {
      return typeof entry.label === "string" && entry.label.length > 0
    }
    const { key, type, label, help, options, min, max } = entry
    if (typeof key !== "string" || !key || usedKeys.has(key)) return false
    if (typeof type !== "string" || !ALLOWED_TYPES.has(type)) return false
    if (!isOptString(label) || !isOptString(help)) return false
    if ((min !== undefined && typeof min !== "number") || (max !== undefined && typeof max !== "number")) {
      return false
    }
    if (type === "select") {
      const validOpts =
        Array.isArray(options) &&
        options.every(
          (opt: unknown) =>
            Boolean(opt) &&
            typeof opt === "object" &&
            typeof (opt as { value?: unknown }).value === "string" &&
            (opt as { value: string }).value !== "" &&
            isOptString((opt as { label?: unknown }).label),
        )
      if (!validOpts) return false
    }
    const field = entry as unknown as ConfigField
    if (!fits(field, field.default)) return false
    usedKeys.add(key)
    return true
  })

  return valid.filter((item, idx) => {
    if (item.type !== "title") return true
    const following = valid[idx + 1]
    return following !== undefined && following.type !== "title"
  })
}

export function configFields(config: unknown): ConfigField[] {
  return configForm(config).filter((item): item is ConfigField => item.type !== "title")
}

export function configSections(form: (ConfigField | ConfigTitle)[]): { label: string; fields: ConfigField[] }[] {
  const groups: { label: string; fields: ConfigField[] }[] = []
  for (const item of form) {
    if (item.type === "title") {
      groups.push({ label: item.label, fields: [] })
    } else {
      if (groups.length === 0) groups.push({ label: "通用", fields: [] })
      groups[groups.length - 1].fields.push(item)
    }
  }
  return groups
}

export function configValues(fields: ConfigField[], saved: Record<string, unknown>): Record<string, unknown> {
  const resolved: Record<string, unknown> = {}
  for (const field of fields) {
    resolved[field.key] = fits(field, saved[field.key]) ? saved[field.key] : field.default
  }

  const layoutField = fields.find((f) => f.key === "layout")
  const paletteField = fields.find((f) => f.key === "palette")
  const legacyDeclared = fields.some((f) => f.key === "skin")
  if (layoutField && paletteField && !legacyDeclared && !fits(layoutField, saved.layout) && typeof saved.skin === "string") {
    const migrated = Object.hasOwn(LEGACY_SKIN_MAP, saved.skin)
      ? LEGACY_SKIN_MAP[saved.skin]
      : saved.skin && LEGACY_SKIN_MAP.rustprobe
    if (migrated) {
      if (fits(layoutField, migrated.layout)) resolved.layout = migrated.layout
      if (!fits(paletteField, saved.palette) && fits(paletteField, migrated.palette)) {
        resolved.palette = migrated.palette
      }
    }
  }
  return resolved
}

export function configOverrides(
  fields: ConfigField[],
  saved: Record<string, unknown>,
  values: Record<string, unknown>,
): Record<string, unknown> {
  const result = { ...saved }
  for (const field of fields) {
    if (values[field.key] === field.default) delete result[field.key]
    else result[field.key] = values[field.key]
  }
  if (fields.some((f) => f.key === "layout") && !fields.some((f) => f.key === "skin")) {
    delete result.skin
  }
  return result
}

function isSafeWallpaperUrl(raw: string): boolean {
  const trimmed = raw.trim()
  if (!trimmed) return true
  if (trimmed.length > 1024 || UNSAFE_URL_CHARS.test(trimmed)) return false
  if (trimmed.startsWith("https://")) {
    try {
      const parsed = new URL(trimmed)
      return parsed.protocol === "https:" && Boolean(parsed.hostname) && !parsed.username && !parsed.password
    } catch {
      return false
    }
  }
  return trimmed.startsWith("/") && !trimmed.startsWith("//")
}

function isUnsafeCustomCss(css: string): boolean {
  if (css.length > 16_384 || css.includes("<") || css.includes("\0")) return true
  const lowered = css.toLowerCase()
  return FORBIDDEN_CSS.some((token) => lowered.includes(token))
}

export function buildSanitizedThemePreset(
  themeShort: string,
  fields: readonly ConfigField[],
  values: Record<string, unknown>,
): Record<string, unknown> {
  const themeConfig: Record<string, unknown> = {}
  for (const field of fields) {
    const val = values[field.key]
    if (field.type === "boolean") {
      themeConfig[field.key] = Boolean(val)
    } else if (field.type === "number") {
      const num = parseStrictNumber(val)
      themeConfig[field.key] = fits(field, num) ? num : field.default
    } else {
      themeConfig[field.key] = typeof val === "string" ? val : String(field.default ?? "")
    }
  }
  return {
    schema: "rustprobe-theme-preset/v1",
    theme: themeShort,
    exported_at: new Date().toISOString(),
    theme_config: themeConfig,
  }
}

type PresetImportResult =
  | { ok: true; values: Record<string, unknown>; appliedCount: number; ignoredKeys: string[]; fullReset: boolean }
  | { ok: false; error: string }

export function parseThemePresetImport(
  rawText: string,
  fields: readonly ConfigField[],
  fallbackValues: Record<string, unknown>,
): PresetImportResult {
  if (rawText.length > 64 * 1024) {
    return { ok: false, error: "配置文件体积超过 64 KiB 上限" }
  }
  let doc: unknown
  try {
    doc = JSON.parse(rawText)
  } catch {
    return { ok: false, error: "JSON 格式解析失败，请检查文件内容" }
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) {
    return { ok: false, error: "配置内容必须为 JSON 对象" }
  }

  const root = doc as Record<string, unknown>
  const wrapped =
    root.theme_config !== null &&
    typeof root.theme_config === "object" &&
    !Array.isArray(root.theme_config)
  const payload = wrapped ? (root.theme_config as Record<string, unknown>) : root

  const fieldMap = new Map(fields.map((f) => [f.key, f]))
  const nextValues: Record<string, unknown> = wrapped
    ? Object.fromEntries(fields.map((f) => [f.key, f.default]))
    : { ...fallbackValues }

  let appliedCount = 0
  const ignoredKeys: string[] = []

  for (const [key, val] of Object.entries(payload)) {
    if (PROTO_KEYS.has(key)) continue
    const field = fieldMap.get(key)
    if (!field) {
      if (!META_KEYS.has(key)) ignoredKeys.push(key)
      continue
    }
    const label = field.label || key
    if (field.type === "boolean") {
      if (typeof val !== "boolean") return { ok: false, error: `字段「${label}」需要布尔值` }
      nextValues[key] = val
    } else if (field.type === "number") {
      const num = parseStrictNumber(val)
      if (!fits(field, num)) return { ok: false, error: `字段「${label}」数值超出有效范围` }
      nextValues[key] = num
    } else if (field.type === "select") {
      if (typeof val !== "string" || !field.options?.some((opt) => opt.value === val)) {
        return { ok: false, error: `字段「${label}」包含不支持的选项值` }
      }
      nextValues[key] = val
    } else {
      if (typeof val !== "string") return { ok: false, error: `字段「${label}」需要字符串` }
      if (key === "wallpaper_url") {
        if (!isSafeWallpaperUrl(val)) {
          return { ok: false, error: "壁纸 URL 不合法，仅允许 https:// 或站内相对路径" }
        }
        nextValues[key] = val.trim()
      } else if (key === "custom_css" && isUnsafeCustomCss(val)) {
        return { ok: false, error: "自定义 CSS 超出 16 KiB 上限或包含禁用规则" }
      } else {
        nextValues[key] = val
      }
    }
    appliedCount++
  }

  if (appliedCount === 0) {
    return { ok: false, error: "未在导入文件中找到任何匹配的主题外观字段" }
  }
  return { ok: true, values: nextValues, appliedCount, ignoredKeys, fullReset: wrapped }
}
