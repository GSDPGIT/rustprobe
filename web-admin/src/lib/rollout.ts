import type { SignedOpsEnvelope } from "./ed25519.ts"
import { behind } from "./fleetHelpers.ts"
import { api } from "./http.ts"
import type { Node, OpsExecResponse } from "./types.ts"

export interface UpgradeJob {
  id: number
  target: string
  exp: number
  env: SignedOpsEnvelope
}

export interface UpgradeStatus {
  status: "queued" | "running" | "ok" | "error"
  message: string
}

function version(raw: string) {
  const tag = raw.trim().replace(/^v/, "")
  return /^\d+\.\d+\.\d+$/.test(tag) ? tag : ""
}

async function snapshot() {
  const { nodes } = await api<{ nodes: Node[] }>("/nodes", { signal: AbortSignal.timeout(10_000) })
  return new Map(nodes.map(node => [node.id, node]))
}

// A successful command response may come from the process about to exit.
// Only advance the next pair after the entire current pair has reported health.
export async function runRollout(
  jobs: UpgradeJob[],
  report: (id: number, state: UpgradeStatus) => void,
  pause = () => new Promise<void>(resolve => setTimeout(resolve, 2500)),
) {
  const pending = new Set(jobs.map(job => job.id))
  let confirmed = 0
  const finish = (id: number, ok: boolean, message: string) => {
    pending.delete(id)
    if (ok) confirmed++
    report(id, { status: ok ? "ok" : "error", message })
  }

  try {
    for (let start = 0; start < jobs.length; start += 2) {
      const batch = jobs.slice(start, start + 2)
      const before = await snapshot()
      const waiting = new Map<number, (node: Node) => boolean>()
      await Promise.all(batch.map(async ({ id, env, exp, target }) => {
        const base = before.get(id)
        const initial = version(base?.agent_version ?? "")
        const wanted = version(target ?? "")
        if (!base?.online || !base.last_seen || !initial || (target?.trim() && !wanted)) {
          return finish(id, false, "缺少有效的在线版本或心跳，已暂停")
        }
        if (!Number.isSafeInteger(exp) || exp <= Date.now() / 1000) {
          return finish(id, false, "签名已过期，请重新确认节点状态")
        }
        report(id, { status: "running", message: "校验签名并下载中…" })
        try {
          const result = await api<OpsExecResponse>(`/nodes/${id}/ops`, {
            method: "POST", body: JSON.stringify(env), signal: AbortSignal.timeout(120_000),
          })
          if (!result.ok || result.status === "unknown") {
            return finish(id, false, result.error || "未确认执行结果，请保留原签名核查")
          }
          report(id, { status: "running", message: "已收到回执，等待版本及心跳确认…" })
          const seen = base.last_seen
          waiting.set(id, node => {
            const current = version(node.agent_version)
            return node.online && !!node.metrics && (node.last_seen ?? 0) > seen && !!current &&
              (wanted ? current === wanted : behind(initial, current))
          })
        } catch (error) {
          finish(id, false, (error as Error).message)
        }
      }))
      for (let attempt = 0; waiting.size && attempt < 24; attempt++) {
        await pause()
        const latest = await snapshot()
        for (const [id, healthy] of waiting) {
          const node = latest.get(id)
          if (node && healthy(node)) {
            waiting.delete(id)
            finish(id, true, `已确认 ${node.agent_version} 在线`)
          }
        }
      }
      for (const id of waiting.keys()) finish(id, false, "尚未确认新版本回连，请核查节点后再继续")
      if (confirmed !== start + batch.length) break
    }
    for (const id of pending) finish(id, false, "上一批尚未全部确认，此节点未执行")
  } catch (error) {
    for (const id of pending) finish(id, false, (error as Error).message)
  }
  return confirmed
}
