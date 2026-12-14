/// <reference types="node" />
import assert from "node:assert/strict"
import { ApiError, listPathProbeNodes, runPathProbe, type PathProbeMeasurement, type PathProbeNode } from "./controlClient.ts"
import { addPathNode, executePathProbePlan, formatProbeRtt, formatProbeSpeed, measurementError, movePathNode, pathProbePlan } from "./path-probes.ts"

const nodes: PathProbeNode[] = [
  { id: 1, name: "上海", alias: "sh", targets: [{ id: "google", download: false }] },
  { id: 2, name: "香港", alias: "hk", targets: [{ id: "google", download: false }, { id: "cloudflare", download: true }] },
  { id: 3, name: "日本", alias: "jp", targets: [{ id: "cloudflare", download: true }] },
  { id: 4, name: "美国", alias: "us", targets: [{ id: "google", download: false }] },
]

assert.deepEqual(addPathNode([1, 2], 2), [1, 2])
assert.deepEqual(addPathNode([1, 2, 3], 4), [1, 2, 3, 4])
assert.deepEqual(addPathNode([1, 2, 3, 4], 5), [1, 2, 3, 4])
assert.deepEqual(movePathNode([1, 2, 3, 4], 3, -1), [1, 2, 4, 3])
assert.deepEqual(movePathNode([1, 2], 0, -1), [1, 2])
assert.equal(pathProbePlan([nodes[0], nodes[0]], "google", "compare").length, 0)
assert.deepEqual(pathProbePlan(nodes.slice(0, 1), "google", "latency")[0].request.nodes, [1])

const compare = pathProbePlan(nodes, "google", "compare")
assert.deepEqual(compare.map((step) => step.request.nodes), [[1, 2], [1, 2, 3], [1, 2, 3, 4]])
assert.deepEqual(compare.map((step) => step.unsupported), [undefined, "日本 未配置此目标", undefined])
assert.match(pathProbePlan(nodes, "google", "download")[0].unsupported ?? "", /仅支持延迟/)
const downloadRequest = pathProbePlan(nodes.slice(0, 2), "cloudflare", "download")[0].request
assert.deepEqual(downloadRequest, { nodes: [1, 2], target: "cloudflare", mode: "download" })

const download: PathProbeMeasurement = { end_to_end_us: null, exit_rtt_us: null, bytes: 2_097_152, elapsed_us: 500_000, error: null }
const latency: PathProbeMeasurement = { end_to_end_us: 21_250, exit_rtt_us: 6_500, bytes: null, elapsed_us: null, error: null }
assert.equal(formatProbeRtt(latency.end_to_end_us), "21.25 ms")
assert.equal(formatProbeRtt(latency.exit_rtt_us), "6.50 ms")
assert.equal(formatProbeRtt(null), "—")
assert.equal(formatProbeSpeed(download), "33.55 Mbps")
assert.equal(formatProbeSpeed({ ...download, elapsed_us: 0 }), "—")
assert.equal(formatProbeSpeed({ ...download, error: "incomplete" }), "—")
assert.match(measurementError("peer_auth") ?? "", /身份校验失败/)
assert.match(measurementError("exit_failed") ?? "", /出口阶段/)

const originalFetch = globalThis.fetch
const signal = new AbortController().signal
try {
  globalThis.fetch = async (input, init) => {
    assert.equal(String(input), "/api/path-probes")
    assert.equal(init?.signal, signal)
    if (init.method === "POST") {
      assert.deepEqual(JSON.parse(String(init.body)), downloadRequest)
      assert.equal(new Headers(init.headers).get("content-type"), "application/json")
      return Response.json(download)
    }
    return Response.json({ nodes })
  }
  assert.deepEqual(await listPathProbeNodes(signal), nodes)
  assert.deepEqual(await runPathProbe(downloadRequest, signal), download)
} finally {
  globalThis.fetch = originalFetch
}

const startTimes: number[] = []
const started: number[][] = []
const progress: string[] = []
await executePathProbePlan(compare, async (request) => {
  started.push(request.nodes)
  startTimes.push(performance.now())
  return latency
}, signal, (index, outcome) => progress.push(`${index}:${outcome.kind}`))
assert.deepEqual(started, [[1, 2], [1, 2, 3, 4]])
assert.ok(startTimes[1] - startTimes[0] >= 2_000, "starts must be outside the shared admission window")
assert.deepEqual(progress, ["0:running", "0:result", "2:running", "2:result"])

let attempts = 0
const stopped: string[] = []
await executePathProbePlan(compare, async () => {
  attempts++
  throw new ApiError(429, "limited")
}, signal, (index, outcome) => stopped.push(`${index}:${outcome.kind}`))
assert.equal(attempts, 1)
assert.deepEqual(stopped, ["0:running", "0:failed", "2:stopped"])

const aborted = new AbortController()
aborted.abort()
await executePathProbePlan(compare, async () => assert.fail("aborted run must not make a request"), aborted.signal, () => {
  assert.fail("aborted run must not emit progress")
})

console.log("ordered path probe plans, cooldown, failures, measurements and API checks passed")
