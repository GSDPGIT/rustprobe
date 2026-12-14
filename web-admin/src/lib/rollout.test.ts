import assert from "node:assert/strict"
import { runRollout, type UpgradeJob } from "./rollout.ts"

const jobs: UpgradeJob[] = [1, 2, 3].map(id => ({
  id, target: "v5.9.1", exp: 4_000_000_000,
  env: { payload_b64: "fixture", sig_b64: "fixture", pubkey_b64: "fixture" },
}))
const fetchBefore = globalThis.fetch
try {
  for (const mode of ["healthy", "rejected", "stale", "offline", "wrong-version", "expired"]) {
    let polls = 0
    const posts: number[] = []
    const states = new Map<number, string>()
    globalThis.fetch = async (input, init) => {
      if (init?.method === "POST") {
        const id = Number(String(input).split("/")[3])
        posts.push(id)
        return Response.json({ ok: mode !== "rejected" || id !== 2 })
      }
      assert.equal(input, "/api/nodes")
      polls++
      return Response.json({ nodes: jobs.map(({ id }) => ({
        id, online: mode !== "offline" || polls === 1,
        last_seen: mode === "stale" ? 100 : 100 + polls,
        metrics: { cpu: 1 },
        agent_version: mode !== "wrong-version" && polls > 1 ? "5.9.1" : "5.9.0",
      })) })
    }
    const submitted = mode === "expired" ? jobs.map(job => ({ ...job, exp: 1 })) : jobs
    const ok = await runRollout(submitted, (id, state) => states.set(id, state.status), async () => {})
    assert.equal(posts.includes(3), mode === "healthy", mode)
    assert.equal(ok, mode === "healthy" ? 3 : mode === "rejected" ? 1 : 0, mode)
    assert.equal(states.get(3), mode === "healthy" ? "ok" : "error", mode)
    if (mode === "expired") assert.equal(posts.length, 0)
  }
} finally {
  globalThis.fetch = fetchBefore
}
