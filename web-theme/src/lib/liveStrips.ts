import { fetchFocusProbes, fetchPublicPushChecks, REQUEST_TIMEOUT_MS, type FocusProbesMap, type PublicPushCheck, type StripRead } from "./fleetClient"
import { poll } from "./lifetime"

const period = 60_000
export type Feed<T> = { rows: T, failed: boolean, receivedAt?: number, partial?: number }
type Update<T> = StripRead<T> | "resume" | "tick"

// Do not flag ordinary background polls as failures. On returning from a
// long absence, hide the old current value until that feed responds.
function updateFeed<T extends object>(previous: Feed<T>, event: Update<T>, empty: T,
  mark: (items: T, state: "waiting" | "failed") => T, now: number): Feed<T> {
  if (event === "denied") return { rows: empty, failed: true }
  if (event === "resume" || event === "tick") {
    if (previous.receivedAt === undefined || previous.failed) return previous
    const age = now - previous.receivedAt
    const limit = event === "resume" ? period : period + REQUEST_TIMEOUT_MS
    if (age >= 0 && age < limit) return previous
    return { failed: false, rows: mark(previous.rows, "waiting") }
  }
  if (event !== null) return { rows: event, failed: false, receivedAt: now }
  return previous.failed ? previous : { failed: true, rows: mark(previous.rows, "failed") }
}

export function updateChecks(previous: Feed<PublicPushCheck[]>, event: Update<PublicPushCheck[]>, now = Date.now()) {
  const next = updateFeed(previous, event, [], (items, refreshState) =>
    items.map(row => row.refreshState === "failed" ? row : { ...row, refreshState, fail_rate_1h: null }), now)
  if (next === previous || next.failed) return next
  const partial = next.rows.reduce((n, row) => n + Number(row.refreshState === "failed"), 0)
  return partial ? { ...next, partial } : next
}

export function updateProbes(previous: Feed<FocusProbesMap>, event: Update<FocusProbesMap>, now = Date.now()) {
  const next = updateFeed(previous, event, {}, (rows, refreshState) => {
    const cached: FocusProbesMap = {}
    for (const [id, items] of Object.entries(rows)) {
      cached[id] = items.map(row => row.refreshState === "failed" ? row : { ...row, refreshState })
    }
    return cached
  }, now)
  if (next === previous || next.failed) return next
  let partial = 0
  for (const items of Object.values(next.rows)) {
    if (items.some(row => row.refreshState === "failed")) partial++
  }
  return partial ? { ...next, partial } : next
}

export function stripNotice(checks: boolean, probes: boolean, en: boolean, ja: boolean, partial = 0, links = 0) {
  const messages = [feedWarning(checks, probes, en, ja)]
  if (links && !checks) messages.push(en ? `Readings unavailable for ${links} ${links === 1 ? "link" : "links"}.`
    : ja ? `${links} 件のリンクの測定値を取得できません。` : `${links} 条链路的采样数据无法读取。`)
  if (partial && !probes) messages.push(en ? `Some probe readings are unavailable on ${partial} ${partial === 1 ? "node" : "nodes"}.`
    : ja ? `${partial} 台のノードで一部のプローブ値を取得できません。`
    : `${partial} 个节点的部分探测数据无法读取。`)
  return messages.filter(Boolean).join(" ")
}

function feedWarning(checks: boolean, probes: boolean, en: boolean, ja: boolean) {
  if (!checks && !probes) return ""
  const both = checks && probes
  if (en) return `${both ? "Link and probe updates" : checks ? "Link updates" : "Probe updates"} failed. Affected charts show the last successful refresh.`
  if (ja) return `${both ? "リンクとプローブ" : checks ? "リンク" : "プローブ"}の更新に失敗しました。対象の棒グラフは前回取得したデータです。`
  return `${both ? "链路与探测数据" : checks ? "链路数据" : "探测数据"}更新失败，相关柱状图仅显示上次成功读取的记录。`
}

export function startStripPoll(
  limit: number, onProbes: (rows: StripRead<FocusProbesMap>) => void,
  onChecks: (rows: StripRead<PublicPushCheck[]>) => void, onStart?: (background: boolean) => void,
) {
  let generation = 0
  return poll(period, background => {
    onStart?.(background)
    const ticket = ++generation, start = Date.now()
    const publish = <T>(write: (rows: StripRead<T>) => void) => (rows: StripRead<T>) => {
      if (ticket !== generation) return
      // A laptop wake can deliver an old reply before the interval callback.
      const elapsed = Date.now() - start
      write(rows === "denied" || (elapsed >= 0 && elapsed < period) ? rows : null)
    }
    void fetchFocusProbes(limit).then(publish(onProbes))
    void fetchPublicPushChecks().then(publish(onChecks))
  }, () => { generation++ })
}
