import { fetchFocusProbes, fetchPublicPushChecks, type FocusProbesMap, type PublicPushCheck, type StripRead } from "./fleetClient"
import { poll } from "./lifetime"

export type Feed<T> = { rows: T, failed: boolean }

// Keep the last timeline and selected link available during an outage.
// A successful empty response is authoritative, even after a failed poll.
export function updateChecks(previous: Feed<PublicPushCheck[]>, rows: StripRead<PublicPushCheck[]>) {
  if (rows === "denied") return { rows: [], failed: true }
  if (rows !== null) return { rows, failed: false }
  if (previous.failed) return previous
  return { failed: true, rows: previous.rows.map(row => ({ ...row, refreshFailed: true, fail_rate_1h: null })) }
}

export function updateProbes(previous: Feed<FocusProbesMap>, rows: StripRead<FocusProbesMap>) {
  if (rows === "denied") return { rows: {}, failed: true }
  if (rows !== null) return { rows, failed: false }
  if (previous.failed) return previous
  const cached: FocusProbesMap = {}
  for (const [id, items] of Object.entries(previous.rows)) {
    cached[id] = items.map(row => ({ ...row, refreshFailed: true }))
  }
  return { failed: true, rows: cached }
}

export function stripNotice(checks: boolean, probes: boolean, en: boolean, ja: boolean) {
  if (!checks && !probes) return ""
  const both = checks && probes
  if (en) return `${both ? "Link and probe updates" : checks ? "Link updates" : "Probe updates"} failed. Any displayed bars are from the last successful refresh.`
  if (ja) return `${both ? "リンクとプローブ" : checks ? "リンク" : "プローブ"}の更新に失敗しました。表示中の棒グラフは前回取得したデータです。`
  return `${both ? "链路与探测数据" : checks ? "链路数据" : "探测数据"}更新失败，相关柱状图仅显示上次成功读取的记录。`
}

export function startStripPoll(limit: number, onProbes: (rows: StripRead<FocusProbesMap>) => void, onChecks: (rows: StripRead<PublicPushCheck[]>) => void) {
  let generation = 0
  return poll(60_000, () => {
    const ticket = ++generation
    void fetchFocusProbes(limit).then(rows => { if (ticket === generation) onProbes(rows) })
    void fetchPublicPushChecks().then(rows => { if (ticket === generation) onChecks(rows) })
  }, () => { generation++ })
}
