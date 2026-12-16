import preact from "@preact/preset-vite"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import { palette } from "../web-shared/palette.ts"
import { dashboard } from "../web-shared/dashboard.ts"

const { config, flags } = dashboard(import.meta.dirname)

export default defineConfig(({ command }) => ({
  ...config,
  plugins: [palette(false), command === "serve" && preact({ reactAliasesEnabled: false }), tailwindcss(), flags],
  // Use Preact's native h calls in production; keep fast refresh during development.
  esbuild: command === "build" ? {
    jsx: "transform",
    jsxFactory: "createVNode",
    jsxFragment: "ViewFragment",
    jsxInject: 'import { h as createVNode, Fragment as ViewFragment } from "preact"',
  } : undefined,
  build: {
    target: "es2022",
    cssTarget: ["chrome114", "safari16.4", "firefox115"],
    modulePreload: { polyfill: false },
    // Hover already imports the plot suite. Ship its controls and scales
    // together, outside the dashboard entry and the status-only route.
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks(id) {
          if (/\/(HoverPanorama|TelemetryPlots|LatencyChart|ResourceCharts|plotKit|plotScales)\.tsx?$/.test(id)) {
            return "telemetry"
          }
        },
      },
    },
    chunkSizeWarningLimit: 500,
  },
}))
