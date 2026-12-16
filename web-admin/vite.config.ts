import react from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import { palette } from "../web-shared/palette.ts"
import { dashboard } from "../web-shared/dashboard.ts"

const { config, flags } = dashboard(import.meta.dirname, true)

export default defineConfig({
  ...config,
  plugins: [palette(true), react(), tailwindcss(), flags],
  build: {
    chunkSizeWarningLimit: 900,
    rolldownOptions: {
      output: {
        codeSplitting: {
          // Keep tiny shared glyphs from fragmenting every deferred panel.
          groups: [
            { name: "console", tags: ["$initial"], priority: 2 },
            // Fleet commands share release verification, forms and dialog controls.
            { name: "node-actions", test: /\/(AgentSetup|OpsModal|agentCommands)\.tsx?$/, priority: 1 },
            { name: "editor-ui", test: /\/(FieldKit|PagePrimitives)\.tsx$/, priority: 1 },
            { name: "panel-icons", test: /\/lucide-react\/dist\/esm\/icons\//, minShareCount: 2 },
          ],
        },
      },
    },
  },
})
