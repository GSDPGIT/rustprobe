import type { ZfsPool } from "./wsMerge"

type Tone = "ok" | "info" | "warn" | "danger"

// NUT and apcupsd send whole tokens, sometimes several in the same sample.
// NOBATT is not OB and loss of communication cannot confirm line power.
export function upsTone(status: string): Tone {
  const keys = new Set((status || "").toUpperCase().split(/\s+/))
  if (keys.has("LB") || keys.has("LOWBATT")) return "danger"
  if (keys.has("OB") || keys.has("ONBATT")) return "warn"
  if (["COMMLOST", "NOCOMM", "UNKNOWN", "OFF", "SHUTTING"].some(key => keys.has(key))) return "info"
  return keys.has("OL") || keys.has("ONLINE") ? "ok" : "info"
}

export function poolState(pool: ZfsPool): { tone: Tone; label: string } {
  const health = (pool.health || "").trim().toUpperCase() || "UNKNOWN"
  if ((pool.errors ?? 0) > 0) return { tone: "danger", label: `${health} · ERR ×${pool.errors}` }
  if (health === "UNKNOWN") return { tone: "info", label: health }
  return { tone: health === "ONLINE" ? "ok" : health === "DEGRADED" ? "warn" : "danger", label: health }
}
