import react from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import { dashboard } from "../web-shared/dashboard.ts"

const { config, flags } = dashboard(import.meta.dirname, true)

export default defineConfig({
  ...config,
  plugins: [react(), tailwindcss(), flags],
  build: { chunkSizeWarningLimit: 900 },
})
