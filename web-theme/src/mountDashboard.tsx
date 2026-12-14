import { render } from "preact"
import { App } from "@/PublicDashboard"
import "@/dashboard.css"

render(<App />, document.getElementById("root")!)

try {
  if (
    "serviceWorker" in navigator &&
    location.origin !== "null" &&
    (location.protocol === "https:" || location.hostname === "localhost" || location.hostname === "127.0.0.1")
  ) {
    addEventListener("load", () => {
      try {
        navigator.serviceWorker.register("/sw.js").catch(() => {})
      } catch {}
    })
  }
} catch {}
