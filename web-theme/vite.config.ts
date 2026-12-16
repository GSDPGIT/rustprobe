import preact from "@preact/preset-vite"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import { palette } from "../web-shared/palette.ts"
import { dashboard } from "../web-shared/dashboard.ts"

const { config, flags } = dashboard(import.meta.dirname)

export default defineConfig({
  ...config,
  plugins: [palette(false), preact({ reactAliasesEnabled: false }), tailwindcss(), flags],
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
})
