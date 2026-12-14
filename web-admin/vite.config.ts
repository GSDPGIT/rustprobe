import { defineConfig } from "vite"
import react from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"

const hub = process.env.RUSTPROBE_HUB || "http://127.0.0.1:28080"

export default defineConfig({
  // Served under /admin/ so its hashed assets cannot collide with a theme's.
  base: "/admin/",
  plugins: [react(), tailwindcss()],
  // import.meta.dirname rather than new URL(...).pathname: the latter is
  // URL-encoded, so a checkout under a path containing a space or a non-ASCII
  // name resolves to %20 and the alias silently points nowhere.
  resolve: { alias: { "@": import.meta.dirname + "/src" } },
  build: {
    chunkSizeWarningLimit: 900,
    // Keep every country flag SVG as its own on-demand asset instead of base64-inlining
    // 260+ flags (< 4 KiB each) into the main JavaScript bundle on Windows and POSIX.
    assetsInlineLimit: (file) => (/[\\/]country-flag-icons[\\/]/.test(file) ? false : undefined),
  },
  server: {
    proxy: {
      "/api": { target: hub, ws: true },
      // The settings page previews the theme's icon, which only the hub serves.
      "/favicon.svg": hub,
    },
  },
})
