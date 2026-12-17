// Shared appearance safety boundary for both public theme rendering and admin saving/import.

export const MAX_CUSTOM_CSS_LEN = 16_384
export const MAX_WALLPAPER_URL_LEN = 1024

export const LEGACY_SKIN_MAP: Record<string, { layout: string; palette: string }> = {
  rustprobe: { layout: "bento", palette: "p1" },
  crystal: { layout: "glass", palette: "p1" },
  cyber: { layout: "terminal", palette: "p3" },
  terminal: { layout: "terminal", palette: "p1" },
  bento: { layout: "bento", palette: "p2" },
  obsidian: { layout: "bento", palette: "p4" },
  lumina: { layout: "komari", palette: "p1" },
}

// oxlint-disable-next-line no-control-regex
const UNSAFE_URL_CHARS = /[\s\x00-\x1f\x7f"'()\\@<>;]/

const STRIPPED_URL_FNS = new Set([
  "image-set", "-webkit-image-set", "src", "image", "cross-fade", "-webkit-cross-fade",
])

export function isValidWallpaperUrl(raw?: string | null): boolean {
  if (!raw) return false
  const u = raw.trim()
  if (!u || u.length > MAX_WALLPAPER_URL_LEN || UNSAFE_URL_CHARS.test(u)) return false
  if (u.startsWith("https://")) {
    try {
      const parsed = new URL(u)
      return parsed.protocol === "https:" && parsed.hostname.length > 0 && !parsed.username && !parsed.password
    } catch { return false }
  }
  return u.startsWith("/") && !u.startsWith("//")
}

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
  let cleaned = "", i = 0
  while (i < css.length) {
    if (css[i] === '"' || css[i] === "'") {
      const q = css[i++]
      cleaned += q
      while (i < css.length) {
        const ch = css[i++]
        cleaned += ch
        if (ch === "\\" && i < css.length) cleaned += css[i++]
        else if (ch === q || ch === "\n" || ch === "\r" || ch === "\f") break
      }
    } else if (css[i] !== "@") {
      cleaned += css[i++]
    } else {
      const start = i++
      let j = i
      while (j < css.length && /[ \t\r\n\f]/.test(css[j])) j++
      const nameEnd = readCssIdent(css, j)
      const ruleName = stripCssEscapes(css.slice(j, nameEnd)).toLowerCase()
      if (ruleName !== "import" && ruleName !== "charset" && ruleName !== "namespace") {
        cleaned += "@"
      } else {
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
    }
  }
  return cleaned
}

function sanitizeCssTokens(css: string): string {
  let result = "", cursor = 0
  while (cursor < css.length) {
    const start = cursor
    if (!/[a-zA-Z_\\-]/.test(css[start])) {
      result += css[cursor++]
    } else {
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
  }
  return result
}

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

/** Rejects custom CSS that exceeds limits, contains raw `<`/`\0`, or would be altered by lexical sanitization. */
export function hasUnsafeCustomCss(raw: string): boolean {
  if (typeof raw !== "string") return true
  if (raw.length > MAX_CUSTOM_CSS_LEN || raw.includes("<") || raw.includes("\0")) return true
  const withoutComments = raw.replace(/\/\*[\s\S]*?(?:\*\/|$)/g, "").trim()
  return sanitizeCustomCss(withoutComments) !== withoutComments
}
