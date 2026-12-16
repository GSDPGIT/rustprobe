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
            // Shared forms and icons also serve non-fleet pages. Keep their
            // dependencies independent of the lazy fleet edit/install dialogs.
            { name: "editor-ui", minShareCount: 2, priority: 1 },
            { name: "node-actions", test: /\/(AgentSetup|OpsModal|FleetDialogs|BatchActions|NodeAdvancedTab)\.tsx$/ },
          ],
        },
      },
    },
  },
})
