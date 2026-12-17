// The two consoles use different Vite versions. Only depend on the small
// shared server/asset interfaces, not on either renderer or its plugins.
import { createHash } from "node:crypto"
import { readdirSync, readFileSync } from "node:fs"
import type { IncomingMessage, ServerResponse } from "node:http"
import nodePath from "node:path"
import { palette } from "./palette.ts"

type Middleware = (req: IncomingMessage, res: ServerResponse, next: () => void) => void
type Asset = { type: "asset"; fileName: string; source: Uint8Array }

export function dashboard(root: string, adminFlags?: readonly string[]) {
  const admin = adminFlags !== undefined
  const base = admin ? "/admin/" : "/"
  const fallback = "http://127.0.0.1:28080"
  const hub = process.env.RUSTPROBE_HUB ?? fallback
  const target = admin ? hub || fallback : hub
  const dir = nodePath.join(root, "node_modules/country-flag-icons/3x2")
  const files = new Map<string, Uint8Array>()
  const digest = admin ? createHash("sha256") : null
  const codes: string[] = []
  for (const name of readdirSync(dir).sort()) {
    if (!/^[\w-]+\.svg$/.test(name)) continue
    const data = readFileSync(nodePath.join(dir, name))
    files.set(name, data)
    if (digest) {
      digest.update(name).update(data)
      if (/^[A-Z]{2}\.svg$/.test(name)) codes.push(name.slice(0, 2))
    }
  }

  // Themes have a public URL contract. Admin assets use an immutable URL
  // and a compact ISO catalog instead of bundling hundreds of module paths.
  const path = digest ? `assets/flags-${digest.digest("hex").slice(0, 16)}/` : "assets/flags/"
  const flagHeaders = Object.entries({
    "Content-Type": "image/svg+xml",
    "Cache-Control": "public, max-age=86400",
  })
  const flags = {
    name: "rustprobe-flag-assets",
    configureServer(server: { middlewares: { use: (path: string, serve: Middleware) => void } }) {
      server.middlewares.use(base + path, (req, res, next) => {
        const file = files.get((req.url ?? "").split("?")[0].replace(/^\/+/, ""))
        if (!file) return next()
        for (const [key, value] of flagHeaders) res.setHeader(key, value)
        res.end(file)
      })
    },
    generateBundle(this: { emitFile: (asset: Asset) => string }) {
      for (const [name, source] of files) this.emitFile({ type: "asset", fileName: path + name, source })
    },
  }

  const proxy: Record<string, string | { target: string; ws: boolean; changeOrigin?: boolean }> = {
    "/api": { target, ws: true, changeOrigin: !admin },
  }
  if (admin) proxy["/favicon.svg"] = target
  // Keep the admin selector in display order without rebuilding it on every boot.
  const catalog = adminFlags && [...new Set([...adminFlags.filter(c => codes.includes(c)), ...codes])].join(" ")
  return <Renderer, Styles>(renderer: Renderer, styles: Styles) => ({
    plugins: [palette(admin), renderer, styles, flags],
    base,
    resolve: { alias: { "@": nodePath.join(root, "src") } },
    server: { proxy },
    define: admin ? { __FLAG_CATALOG__: JSON.stringify({ path: base + path, catalog }) } : {},
  })
}
