import { strictEqual as eq, deepStrictEqual as deq, ok } from "node:assert"
import assert, { withFetch } from "./contractHarness.ts"
import { readFileSync } from "node:fs"
import * as client from "./controlClient.ts"
import { addMonths, bytes, clockSeconds, clockTime, cycleLabel, cycleMonths, estimateMonthlySpend, hubZoneName, rate, utcOffset, zoneOffset } from "./displayUnits.ts"
import { assignment, capacityPercent, diskListSummary, displayMounts, highestDiskUsage, withArrivals } from "./fleetHelpers.ts"
import { diskRate } from "./displayUnits.ts"
import { editNode, prepareNode, switchMeter } from "./nodeDraft.ts"
import { editProbe, prepareProbe, regionChoices } from "./probeDraft.ts"
import { encodeQr, qrSvgPath } from "./qr.ts"
import { NOTIFY_BASE_RULES, NOTIFY_RESOURCE_RULES, normalizeNotifyPatch, notificationSelection } from "./siteOptions.ts"
import { fromBase64Url, toBase64Url } from "./webauthn.ts"

const jsonRes = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } })

// Date, clock, timezone, rank & diff helpers
for (const [used, total] of [[undefined, 400], [0, 0], [42, 0], [-1, 50], [NaN, 500], [1, Infinity]] as const) {
  eq(capacityPercent(used, total), undefined)
}
eq(capacityPercent(0, 400), 0)
eq(capacityPercent(15, 40), 37.5)
eq(capacityPercent(500, 400), 100)
const noDiskSample = { disk_used: 0, disk_total: 0 }
const busyMount = { mount: "/busy", fs: "ext4", used: 97, total: 100 }
deq(displayMounts(undefined), { rows: [], partial: false })
deq(displayMounts(JSON.parse('"broken"')), { rows: [], partial: true })
deq(displayMounts([busyMount, JSON.parse('null'), JSON.parse('{"mount":{}}')]), { rows: [busyMount], partial: true })
eq(highestDiskUsage(noDiskSample), undefined)
eq(highestDiskUsage({ disk_used: 0, disk_total: 400 }), 0)
eq(highestDiskUsage({ ...noDiskSample, disks: [busyMount] }), 97)
eq(highestDiskUsage({ disk_used: 99, disk_total: 100, disks: [busyMount] }), 99)
eq(highestDiskUsage({ disk_used: 12, disk_total: 100, disks: [{ ...busyMount, used: NaN }, busyMount] }), 97)
eq(highestDiskUsage({ ...noDiskSample, disks: [{ ...busyMount, total: 0 }] }), undefined)
eq(diskRate(0), "0 B/s")
eq(diskRate(undefined), "—")
eq(diskRate(-100), "—")
eq(diskRate(NaN), "—")
eq(diskListSummary(2).note, "")
eq(diskListSummary(16, 16).note, "")
eq(diskListSummary(0).label, "磁盘总量")
ok(diskListSummary(16, 500).label.includes("16 / 500"))
ok(diskListSummary(16, 500).note.includes("使用率最高"))
for (const count of [undefined, 4, 16.5, Infinity, 2 ** 32]) {
  ok(diskListSummary(16, count).note.includes("可能未列出"))
}
for (const [d, m, want] of [
  ["2026-11-20", 1, "2026-12-20"], ["2026-12-31", 2, "2027-02-28"], ["2028-01-31", 1, "2028-02-29"],
  ["2026-03-10", 60, "2031-03-10"], ["2026-12-15", 12, "2027-12-15"], ["0026-11-20", 1, "0026-12-20"],
] as const) eq(addMonths(d, m), want)

eq(clockTime(8 * 3600 + 30 * 60 + 17), "08:30:17")
for (const [raw, sec] of [["08:30:17", 30617], ["23:59", 86340], ["", 0]] as const) eq(clockSeconds(raw), sec)
for (const [s, lbl] of [[5 * 3600 + 45 * 60, "UTC+05:45"], [-(3 * 3600 + 30 * 60), "UTC-03:30"], [0, "UTC+00:00"]] as const) eq(utcOffset(s), lbl)

for (let pass = 0; pass < 2; pass++) {
  eq(zoneOffset("Asia/Kathmandu"), "UTC+05:45")
  eq(zoneOffset("UTC"), "UTC+00:00")
  eq(zoneOffset("Nowhere/Gone"), undefined)
}

for (const [z, list, want] of [
  ["Asia/Calcutta", ["UTC", "Asia/Colombo", "Asia/Kolkata"], "Asia/Kolkata"],
  ["Asia/Shanghai", ["UTC", "Asia/Shanghai"], "Asia/Shanghai"],
  ["Europe/Amsterdam", ["UTC", "Europe/Brussels"], "Europe/Amsterdam"],
  ["", ["UTC"], ""],
] as const) eq(hubZoneName(z, [...list]), want)

for (const [arr, id, rank, want] of [
  [[10, 20, 30, 40], 40, 1, [40, 10, 20, 30]],
  [[10, 20, 30, 40], 40, 2, [10, 40, 20, 30]],
  [[10, 20, 30, 40], 10, 3, [20, 30, 10, 40]],
  [[10, 20, 30], 30, 0, [30, 10, 20]],
  [[10, 20, 30], 10, 999, [20, 30, 10]],
  [[10, 20, 30], 20, 2, null],
  [[10, 20, 30], 99, 1, null],
  [[10, 20, 30], 20, Number.NaN, null],
  [[], 10, 1, null],
] as const) deq(client.moveIdToRank([...arr], id, rank), want ? [...want] : null)

deq(client.changes({ public: true, price: 5 }, { price: 20 }), { price: 20 })
deq(client.changes({ total_rx: "100", month_tx: "2" }, { total_rx: "100", month_tx: "3" }), { month_tx: "3" })
deq(client.changes({ expires_at: "2030-01-01" as string | null }, { expires_at: null }), { expires_at: null })

// Provisioning site & loopback origin validation
eq(client.provisioningSite("https://rustprobe.example.com:8443/"), "https://rustprobe.example.com:8443")
for (const badSite of [
  "http://rustprobe.example.com", "https://127.0.0.1", "https://[::1]", "https://2130706433",
  "https://0x7f000001", "https://localhost", "https://user@rustprobe.example.com", "https://rustprobe.example.com/path",
]) eq(client.provisioningSite(badSite), "", badSite)

for (const [origin, expected] of [
  ["http://127.0.0.1:9911", true], ["http://localhost:9911", true], ["http://[::1]:9911", true], ["https://127.0.0.1", true],
  ["https://rustprobe.example.com", false], ["http://127.0.0.1.example.com", false], ["ftp://127.0.0.1", false], ["nonsense", false],
] as const) eq(client.loopbackOrigin(origin), expected, origin)

const securePanel = "https://rustprobe.example.com"
const secureHub = "https://hub.example.com"
const localPanel = "http://127.0.0.1:9911"
for (const [origin, site, clue] of [
  [securePanel, "", ""],
  [securePanel, secureHub, ""],
  [localPanel, secureHub, ""],
  [localPanel, "", "加 --site"],
  [localPanel, "http://127.0.0.1:28080", "不是 https 域名"],
  [securePanel, "https://198.51.100.1", "不是 https 域名"],
  ["http://198.51.100.1:28080", secureHub, "请通过 HTTPS 域名"],
]) {
  const msg = client.provisionRefusal(origin, site)
  ok(clue ? msg.includes(clue) : msg === "", `${origin} ${site}: ${msg}`)
}

// Version comparison & traffic/address formatting
const sampleFleet = [{ agent_version: "1.1.0" }, { agent_version: "1.0.9" }, { agent_version: "" }, { agent_version: "1.1.1" }]
deq(client.outdatedAgents(sampleFleet, "1.1.0"), [{ agent_version: "1.0.9" }])
deq(client.outdatedAgents(sampleFleet, ""), [])
deq(client.outdatedAgents([{ agent_version: "1.2" }], "1.2.0"), [])
deq(client.outdatedAgents([{ agent_version: "1.2.0-dev" }], "1.2.0"), [{ agent_version: "1.2.0-dev" }])
eq(client.behind("1.2.0", "1.10.0"), true)
eq(client.behind("1.3.0", "1.2.0"), false)
eq(client.behind("1.2.0", ""), false)

const baseCounters = { total_rx: "1.5", total_tx: "2", month_rx: "0.25", month_tx: "1" }
deq(client.trafficCorrection(baseCounters, { ...baseCounters, total_rx: "" }, client.GIB), {})
deq(client.trafficCorrection(baseCounters, { ...baseCounters, total_rx: "   " }, client.GIB), {})
deq(client.trafficCorrection(baseCounters, { ...baseCounters, total_rx: "0" }, client.GIB), { total_rx: 0 })
deq(client.trafficCorrection(baseCounters, { ...baseCounters, total_tx: "3" }, client.GIB), { total_tx: 3 * client.GIB })
deq(client.trafficCorrection(baseCounters, baseCounters, client.GIB), {})
eq(client.gbOf(1000), 1e9)
eq(client.gbOf(1024), client.GIB)
deq(client.trafficCorrection(baseCounters, { ...baseCounters, total_tx: "3" }, client.gbOf(1000)), { total_tx: 3e9 })
eq(bytes(1e12, undefined, 1000), "1.00 TB")
eq(bytes(1e12), "931 GB")

for (const [ip, want] of [
  ["2605:52c0:1:ca9:be24:11ff:fe84:2c48", "2605:52c0…fe84:2c48"],
  ["2604:a880:800:10::7a1:e001", "2604:a880…7a1:e001"],
  ["2a0e:1d80:ffff:ffff::1234", "2a0e:1d80…ffff::1234"],
  ["2001:db8:1054:84::a4", "2001:db8:1054:84::a4"],
  ["203.0.113.84", "203.0.113.84"],
] as const) eq(client.shortAddress(ip), want)

// Interface specs, groups, theme config schema & ordering
for (const [choice, want] of [
  [{ only: " eth1, pppoe-wan ", skip: "" }, "eth1,pppoe-wan"],
  [{ only: "", skip: "vxlan100, nebula1" }, "-vxlan100,-nebula1"],
  [{ only: "enp1s0", skip: "enp5s0" }, "enp1s0,-enp5s0"],
  [{ only: "", skip: "" }, ""],
] as const) eq(client.ifaceSpec(choice), want)

for (const invalidIf of ["eth0 eth1", "eth*", "-eth0", "eth0;reboot", "eth0'"]) {
  eq(client.ifaceSpec({ only: invalidIf, skip: "" }), null, invalidIf)
  eq(client.ifaceSpec({ only: "", skip: invalidIf }), null, invalidIf)
}
deq(client.badIfaceName({ only: "eth0", skip: "vxlan100, eth*" }), { list: "skip", name: "eth*" })
eq(client.badIfaceName({ only: "eth0", skip: "vxlan100" }), undefined)
deq(client.ifaceChoice("eth1,-vxlan100,pppoe-wan"), { only: "eth1,pppoe-wan", skip: "vxlan100" })
eq(client.ifaceSpec(client.ifaceChoice("enp1s0,-enp5s0")), "enp1s0,-enp5s0")
eq(client.currentIface({ metrics: null }), undefined)
eq(client.currentIface({ metrics: {} as never }), "")
eq(client.currentIface({ metrics: { iface: "eth1,-eth0" } as never }), "eth1,-eth0")

const groupRows = [{ group: "东京" }, { group: "" }, { group: "none" }, { group: "东京" }, {}]
deq(client.groupsOf(groupRows), ["东京", "none"])
eq(client.inGroup(groupRows, "all").length, 5)
eq(client.inGroup(groupRows, "none").length, 2)
deq(client.inGroup(groupRows, "=none"), [{ group: "none" }])
eq(client.inGroup(groupRows, "=东京").length, 2)

const field = (key: string, type: string, value: unknown, meta: Record<string, unknown> = {}) =>
  ({ key, type, default: value, ...meta })
const choice = (key: string, value: string, ...values: string[]) =>
  field(key, "select", value, { options: values.map(value => ({ value })) })
const rawEntries = [
  { type: "title", label: "外观" }, field("notice", "text", ""),
  choice("layout", "grid", "grid", "table"),
  field("refresh", "number", 5, { min: 1, max: 60 }), field("dark", "boolean", false),
  field("notice", "string", "duplicate"), field("odd", "color", "#000"),
  field("bare", "select", "a"), choice("blank", "", "", "a"),
  field("wrong", "boolean", "yes"), field("range", "number", 0, { min: 1 }),
  field("i18n", "string", "", { label: { zh: "公告", en: "Notice" } }),
  field("hinted", "boolean", true, { help: 1 }),
  field("labelled", "select", "a", { options: [{ value: "a", label: { zh: "甲" } }] }),
  "not a field", { type: "title" }, { type: "title", label: "空" }, { type: "title", label: "末尾" },
]
deq(client.configForm(rawEntries).map((f) => (f.type === "title" ? `# ${f.label}` : f.key)), ["# 外观", "notice", "layout", "refresh", "dark"])
const parsedFields = client.configFields(rawEntries)
deq(parsedFields.map((f) => f.key), ["notice", "layout", "refresh", "dark"])
deq(client.configFields({ notice: "x" }), [])
const prevCfg = { layout: "cards", refresh: 10, legacy: 1 }
const mergedVals = client.configValues(parsedFields, prevCfg)
deq(mergedVals, { notice: "", layout: "grid", refresh: 10, dark: false })
eq(client.fits(parsedFields[2], 61), false)
deq(client.configOverrides(parsedFields, prevCfg, { ...mergedVals, refresh: 5, dark: true }), { legacy: 1, dark: true })
deq(client.configOverrides(parsedFields, {}, Object.fromEntries(parsedFields.map((f) => [f.key, f.default]))), {})
deq(
  client.configSections(client.configForm([field("a", "string", ""), { type: "title", label: "空" }, { type: "title", label: "外观" }, field("b", "boolean", true)]))
    .map((s) => [s.label, s.fields.map((f) => f.key)]),
  [["通用", ["a"]], ["外观", ["b"]]],
)

const sortCases: [Array<{ id: number; name: string; group?: string }>, string[] | number[], "name" | "id"][] = [
  [
    [{ id: 1, name: "HK-10", group: "香港" }, { id: 2, name: "solo", group: "" }, { id: 3, name: "JP-1", group: "日本" }, { id: 4, name: "香港 · 甲", group: "香港" }, { id: 5, name: "备用机" }, { id: 6, name: "HK-2", group: "香港" }, { id: 7, name: "alpha" }],
    ["JP-1", "HK-2", "HK-10", "香港 · 甲", "alpha", "solo", "备用机"],
    "name",
  ],
  [[{ id: 1, name: "b", group: "G1" }, { id: 2, name: "a", group: "G01" }, { id: 3, name: "c", group: "G01" }], ["a", "c", "b"], "name"],
  [[{ id: 2, name: "备用机" }, { id: 1, name: "备用机" }], [1, 2], "id"],
]
for (const [list, expected, field] of sortCases) {
  for (const variant of [list, [...list].reverse()]) deq(client.byName(variant).map((x) => x[field]), expected)
}

for (const [held, hubIds, expected] of [
  [[3, 1, 2], [9, 8, 1, 2, 3], [9, 8, 3, 1, 2]],
  [[3, 1, 2], [1, 2, 3, 8, 9], [3, 1, 2, 8, 9]],
  [[3, 4, 1, 2], [1, 2, 9, 8, 3, 4], [3, 4, 1, 2, 9, 8]],
  [[3, 1, 2], [2, 3], [3, 2]],
  [[], [2, 1], [2, 1]],
] as const) deq(client.keepOrder([...held], hubIds.map((id) => ({ id }))).map((r) => r.id), [...expected])

// A pending confirmation must not move to the head of a newer list.
await withFetch(async mock => {
  const calls: string[] = []
  let head = 13
  mock(async (input, init) => {
    calls.push(`${init?.method ?? "GET"} ${String(input)}`)
    return jsonRes({ revision: "fixture+1", logs: [{ id: head }, { id: 9 }] })
  })
  const [selected, last] = await client.readAlertLogs()
  head++
  eq((await client.readAlertLogs())[0].id, 14)
  await client.retryAlertLog(selected)
  await client.clearAlertLogs({ ...selected, oldest: last.id })
  deq(calls.slice(2), [
    "POST /api/notify-logs/13/retry?revision=fixture%2B1",
    "DELETE /api/notify-logs?oldest=9&through=13&revision=fixture%2B1",
  ])
  mock(async () => jsonRes({ logs: [] }))
  await assert.rejects(client.readAlertLogs(), /版本/)
})

// Chunked upload abort boundaries
await withFetch(async mock => {
  const seenSignals: (AbortSignal | null | undefined)[] = []
  mock(async (_, init) => { seenSignals.push(init?.signal); return jsonRes({}) })
  const ctrl = new AbortController()
  await client.upload("/db/restore", new File([new Uint8Array(2 * client.CHUNK + 1)], "b.db"), undefined, ctrl.signal)
  deq(seenSignals, [ctrl.signal, ctrl.signal, undefined])
  seenSignals.length = 0
  await client.upload("/db/restore", new File([new Uint8Array(client.CHUNK)], "b.db"), undefined, ctrl.signal)
  deq(seenSignals, [undefined])
})

// Batch API & stream staticNodeKey
await withFetch(async mock => {
  const reqs: { url: string; method?: string; body: unknown }[] = []
  mock(async (input, init) => {
    reqs.push({ url: String(input), method: init?.method, body: init?.body ? JSON.parse(String(init.body)) : null })
    return jsonRes({})
  })
  const payloads = [
    { ids: [1, 2], action: "set_public" as const, public: false },
    { ids: [3], action: "set_group" as const, group: "亚太主力" },
    { ids: [1, 3], action: "set_notify" as const, notify: true },
    { ids: [2], action: "set_billing" as const, billing_cycle: "monthly", currency: "CNY" },
    { ids: [4], action: "delete" as const },
    { ids: [1, 5], action: "set_mute" as const, mute_until: 1800000000 },
  ]
  for (const p of payloads) await client.batchNodes(p)
  deq(reqs, payloads.map((body) => ({ url: "/api/nodes/batch", method: "POST", body })))

  const refNode = {
    id: 1, name: "SG-01", public: true, online: true, agent_version: "4.0.0", group: "亚太", country: "SG",
    ip: "198.51.100.2", ipv4: "198.51.100.2", ipv6: "", ipv4_pin: "", ipv6_pin: "", notify: true,
    mute_until: 0, watch_targets: "systemd:nginx", probe_extra: 0,
  }
  eq(client.staticNodeKey({ ...refNode }), client.staticNodeKey({ ...refNode }))
  for (const delta of [{ notify: false }, { online: false }, { group: "美西" }, { mute_until: 1800000000 }, { watch_targets: "systemd:nginx,port:443" }, { probe_extra: 3 }]) {
    assert.notEqual(client.staticNodeKey(refNode), client.staticNodeKey({ ...refNode, ...delta }))
  }
})

// Counter edits survive unit switches without rewriting untouched live counters.
{
  const source = {
    id: 1, name: "East", public: true, online: true, metrics: null, last_seen_ago: 1,
    os: "", kernel: "", arch: "", virt: "", cpu_name: "", cpu_cores: 1, mem_total: 0,
    swap_total: 0, disk_total: 0, agent_version: "", country: "JP", price: 2, currency: "USD",
    billing_cycle: "yearly", expires_at: "2027-01-31", expires_in: 48, traffic_limit: 0,
    traffic_base: 1024, traffic_mode: "sum", traffic_reset_day: 1, month_start: "", month_used: 0,
    total_rx: client.GIB, total_tx: client.GIB, month_rx: client.GIB, month_tx: client.GIB, watch_targets: ["a", "b"],
  }
  const form = editNode(source)
  const next = switchMeter(source, {
    ...form, expires_at: null, counters: { ...form.counters, total_rx: "", month_tx: "1.25" },
  }, 1000)
  eq(next.counters.total_tx, "1.074")
  eq(next.counters.total_rx, "")
  const result = prepareNode(source, next)
  ok("patch" in result)
  deq(result.correction, { month_tx: 1250000000 })
  eq(result.patch.expires_at, null)
  eq(result.patch.watch_targets, undefined)
  eq(result.patch.billing_cycle, undefined)
  ok("error" in prepareNode(source, { ...next, limitStr: "1e20" }))
  const guarded = prepareNode(source, { ...next, probe_extra: 9, group: " west ", remark: " raw " })
  ok("patch" in guarded)
  eq(guarded.patch.probe_extra, 9)
  eq(guarded.patch.group, "west")
  eq(guarded.patch.remark, " raw ")
}

// A disappearing node stays in the edit baseline. A newly arrived one follows
// the persisted join policy, without re-selecting a manually deselected node.
{
  const opened = assignment([2, 1], [{ id: 1 }, { id: 2 }])
  const edited = { ...opened, chosen: new Set([2]) }
  const rows = [{ id: 2 }, { id: 3 }]
  const joined = withArrivals(edited, rows, true)
  deq(joined.base, [2, 1, 3])
  deq([...joined.chosen], [2, 3])
  eq(withArrivals(joined, rows.concat({ id: 1 }), true), joined)
  const manual = withArrivals(edited, rows, false)
  eq(withArrivals(manual, rows, true), manual)
  deq(regionChoices([
    { id: 1, country: "JP", country_pin: "hk" },
    { id: 2, country: "JP" },
    { id: 3, country: "" },
  ]), { domesticIds: [1], overseasIds: [2], unknownCount: 1 })

  const selection = { base: joined.base, ids: [3, 2] }
  const draft = editProbe({ id: 4, kind: "icmp", name: " Edge ", expect_code: 200, expect_keyword: "ok" })
  for (const target of ["[2001:db8::7]:80", "2001:db8::7"]) {
    const out = prepareProbe({ ...draft, target }, selection)
    ok(out.body)
    eq(out.body.target, "2001:db8::7")
    eq(out.body.expect_code, 0)
    eq(out.body.expect_keyword, "")
    deq(out.body.base, joined.base)
    deq(out.body.nodes, [3, 2])
  }
  const web = editProbe({ name: "Site", target: "https://example.test", kind: "http" })
  ok(prepareProbe({ ...web, code: "600" }, selection).error)
  ok(prepareProbe({ ...web, interval: "4" }, selection).error)
  const created = prepareProbe(web, selection)
  ok(created.body)
  eq("base" in created.body, false)
}

// Spend estimation, FX rates & domestic helper
eq(rate(0), "0 B/s")
eq(rate(1024 * 1024 * 12.5), "12.5 MB/s")
for (const [k, l] of [["monthly", "月付"], ["yearly", "年付"], ["once", "买断"], ["6m", "6月"]] as const) eq(cycleLabel(k), l)
{
  const f = estimateMonthlySpend([{ price: 0, currency: "CNY", billing_cycle: "monthly" }, { price: 99, currency: "USD", billing_cycle: "once" }])
  eq(f.totalText, "免费"); eq(f.onceCount, 1)

  const cny = estimateMonthlySpend([{ price: 30, currency: "CNY", billing_cycle: "monthly" }, { price: 120, currency: "CNY", billing_cycle: "yearly" }])
  eq(cny.totalText, "¥40.00/月"); eq(cny.recurringCount, 2)

  const mix = estimateMonthlySpend([{ price: 10, currency: "USD", billing_cycle: "monthly" }, { price: 27.5, currency: "CNY", billing_cycle: "monthly" }])
  eq(mix.totalText, "≈ ¥99.90/月"); ok(mix.breakdownText.includes("US$10.00") && mix.breakdownText.includes("¥27.50")); ok(mix.rateHint?.includes("参考汇率"))

  const rmb = estimateMonthlySpend([{ price: 30, currency: "RMB", billing_cycle: "monthly" }, { price: 120, currency: "CNY", billing_cycle: "yearly" }])
  eq(rmb.totalText, "¥40.00/月"); eq(rmb.recurringCount, 2); eq(rmb.rateHint, undefined)

  const rmbMix = estimateMonthlySpend([{ price: 10, currency: "USD", billing_cycle: "monthly" }, { price: 27.6, currency: "rmb", billing_cycle: "monthly" }])
  eq(rmbMix.totalText, "≈ ¥100.00/月"); ok(rmbMix.breakdownText.includes("¥27.60"))

  const fb = estimateMonthlySpend([{ price: 10, currency: "USD", billing_cycle: "monthly" }, { price: 27.6, currency: "CNY", billing_cycle: "monthly" }], "CNY", { USD: 1, CNY: 7.24 }, "fallback")
  eq(fb.totalText, "≈ ¥100.00/月"); eq(fb.rateHint, "参考汇率 1 USD ≈ ¥7.24")

  const cached = estimateMonthlySpend([{ price: 10, currency: "USD", billing_cycle: "monthly" }, { price: 30, currency: "CNY", billing_cycle: "monthly" }], "CNY", { USD: 1, CNY: 7.0 }, "cache")
  eq(cached.totalText, "≈ ¥100.00/月"); eq(cached.rateHint, "实时汇率 1 USD ≈ ¥7.00")

  const unk = estimateMonthlySpend([{ price: 10, currency: "USD", billing_cycle: "monthly" }, { price: 100, currency: "XYZ", billing_cycle: "monthly" }], "CNY")
  eq(unk.totalText, "≈ ¥72.40/月"); assert.match(unk.breakdownText, /XYZ\s+100\.00/); ok(unk.breakdownText.includes("另含未换算币种"))

  ok(Number.isNaN(cycleMonths("0m"))); eq(cycleMonths("once"), 0); eq(cycleMonths("6m"), 6)
  const z = estimateMonthlySpend([{ price: 50, currency: "CNY", billing_cycle: "0m" }])
  eq(z.totalText, "免费"); eq(z.onceCount, 0); eq(z.recurringCount, 0)

  const live = estimateMonthlySpend([{ price: 83.9, currency: "USD", billing_cycle: "yearly" }, { price: 2114.41, currency: "CNY", billing_cycle: "yearly" }, { price: 99, currency: "USD", billing_cycle: "once" }], "CNY", { USD: 1, CNY: 6.685924 }, "live")
  eq(live.totalText, "≈ ¥222.95/月"); eq(live.recurringCount, 2); eq(live.onceCount, 1)
  ok(live.breakdownText.includes("US$6.99") && live.breakdownText.includes("¥176.20") && live.breakdownText.includes("1台买断不计月费"))
  eq(live.rateHint, "实时汇率 1 USD ≈ ¥6.69")

  for (const c of ["CN", "cn", " HK ", "MO"]) eq(client.isDomesticOrHkNode({ country: c }), true, c)
  for (const c of ["US", "JP", "SG", "TW", "KR", ""]) eq(client.isDomesticOrHkNode({ country: c }), false, c)
  eq(client.isDomesticOrHkNode({ country: "US", country_pin: "HK" }), true)
  eq(client.isDomesticOrHkNode({ country: "CN", country_pin: "JP" }), false)
  eq(client.isDomesticOrHkNode({ country: "CN", country_pin: "   " }), true)
}

// Alert threshold normalization
{
  deq(normalizeNotifyPatch(NOTIFY_BASE_RULES, (k) => ({ notify_grace: "5", notify_traffic: "", notify_expiry: "14" })[k] ?? "").patch, { notify_grace: "5", notify_traffic: "0", notify_expiry: "14" })
  ok(normalizeNotifyPatch(NOTIFY_BASE_RULES, (k) => (k === "notify_grace" ? "0" : "10")).error?.includes("离线宽限期"))
  deq(
    normalizeNotifyPatch(NOTIFY_RESOURCE_RULES, (k) => ({ notify_cpu: "90", notify_mem: "85", notify_disk: "92", notify_loss: "", notify_loss_mins: "", notify_metric_mins: "", notify_cert: "14" })[k] ?? "").patch,
    { notify_cpu: "90", notify_mem: "85", notify_disk: "92", notify_loss: "0", notify_loss_mins: "0", notify_metric_mins: "0", notify_cert: "14" },
  )
  for (const [badKey, badVal, clue] of [["notify_loss_mins", "45", "丢包防抖"], ["notify_cpu", "101", "CPU"], ["notify_cert", "400", "HTTPS 证书"]] as const) {
    ok(normalizeNotifyPatch(NOTIFY_RESOURCE_RULES, (k) => (k === badKey ? badVal : "0")).error?.includes(clue))
  }
}

// A stale edit must not enable an absent node or hide the saved count.
{
  const nodes = [{ id: 1, notify: true }, { id: 2 }, { id: 3, notify: 1 }]
  const changes = new Map([[1, false], [2, true], [3, true], [99, true]])
  const selection = notificationSelection(nodes, changes)
  eq(selection.enabled, 2)
  deq([...selection.chosen], [2, 3])
  deq(selection.onIds, [2])
  deq(selection.offIds, [1])

  const defaults = normalizeNotifyPatch(NOTIFY_RESOURCE_RULES, (_, fallback) => fallback)
  eq(defaults.patch?.notify_cert, "14")
  const cleared = normalizeNotifyPatch(NOTIFY_RESOURCE_RULES, () => "")
  eq(cleared.patch?.notify_cert, "0")
}

// Real web-theme/theme.json schema + legacy skin migration
{
  const schema = [
    { type: "title", label: "视觉与布局" }, field("show_summary", "boolean", true),
    choice("default_view", "grid", "grid", "compact", "table", "matrix"),
    field("show_billing", "boolean", true),
    choice("target_currency", "CNY", "CNY", "USD", "EUR", "HKD", "JPY", "GBP"),
    field("probe_strip_bars", "number", 24, { min: 12, max: 60, step: 1 }),
    { type: "title", label: "外观与自定义" }, field("wallpaper_url", "string", ""),
    field("probe_placeholder_title", "string", "OpenAI 响应"), field("probe_placeholder_label", "string", "关闭"),
    field("notice", "text", ""), field("custom_css", "text", ""),
  ]
  const secs = client.configSections(client.configForm(schema))
  deq(secs.map((s) => s.label), ["视觉与布局", "外观与自定义"])
  const flds = client.configFields(schema)
  eq(flds.length, 10)
  deq(client.configValues(flds, { default_view: "matrix", target_currency: "USD", custom_css: ".card{}" }), {
    show_summary: true, default_view: "matrix", show_billing: true, target_currency: "USD", probe_strip_bars: 24,
    wallpaper_url: "", probe_placeholder_title: "OpenAI 响应", probe_placeholder_label: "关闭", notice: "", custom_css: ".card{}",
  })

  const realTheme = JSON.parse(readFileSync(new URL("../../../web-theme/theme.json", import.meta.url), "utf8")) as { config: unknown[] }
  const realForm = client.configForm(realTheme.config)
  eq(realForm.length, realTheme.config.length)
  const realSecs = client.configSections(realForm)
  deq(realSecs.map((s) => s.label), ["布局主题与配色", "探测微条与假卡片", "悬浮浮窗内容", "背景与自定义样式"])
  const realFlds = client.configFields(realTheme.config)
  eq(realFlds.length, 33)
  for (const layout of ["s701", "s702", "s703", "s704", "s705"]) {
    eq(client.configValues(realFlds, { layout }).layout, layout)
  }
  eq(realSecs.reduce((acc, s) => acc + s.fields.length, 0), 33)

  for (const [legacy, exp] of Object.entries(client.LEGACY_SKIN_MAP)) {
    const mig = client.configValues(realFlds, { skin: legacy })
    eq(mig.layout, "s317"); eq(mig.palette, exp.palette)
  }
  const explicit = client.configValues(realFlds, { skin: "cyber", layout: "s516" })
  eq(explicit.layout, "s516"); eq(explicit.palette, "p1")
  const defs = Object.fromEntries(realFlds.map((f) => [f.key, f.default]))
  deq(client.configOverrides(realFlds, { skin: "cyber" }, defs), {})
  deq(client.configOverrides(realFlds, { skin: "cyber" }, { ...defs, palette: "p2" }), { palette: "p2" })
}

await import("./agentCommands.test.ts")
await import("./ed25519.test.ts")

// HTTP 428 TOTP challenge, Base64URL & QR encoding
await withFetch(async mock => {
  mock(async () => jsonRes({ totp_required: true, error: "请输入两步验证动态口令" }, 428))
  await assert.rejects(() => client.api("/auth/login", { method: "POST", body: JSON.stringify({ password: "secret" }) }), (e: unknown) => {
    ok(e instanceof client.ApiError && e.status === 428 && e.message === "请输入两步验证动态口令" && e.data?.totp_required === true)
    return true
  })
  for (const buf of [new Uint8Array([251, 255, 254, 62, 63, 0, 1]), new Uint8Array([1, 2]), new Uint8Array([9, 8, 7]), new Uint8Array(32).map((_, i) => (i * 37) & 0xff)]) {
    const enc = toBase64Url(buf)
    ok(!/[+/=]/.test(enc)); deq(fromBase64Url(enc), buf)
  }
  const qr = encodeQr("HELLO")
  eq(qr.length, 21)
  for (const [r, c] of [[0, 0], [0, 14], [14, 0]] as const) {
    eq(qr[r][c], true); eq(qr[r + 6][c + 6], true); eq(qr[r + 3][c + 3], true); eq(qr[r + 1][c + 1], false)
  }
  const otpQr = encodeQr("otpauth://totp/RustProbe:admin?secret=JBSWY3DPEHPK3PXP&issuer=RustProbe&digits=6&period=30")
  ok(otpQr.length >= 33 && (otpQr.length - 17) % 4 === 0)
  const svg = qrSvgPath(otpQr, 2)
  eq(svg.size, otpQr.length + 4); ok(svg.d.startsWith("M"))
})

// RBAC, push checks, DDNS, GitOps, WebPush, health scoring & theme presets
await withFetch(async mock => {
  eq(client.normalizeGroupsCsv([" 香港 ", "东京", "香港", ""]), "香港,东京")
  eq(client.normalizeGroupsCsv(" 亚太 , 美西 , 亚太 "), "亚太,美西")
  eq(client.pushCheckCurl("https://probe.example.com/", { token: "abc123" }), 'curl -fsS "https://probe.example.com/api/push/abc123?status=ok"')
  eq(client.pushCheckCurl("https://probe.example.com", { push_url: "/api/push/tok99?status=ok" }), 'curl -fsS "https://probe.example.com/api/push/tok99?status=ok"')
  eq(client.scriptableEndpoint("https://probe.example.com/"), "https://probe.example.com/api/v1/scriptable.js")

  const widget = client.buildScriptableWidget("https://probe.example.com/", "rustprobe_secret", "My Fleet")
  for (const frag of ['const HUB_URL = "https://probe.example.com";', 'const API_KEY = "rustprobe_secret";', 'const SITE_TITLE = "My Fleet";', "/api/v1/widget", "data.summary?.online", "data.summary?.total", "data.site_name || SITE_TITLE", "typeof n.metrics.cpu === 'number'"]) {
    ok(widget.includes(frag))
  }
  ok(!widget.includes("v5.0"))

  deq(
    client.normalizePingSeries({
      ping: [{ ts: 200, task_id: 2, latency: 42.5, loss: 0 }, { ts: 100, task_id: 1, latency: 18.2, loss: 0 }, { ts: 200, task_id: 1, latency: null, loss: 100 }, { ts: 100, task_id: 2, latency: 40.0, loss: 0 }, { ts: 150, task_id: 9, latency: 12.0 }],
      probes: { "1": "上海电信", "2": "北京联通" },
    }),
    [
      { id: 2, task_id: 2, name: "北京联通", points: [{ ts: 100, latency: 40.0, loss: 0 }, { ts: 200, latency: 42.5, loss: 0 }] },
      { id: 1, task_id: 1, name: "上海电信", points: [{ ts: 100, latency: 18.2, loss: 0 }, { ts: 200, latency: null, loss: 100 }] },
      { id: 9, task_id: 9, name: "探测 9", points: [{ ts: 150, latency: 12.0, loss: undefined }] },
    ],
  )
  deq(client.normalizePingSeries({ pings: [{ id: 3, name: "Fallback", points: [{ ts: 10, latency: 5 }] }] }), [{ id: 3, name: "Fallback", points: [{ ts: 10, latency: 5 }] }])
  deq(client.normalizePingSeries({ ping: [] }), [])

  const calls: { url: string; method: string; body: unknown }[] = []
  mock(async (input, init) => {
    const url = String(input)
    const method = init?.method ?? "GET"
    calls.push({ url, method, body: init?.body ? JSON.parse(String(init.body)) : null })
    if (url === "/api/users" && method === "GET") return jsonRes({ users: [{ id: 2, username: "ops", role: "operator", allowed_groups: "亚太", created_at: 1700000000 }] })
    if (url === "/api/domain-watches" && method === "GET") return jsonRes([{ id: 10, name: "主站", domain: "example.com", port: 443, expect_dns: "", interval_secs: 3600, alert_days: 14 }])
    if (url === "/api/push-checks" && method === "GET") return jsonRes({ checks: [{ id: 7, name: "Cron", interval_secs: 300, grace_secs: 60, last_push_at: 0, last_status: "pending" }] })
    if (url === "/api/ddns-rules" && method === "GET") {
      return jsonRes({ rules: [{ id: 1, node_id: 5, provider: "cloudflare", zone_id: "z1", record_name: "hk.example.com", ip_mode: "ipv4", last_ip: "", last_sync_at: 0, last_error: "", enabled: 1 }, { id: 2, node_id: 9, provider: "aliyun", zone_id: "ak", record_name: "jp.example.com", ip_mode: "both", last_ip: "", last_sync_at: 0, last_error: "", enabled: 1 }] })
    }
    if (url === "/api/nodes/5/rbl-check") return jsonRes({ ok: true, rbl_hits: ["zen.spamhaus.org"] })
    if (url === "/api/admin/status-subscribers" && method === "GET") return jsonRes({ subscribers: [{ id: 3, page_slug: "vip", kind: "webhook", target_mask: "https://hooks.example.test/••••", created_at: 1700000000, revision: "a".repeat(64) }] })
    if (url.startsWith("/api/admin/gitops/export")) return new Response("ping_tasks:\n  - name: HK\n", { headers: { "content-type": "text/yaml; charset=utf-8" } })
    if (url === "/api/admin/gitops/import") return jsonRes({ ok: true, applied: { ping_tasks: 1 } })
    if (url === "/api/webpush/vapid-public-key") return jsonRes({ public_key: "BEl62iUYgUivxIkv69yViEuiBIa-Ib9-SkvMeAtA3LFg" })
    if (url === "/api/webpush/test") return jsonRes({ ok: true, sent: 2 })
    if (url === "/api/db/backup-remote") return jsonRes({ ok: true, bytes: 4096, target: "s3" })
    return jsonRes({ ok: true, id: 1 })
  })

  await client.login("owner-pass")
  await client.login("sub-pass", "ops-asia", "123456")
  deq(calls[0], { url: "/api/auth/login", method: "POST", body: { password: "owner-pass" } })
  deq(calls[1], { url: "/api/auth/login", method: "POST", body: { password: "sub-pass", username: "ops-asia", totp_code: "123456" } })

  eq((await client.listUsers())[0].role, "operator")
  await client.createUser({ username: "viewer1", password: "password123", role: "viewer", allowed_groups: "亚太,欧美" })
  await client.updateUser(2, { role: "admin", allowed_groups: "" })
  await client.deleteUser(2)

  eq((await client.listDomainWatches())[0].domain, "example.com")
  await client.createDomainWatch({ name: "主站", domain: "example.com", port: 443, expect_dns: "203.0.113.1", interval_secs: 3600, alert_days: 14 })
  await client.updateDomainWatch(10, { name: "主站", domain: "example.com", port: 443, expect_dns: "", interval_secs: 1800, alert_days: 7 })
  await client.checkDomainWatch(10)
  await client.deleteDomainWatch(10)

  eq((await client.listPushChecks())[0].name, "Cron")
  await client.createPushCheck({ name: "Backup", interval_secs: 3600, grace_secs: 120, public: true, node_id: 5, chain: "家中 Debian → 品川 HTTPS → WireGuard → 落地服务", alert_after: 3 })
  const pmUpdate = { name: "Backup-v2", interval_secs: 60, grace_secs: 30, public: true, node_id: null, chain: "OVH → PROWEE → ATT5 → OpenAI API", alert_after: 5 }
  await client.updatePushCheck(7, pmUpdate)
  await client.deletePushCheck(7)
  deq(calls.find((c) => c.url === "/api/push-checks/7" && c.method === "PUT")?.body, pmUpdate)

  const e2eDef = client.pushCheckE2EScript("https://probe.example.com/", "tok_e2e_1")
  for (const s of ["PUSH_URL='https://probe.example.com/api/push/tok_e2e_1'", "TARGET='https://www.google.com/generate_204'", "LC_ALL=C", "time_total", "?status=ok&ping=${MS}", "?status=fail&ping=${MS:-0}&msg=${MSG}"]) ok(e2eDef.includes(s))
  const e2eAlt = client.pushCheckE2EScript("https://probe.example.com", "/api/push/tok_e2e_2?status=ok", "https://api.openai.com/v1/models")
  ok(e2eAlt.includes("PUSH_URL='https://probe.example.com/api/push/tok_e2e_2'") && e2eAlt.includes("TARGET='https://api.openai.com/v1/models'"))

  const n5Rules = await client.listDdnsRules(5)
  eq(n5Rules.length, 1); eq(n5Rules[0].record_name, "hk.example.com")
  await client.createDdnsRule({ node_id: 5, provider: "cloudflare", zone_id: "z1", record_name: "hk.example.com", token: "sec", ip_mode: "ipv4", enabled: true })
  await client.updateDdnsRule(1, { ip_mode: "both", enabled: false }); await client.syncDdnsRule(1); await client.deleteDdnsRule(1)

  deq((await client.checkNodeRbl(5)).rbl_hits, ["zen.spamhaus.org"])
  const subscriber = (await client.listStatusSubscribers())[0]
  eq(subscriber.page_slug, "vip")
  await client.deleteStatusSubscriber(subscriber)
  eq(calls.at(-1)?.url, `/api/admin/status-subscribers/3?revision=${"a".repeat(64)}`)
  const count = calls.length
  await assert.rejects(() => client.deleteStatusSubscriber({ ...subscriber, revision: undefined }), /订阅版本/)
  eq(calls.length, count)

  const yml = await client.exportGitops("yaml")
  ok(yml.startsWith("ping_tasks:")); eq((await client.importGitops("yaml", yml)).applied?.ping_tasks, 1)

  ok((await client.getVapidPublicKey()).public_key.startsWith("BEl62"))
  await client.subscribeWebPush({ endpoint: "https://fcm.googleapis.com/fcm/send/1", keys: { p256dh: "k1", auth: "a1" } })
  eq((await client.testWebPush()).sent, 2)
  deq(await client.triggerRemoteBackup(), { ok: true, bytes: 4096, target: "s3" })
  for (const body of [{}, { ok: false }, { ok: true, id: 0 }, { ok: true, error: "failed" }]) {
    mock(async () => jsonRes(body))
    await assert.rejects(client.subscribeWebPush({ endpoint: "https://example.invalid/device", keys: { p256dh: "k", auth: "a" } }))
  }
  for (const body of [{}, { ok: false, sent: 1 }, { ok: true, sent: 0 }, { ok: true, sent: 1.5 }]) {
    mock(async () => jsonRes(body))
    await assert.rejects(client.testWebPush())
  }

  mock(async () => jsonRes({ base: "USD", rates: { USD: 1, CNY: 6.685924, EUR: 0.92 }, source: "live" }))
  deq(await client.fetchFxRates(), { base: "USD", rates: { USD: 1, CNY: 6.685924, EUR: 0.92 }, source: "live" })
  mock(async () => new Response("error", { status: 503 }))
  eq(await client.fetchFxRates(), null)

  const mat = {
    hours: 24,
    tasks: [{ id: 1, name: "广西电信", kind: "tcp" as const, last_status: null, cert_days: null }, { id: 2, name: "陕西联通", kind: "tcp" as const, last_status: null, cert_days: null }],
    nodes: [
      { node_id: 10, cells: { "1": { latest: 30, avg: 30, loss: 0, jitter: 2 }, "2": { latest: 40, avg: 40, loss: 0, jitter: 3 } } },
      { node_id: 20, cells: { "1": { latest: 220, avg: 230, loss: 12, jitter: 35 }, "2": { latest: -1, avg: null, loss: 100, jitter: null } } },
    ],
  }
  const matrixUrls: string[] = []
  mock(async (input: RequestInfo | URL) => {
    matrixUrls.push(String(input))
    return jsonRes(mat)
  })
  deq(await client.fetchLatencyMatrix(), mat)
  await client.fetchLatencyMatrix(6)
  deq(matrixUrls, ["/api/latency-matrix?hours=24", "/api/latency-matrix?hours=6"])

  const writes: { url: string; method: string; body: Record<string, unknown> }[] = []
  const captureStatusWrite: typeof fetch = async (url, init) => {
    if (!init?.method) return jsonRes({ status_pages: [{ id: 7, slug: "vip", title: "Old", groups: "one,two", revision: "b".repeat(64),
      subtitle: "", logo_url: "", show_hardware: false, show_matrix: true, node_ids: [5, 9] }] })
    writes.push({ url: String(url), method: init.method, body: JSON.parse(String(init.body ?? "{}")) })
    return new Response(null, { status: 204 })
  }
  mock(captureStatusWrite)
  const page = (await client.statusPages.list())[0]
  const fields = {
    slug: "vip", title: "Renamed", subtitle: "", logo_url: "", custom_domain: "",
    show_hardware: false, show_matrix: true, node_ids: [5, 9],
  }
  await client.saveStatusPage(page, fields)
  await client.saveStatusPage({}, { ...fields, node_ids: [] })
  deq(writes[0], {
    url: "/api/admin/status-pages/7", method: "PUT",
    body: { ...fields, groups: "one,two", nodes: [5, 9], base_revision: "b".repeat(64) },
  })
  eq(writes[1].method, "POST")
  deq(writes[1].body.node_ids, [])
  const incident = {
    id: 42, page_slug: "vip", severity: "warning", status: "investigating",
    node_ids: [5], title: "Incident", body: "Observing", created_at: 12, revision: "a".repeat(64),
  } as const
  mock(async () => jsonRes({ incidents: [incident] }))
  const event = (await client.incidents.list())[0]
  mock(captureStatusWrite)
  await client.saveIncident(event, { ...event, status: "resolved" })
  eq(writes[2].url, "/api/admin/incidents/42")
  eq(writes[2].body.status, "resolved")
  eq(writes[2].body.base_page_slug, "vip")
  eq(writes[2].body.base_revision, incident.revision)
  await client.saveIncident({}, { ...event, page_id: 7 })
  eq(writes[3].body.page_id, 7)
  ok(!("base_page_slug" in writes[3].body))
  ok(!("base_revision" in writes[3].body))
  deq(writes[2].body.node_ids, [5])
  ok(!("created_at" in writes[2].body))
  await client.incidents.remove(event)
  eq(writes[4].method, "DELETE")
  eq(writes[4].url, `/api/admin/incidents/42?revision=${incident.revision}`)
  for (const revision of ["", undefined, "stale"]) {
    await assert.rejects(() => client.saveIncident({ ...event, revision }, event), /公告版本/)
    await assert.rejects(() => client.incidents.remove({ ...event, revision }), /公告版本/)
  }
  eq(writes.length, 5)
  ok(!("base_revision" in writes[1].body))
  await client.statusPages.remove(page)
  eq(writes[5].method, "DELETE")
  eq(writes[5].url, `/api/admin/status-pages/7?revision=${page.revision}`)
  await assert.rejects(() => client.saveStatusPage({ id: 7 }, fields), /状态页版本/)
  await assert.rejects(() => client.statusPages.remove({ ...page, revision: "" }), /状态页版本/)
  eq(writes.length, 6)

  for (const broken of [{}, { subscribers: null }, { subscribers: [{}] }, [subscriber, subscriber]]) {
    mock(async () => jsonRes(broken))
    await assert.rejects(client.listStatusSubscribers, /订阅列表/)
  }
  mock(async () => jsonRes({ subscribers: [] }))
  deq(await client.listStatusSubscribers(), [])
  mock(async () => jsonRes({ status_subscribers: [{ ...subscriber, target_mask: "https://hooks.example.test/legacy-path", target: "not-for-display" }] }))
  const masked = (await client.listStatusSubscribers())[0]
  eq(masked.target_mask, "https://hooks.example.test/••••")
  ok(!("target" in masked))
  for (const read of [client.statusPages.list, client.incidents.list]) {
    for (const broken of [{}, { pages: null, incidents: null }, [{}], [page, page], [event, event]]) {
      mock(async () => jsonRes(broken))
      await assert.rejects(async () => read(), /列表/)
    }
    mock(async () => jsonRes([]))
    deq(await read(), [])
  }
  for (const node_ids of ["bad", undefined, null, [0]]) {
    mock(async () => jsonRes({ pages: [{ ...page, node_ids }] }))
    await assert.rejects(client.statusPages.list, /列表/)
  }
  mock(async () => jsonRes({ pages: [{ ...page, node_ids: undefined, nodes: [] }] }))
  deq((await client.statusPages.list())[0].nodes, [])
  mock(async () => jsonRes({ incidents: [{ ...event, body: undefined }] }))
  await assert.rejects(client.incidents.list, /列表/)

  eq(client.computeAdminNodeHealth(mat.nodes[0].cells, [1, 2])!.score, 100)
  ok(client.computeAdminNodeHealth(mat.nodes[1].cells, [1, 2])!.score < 30)
  const hSum = client.summarizeLatencyHealth([{ id: 10, name: "HK-Good" } as never, { id: 20, name: "US-Degraded" } as never], mat)
  eq(hSum.lowestScore[0].node.id, 20); eq(hSum.topJitter[0].node.id, 20); eq(hSum.topLoss[0].node.id, 20)

  const pFields = client.configFields([
    choice("layout", "s317", "s317", "s309"),
    field("wallpaper_url", "string", ""),
    field("wallpaper_blur", "number", 16, { min: 0, max: 40 }),
    field("custom_css", "text", ""),
    field("show_billing", "boolean", true),
  ])
  const preset = client.buildSanitizedThemePreset("default", pFields, { layout: "s309", wallpaper_url: "https://cdn.example.com/bg.webp", wallpaper_blur: 12, custom_css: ".surface { border-radius: 14px; }", show_billing: false, api_token: "must-not-export" })
  const cfgObj = preset.theme_config as Record<string, unknown>
  eq(cfgObj.api_token, undefined); eq(cfgObj.layout, "s309")

  const baseVals = client.configValues(pFields, {})
  const okImp = client.parseThemePresetImport(JSON.stringify({ ...preset, theme_config: { ...cfgObj, secret: "drop" } }), pFields, baseVals)
  ok(okImp.ok && okImp.values.layout === "s309" && okImp.values.show_billing === false)
  if (okImp.ok) deq(okImp.ignoredKeys, ["secret"])

  for (const bad of [{ wallpaper_url: "javascript:alert(1)" }, { wallpaper_url: "https://good.example@evil.example/bg.jpg" }, { custom_css: "</style><script>alert(1)</script>" }, { custom_css: "@import url('https://evil.example/x.css');" }]) {
    eq(client.parseThemePresetImport(JSON.stringify(bad), pFields, baseVals).ok, false)
  }
  eq((client.buildSanitizedThemePreset("default", pFields, { wallpaper_blur: "   " }).theme_config as Record<string, unknown>).wallpaper_blur, 16)
  const sparse = client.parseThemePresetImport(JSON.stringify({ theme_config: { layout: "s309" } }), pFields, { ...baseVals, show_billing: false })
  ok(sparse.ok && sparse.fullReset === true && sparse.values.show_billing === true)
})

await import("./path-probes.test.ts")
await import("./rollout.test.ts")
await import("./guideData.test.ts")
