import { createReadStream, existsSync, readdirSync, readFileSync } from "node:fs"
import { join, resolve } from "node:path"
import preact from "@preact/preset-vite"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig, type Plugin } from "vite"

function emitFlagAssets(): Plugin {
  const dir = resolve(import.meta.dirname, "node_modules/country-flag-icons/3x2")
  return {
    name: "rustprobe-flag-assets",
    configureServer(srv) {
      srv.middlewares.use("/assets/flags/", (req, res, next) => {
        const name = (req.url ?? "").split("?")[0].replace(/^\/+/, "")
        const target = /^[\w-]+\.svg$/.test(name) ? join(dir, name) : ""
        if (!target || !existsSync(target)) return next()
        res.setHeader("Content-Type", "image/svg+xml")
        res.setHeader("Cache-Control", "public, max-age=86400")
        createReadStream(target).pipe(res)
      })
    },
    generateBundle() {
      if (!existsSync(dir)) return
      for (const entry of readdirSync(dir)) {
        if (entry.endsWith(".svg")) {
          this.emitFile({ type: "asset", fileName: `assets/flags/${entry}`, source: readFileSync(join(dir, entry)) })
        }
      }
    },
  }
}

export default defineConfig({
  plugins: [preact({ reactAliasesEnabled: false }), tailwindcss(), emitFlagAssets()],
  resolve: { alias: { "@": `${import.meta.dirname}/src` } },
  build: {
    target: "es2022",
    cssTarget: ["chrome114", "safari16.4", "firefox115"],
    modulePreload: { polyfill: false },
    chunkSizeWarningLimit: 500,
    assetsInlineLimit: (p) => (/[\\/]country-flag-icons[\\/]/.test(p) ? false : undefined),
  },
  server: {
    proxy: {
      "/api": { target: process.env.RUSTPROBE_HUB ?? "http://127.0.0.1:28080", changeOrigin: true, ws: true },
    },
  },
})
