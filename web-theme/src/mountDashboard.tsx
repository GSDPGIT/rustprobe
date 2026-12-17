import { render as mount } from "preact"
import { App } from "@/PublicDashboard"
import "@/dashboard.css"

const rootEl = document.getElementById("root")
if (rootEl) mount(<App />, rootEl)

try {
  const secureOrigin = location.protocol === "https:" || location.hostname === "localhost" || location.hostname === "127.0.0.1"
  if ("serviceWorker" in navigator && location.origin !== "null" && secureOrigin) {
    addEventListener("load", () => {
      try { navigator.serviceWorker.register("/sw.js").catch(() => undefined) } catch { /* ignore */ }
    })
  }
} catch { /* ignore */ }
