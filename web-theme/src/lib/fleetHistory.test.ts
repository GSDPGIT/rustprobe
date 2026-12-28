import { expect, it, vi } from "vitest"
import { fetchNodeHistory, peekNodeHistory, type HistoryResponse } from "./fleetClient"

vi.mock("./demoPreviewNodes", () => ({ isDemoShowcaseHost: () => false }))

const history = (latency: number): HistoryResponse => ({
  metrics: [], ping: [{ ts: 60, task_id: 1, latency }], probes: {},
})
type Reply = (value: unknown) => void

async function withHistory(check: (replies: Reply[]) => Promise<void>) {
  const replies: Reply[] = []
  vi.stubGlobal("fetch", () => new Promise<Response>((resolve, reject) => {
    replies.push(value => value instanceof Error ? reject(value) : resolve({ ok: true, json: async () => value } as Response))
  }))
  try {
    await check(replies)
  } finally {
    vi.unstubAllGlobals()
  }
}

it("keeps the refreshed history when the original request returns last", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(101, 24)
    const refresh = fetchNodeHistory(101, 24, "all", 480, true)
    replies[1](history(20))
    expect(await refresh).toEqual(history(20))
    replies[0](history(90))
    expect(await initial).toEqual(history(90))
    expect(peekNodeHistory(101, 24)).toEqual(history(20))
    expect(await fetchNodeHistory(101, 24)).toEqual(history(20))
    expect(replies).toHaveLength(2)
  }))

const metric = { ts: 60, cpu: 0, mem_used: 1, disk_used: 0, net_rx: 0, net_tx: 8 }

it("keeps healthy charts usable without caching a partial panorama as empty history", () =>
  withHistory(async replies => {
    const warm = fetchNodeHistory(107, 24)
    replies[0](history(90))
    await warm
    const partial = fetchNodeHistory(107, 24, "all", 480, true)
    replies[1]({ ...history(15), metrics: [null] })
    expect(await partial).toMatchObject({ unavailable: "metrics", metrics: [], ping: history(15).ping })
    expect(peekNodeHistory(107, 24)).toBeNull()
    const retry = fetchNodeHistory(107, 24)
    replies[2]({ metrics: [metric], ping: "failed" })
    expect(await retry).toMatchObject({ unavailable: "ping", metrics: [metric], ping: [] })
    const recovered = fetchNodeHistory(107, 24)
    replies[3]({ ...history(0), metrics: [metric], unavailable: "metrics" })
    expect(await recovered).toEqual({ ...history(0), metrics: [metric] })
    expect(peekNodeHistory(107, 24)).toEqual(await recovered)
  }))

it("rejects malformed selected histories and unbounded timestamps before plotting", () =>
  withHistory(async replies => {
    for (const value of [null, {}, { ping: [null] }, { ping: [{ts:60,task_id:1}] },
      { ping: [{ ts:60,task_id:1,latency:-1 }] }, { ping: [{ ts:1e30,task_id:1,latency:0 }] },
      { ping: [{ ts:60,task_id:1.5,latency:0 }] }]) {
      const reading = fetchNodeHistory(108, 1, "ping")
      replies.at(-1)!(value)
      await expect(reading).rejects.toThrow(/探测/)
      expect(peekNodeHistory(108, 1, "ping")).toBeNull()
    }
    for (const patch of [{ ts: 1e30 }, { net_tx: Infinity }, { cpu: "9" }, { mem_used: null }, { disk_read: [] }]) {
      const reading = fetchNodeHistory(108, 1, "metrics")
      replies.at(-1)!({ metrics: [{...metric,...patch}] })
      await expect(reading).rejects.toThrow(/资源/)
    }
  }))

it("orders the resource timeline without mutating it and rejects conflicting timestamps", () =>
  withHistory(async replies => {
    const rows = [{...metric,ts:120},metric]
    const reading = fetchNodeHistory(109, 1, "metrics")
    replies[0]({metrics:rows})
    expect((await reading).metrics).toEqual([metric,rows[0]])
    expect(rows[0].ts).toBe(120)
    const conflict = fetchNodeHistory(109, 2, "metrics")
    replies[1]({metrics:[metric,{ ...metric, cpu:2 }]})
    await expect(conflict).rejects.toThrow(/资源/)
  }))

it("discards unusable probe annotations without losing a valid reply or an explicit timeout", () =>
  withHistory(async replies => {
    const reading = fetchNodeHistory(110, 1, "ping")
    const point = {ts: 60, task_id: 1, latency: 0, loss: 100}
    const failed = {ts:120,task_id:1,latency:null,loss:100}
    const ok = {kind:"http",chain:"A → B",interval:60}
    replies[0]({ping:[{...point,band:[5,1]},failed], probes:{1:[],2:"B"},
      probe_meta:{1:{...ok,chain:{}},2:ok},loss:{1:50,2:150}})
    expect(await reading).toMatchObject({ping:[point,failed], loss:{1:50}, probes:{2:"B"}, probe_meta:{2:ok}})
    expect((await reading).ping[0].band).toBeUndefined()
    expect((await reading).probe_meta?.[1]).toBeUndefined()
    expect((await reading).probes[1]).toBeUndefined()
    expect((await reading).loss?.[2]).toBeUndefined()
  }))

it("keeps legacy timeouts consistent with loss bars and rejects contradictory partial timeouts", () =>
  withHistory(async replies => {
    const failed = {ts: 60, task_id:1, latency:null}
    const ok = {...failed, ts:120, latency:0}
    const read = fetchNodeHistory(115, 6, "ping")
    replies[0]({ping:[failed,ok,{...failed,ts:180,band:[0,3]}]})
    expect((await read).ping).toEqual([{...failed,loss:100},ok,{...failed,ts:180,loss:100}])
    expect(failed).not.toHaveProperty("loss")
    const partial = fetchNodeHistory(115, 1, "ping")
    replies[1]({ping:[{...failed,loss:5}, {...ok,task_id:2}]})
    expect(await partial).toMatchObject({unavailableProbes:[1],ping:[{...ok,task_id:2}]})
  }))

it("does not expose a superseded result while a forced refresh is pending", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(102, 24)
    const refresh = fetchNodeHistory(102, 24, "all", 480, true)
    replies[0](history(90))
    await initial
    expect(peekNodeHistory(102, 24)).toBe(null)
    const follower = fetchNodeHistory(102, 24)
    expect(replies).toHaveLength(2)
    replies[1](history(20))
    expect(await follower).toEqual(await refresh)
  }))

it("allows probes to share times but never merges conflicting rows for the same probe", () =>
  withHistory(async replies => {
    const a = { ts: 60, task_id: 1, latency: 10 }
    const b = { ...a, task_id: 2 }
    const ping = [a, b, { ...a, ts: 120 }]
    const current = fetchNodeHistory(111, 1, "ping")
    replies[0]({ping})
    expect((await current).ping).toBe(ping)
    const retry = fetchNodeHistory(111, 1, "ping", 480, true)
    replies[1]({ping:[...ping, {...a, latency:null, loss:100}]})
    expect(await retry).toMatchObject({ ping: [b], unavailableProbes: [1] })
    expect(peekNodeHistory(111, 1, "ping")).toBeNull()
    const alone = fetchNodeHistory(111, 2, "ping")
    replies[2]({ping:[a, {...a,latency:12}]})
    await expect(alone).rejects.toThrow(/探测/)
    const inconsistent = fetchNodeHistory(111, 6, "ping")
    replies[3]({ping:[{ ...a, latency:null, loss:0 }]})
    await expect(inconsistent).rejects.toThrow(/探测/)
  }))

it("keeps complete sibling probes and discards all buckets of a damaged lane, including later ones", () =>
  withHistory(async replies => {
    const a = { ts: 60, task_id: 1, latency: 22 }
    const b = { ...a, task_id: 2, latency: 0 }
    const c = { ...a, task_id: 3, latency: null, loss: 100 }
    const d = { ...a, task_id: 4, latency: null, loss: 100 }
    const rows = [a, b, c, d, {...a, ts: 120, latency: -1}, {...a, ts:180}, {...c, ts:NaN}]
    const original = structuredClone(rows)
    const read = fetchNodeHistory(113, 6)
    replies[0]({ metrics: [metric], ping: rows, probes: {1:"bad",2:"ok",3:"broken",4:"down"},
      loss:{1:0,2:0,3:100,4:100} })
    const result = await read
    expect(result).toMatchObject({metrics:[metric],ping:[b,d],unavailableProbes:[1,3]})
    expect(result.unavailable).toBeUndefined()
    expect(result.probes[3]).toBe("broken")
    expect(result.loss).toEqual({2:0,4:100})
    expect(rows).toEqual(original)
    expect(peekNodeHistory(113, 6)).toBeNull()
    const retry = fetchNodeHistory(113, 6)
    expect(replies).toHaveLength(2)
    replies[1]({metrics:[metric],ping:[a,b,c,d],unavailableProbes:[1]})
    expect((await retry).unavailableProbes).toBeUndefined()
    expect(peekNodeHistory(113, 6)?.ping).toHaveLength(4)
  }))

it("never guesses a damaged probe's owner and never conceals a simultaneous resource failure", () =>
  withHistory(async replies => {
    const ok = history(0).ping[0]
    const bad = {...ok, task_id:2, loss:150}
    const partial = fetchNodeHistory(114, 1)
    replies[0]({metrics:[null],ping:[bad,ok]})
    expect(await partial).toMatchObject({unavailable:"metrics", unavailableProbes:[2], ping:[ok]})
    const unassigned = fetchNodeHistory(114, 1)
    replies[1]({metrics:[metric],ping:[bad,ok,null]})
    expect(await unassigned).toMatchObject({unavailable:"ping",ping:[]})
    expect((await unassigned).unavailableProbes).toBeUndefined()
    const allBad = fetchNodeHistory(114, 1)
    replies[2]({metrics:[metric],ping:[bad]})
    expect(await allBad).toMatchObject({unavailable:"ping",ping:[]})
  }))

it("does not let a late partial response evict a newer healthy refresh", () =>
  withHistory(async replies => {
    const older = fetchNodeHistory(112, 6)
    const newer = fetchNodeHistory(112, 6, "all", 480, true)
    replies[1](history(7))
    await newer
    replies[0]({metrics:[metric]})
    expect((await older).unavailable).toBe("ping")
    expect(peekNodeHistory(112, 6)).toEqual(history(7))
  }))

it("keeps a pending refresh shared after the older request fails", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(103, 24)
    const refresh = fetchNodeHistory(103, 24, "all", 480, true)
    replies[0](new Error("offline"))
    expect(await initial.catch(error => error.status)).toBe(0)
    const follower = fetchNodeHistory(103, 24)
    expect(replies).toHaveLength(2)
    replies[1](history(20))
    expect(await follower).toEqual(await refresh)
  }))

it("shares an in-flight refresh even if the hover had a usable cached history", () =>
  withHistory(async replies => {
    const initial = fetchNodeHistory(105, 24, "ping")
    replies[0](history(80))
    await initial
    expect(peekNodeHistory(105, 24, "ping")).toEqual(history(80))
    const refresh = fetchNodeHistory(105, 24, "ping", 480, true)
    const peek = peekNodeHistory(105, 24, "ping")
    const follower = fetchNodeHistory(105, 24, "ping")
    replies[1](history(10))
    await refresh
    expect(await follower).toEqual(history(10))
    expect(peek).toBeNull()
    expect(replies).toHaveLength(2)
  }))

it("does not revive expired histories when the wall clock goes backwards", () =>
  withHistory(async replies => {
    const clock = vi.spyOn(Date, "now").mockReturnValue(100_000)
    try {
      const a = fetchNodeHistory(106, 1)
      const b = fetchNodeHistory(106, 6)
      replies[0](history(8))
      replies[1](history(9))
      await Promise.all([a, b])
      clock.mockReturnValue(189_999)
      expect(peekNodeHistory(106, 1)).toEqual(history(8))
      clock.mockReturnValue(190_000)
      expect(peekNodeHistory(106, 1)).toBeNull()
      clock.mockReturnValue(90_000)
      expect(peekNodeHistory(106, 6)).toBeNull()
      clock.mockReturnValue(110_000)
      expect(peekNodeHistory(106, 1)).toBeNull()
      expect(peekNodeHistory(106, 6)).toBeNull()
    } finally {
      clock.mockRestore()
    }
  }))

it("retains the last good cache if the latest refresh fails and an older refresh succeeds late", () =>
  withHistory(async replies => {
    const cached = fetchNodeHistory(104, 24)
    replies[0](history(10))
    await cached
    const older = fetchNodeHistory(104, 24, "all", 480, true)
    const newer = fetchNodeHistory(104, 24, "all", 480, true)
    replies[2](new Error("offline"))
    expect(await newer.catch(error => error.status)).toBe(0)
    replies[1](history(90))
    await older
    expect(peekNodeHistory(104, 24)).toEqual(history(10))
  }))
