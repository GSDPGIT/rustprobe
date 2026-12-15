import preact from "@preact/preset-vite"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import { dashboard } from "../web-shared/dashboard.ts"

const { config, flags } = dashboard(import.meta.dirname)

export default defineConfig({
  ...config,
  plugins: [preact({ reactAliasesEnabled: false }), tailwindcss(), flags],
  build: {
    target: "es2022",
    cssTarget: ["chrome114", "safari16.4", "firefox115"],
    modulePreload: { polyfill: false },
    chunkSizeWarningLimit: 500,
  },
})
