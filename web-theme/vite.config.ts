import preactPlugin from "@preact/preset-vite"
import tailwindPlugin from "@tailwindcss/vite"
import { defineConfig as viteConfig } from "vite"
import { dashboard } from "../web-shared/dashboard.ts"

const configure = dashboard(import.meta.dirname)
const client = { target: "es2022", cssTarget: ["chrome114", "safari16.4", "firefox115"] }
// Hover and detail share one deferred plot suite, independent of the status route.
const telemetry = /\/(HoverPanorama|TelemetryPlots|LatencyChart|ResourceCharts|plotKit|plotScales)\.tsx?$/

export default viteConfig(({ command }) => ({
  ...configure(command === "serve" && preactPlugin({ reactAliasesEnabled: false }), tailwindPlugin()),
  // Use Preact's native h calls in production; keep fast refresh during development.
  esbuild: command === "build" ? {
    jsx: "transform",
    jsxFactory: "createVNode",
    jsxFragment: "ViewFragment",
    jsxInject: 'import { h as createVNode, Fragment as ViewFragment } from "preact"',
  } : undefined,
  build: { ...client, chunkSizeWarningLimit: 500, modulePreload: { polyfill: false },
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks: id => telemetry.test(id) ? "telemetry" : undefined,
      },
    },
  },
}))
