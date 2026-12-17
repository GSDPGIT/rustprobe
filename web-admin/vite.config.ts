import reactPlugin from "@vitejs/plugin-react"
import tailwindPlugin from "@tailwindcss/vite"
import { defineConfig as buildConfig } from "vite"
import { dashboard } from "../web-shared/dashboard.ts"

const preferred = "CN HK TW MO JP SG KR US DE GB NL FR CA AU RU".split(" ")
const configure = dashboard(import.meta.dirname, preferred)

// Keep tiny shared glyphs from fragmenting every deferred panel.
const groups = [
  { name: "console", tags: ["$initial" as const], priority: 2 },
  // Shared forms and icons also serve non-fleet pages. Keep their
  // dependencies independent of the lazy fleet edit/install dialogs.
  { name: "editor-ui", minShareCount: 2, priority: 1 },
  { name: "node-actions", test: /\/(AgentSetup|OpsModal|FleetDialogs|BatchActions|NodeAdvancedTab)\.tsx$/ },
]

export default buildConfig({
  ...configure(reactPlugin(), tailwindPlugin()),
  build: { rolldownOptions: { output: { codeSplitting: { groups } } }, chunkSizeWarningLimit: 900 },
})
