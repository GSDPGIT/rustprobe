import { IconSun, IconMoon, IconSystem } from "./Glyphs"
import { type ThemePref } from "./shell/appearance"
import { Box, Inline, actionButton, Flow, flow, inlineRow, type ComponentChildren } from "@/components/Layout"
import { useState } from "@/lib/lifetime"
import type { Node, RouteInfo, UnlockInfo } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { cn } from "@/lib/classNames"
import { poolState, upsTone } from "@/lib/hardware"
import { liveMetrics, compactRate, cycleShort, deployed, FOREVER, isInMaintenance, money, billingSnapshot, muteRemainingText, pair, shortMoney, sinceSeen, splitRemarks, uptime, useLiveRates } from "@/lib/readings"
import { getLang, t as translate, useI18n, useLanguageError, type LangCode } from "@/lib/i18n"

const FLAG_PAT = /^[A-Z]{2}(?:-[A-Z]{2,3})?$/
const CC_PAT = /^[A-Z]{2}$/
const LANGS: readonly [LangCode, string, string][] = [["zh-CN", "中", "简体中文"], ["en-US", "EN", "English"], ["ja-JP", "JP", "日本語"]]
const ISP_MAP: Record<string, string> = { CT: "电信", CU: "联通", CM: "移动", INTL: "国际" }
const PILL_CLS = { danger: "bg-danger/14 text-danger ring-danger/32", warn: "bg-warn/15 text-warn ring-warn/32", ok: "bg-online/12 text-online ring-online/26", info: "bg-brand/12 text-brand ring-brand/26" } as const
const SVC_SHORT: Record<string, string> = { Netflix: "NF", "Disney+": "Disney+", YouTube: "YT", ChatGPT: "GPT", TikTok: "TikTok", "Prime Video": "Prime" }
const ROUTE_CLS: readonly [RegExp, string][] = [
  [/GIA|CN2/i, "bg-[oklch(0.76_0.15_80/0.16)] text-[oklch(0.45_0.14_75)] ring-[oklch(0.76_0.15_80/0.34)] dark:text-[oklch(0.85_0.13_82)]"],
  [/9929|CUII/i, "bg-[oklch(0.68_0.15_225/0.14)] text-[oklch(0.45_0.14_230)] ring-[oklch(0.68_0.15_225/0.30)] dark:text-[oklch(0.81_0.13_225)]"],
  [/CMIN2|CMI/i, "bg-[oklch(0.62_0.18_275/0.14)] text-[oklch(0.46_0.17_275)] ring-[oklch(0.62_0.18_275/0.30)] dark:text-[oklch(0.81_0.14_275)]"],
]
const NATIVE_STYLE = {
  domestic: { pill: "bg-brand/12 text-brand ring-brand/28", dot: "bg-brand" },
  native: { pill: "bg-online/12 text-online ring-online/30", dot: "bg-online" },
  non_native: { pill: "bg-warn/12 text-warn ring-warn/30", dot: "bg-warn" },
} as const

type FlagProps = { code?: string; className?: string }
export function CountryFlag({ code, className }: FlagProps) {
  const [err, setErr] = useState(false)
  const cc = (code ?? "").trim().toUpperCase()
  if (!cc) return null
  if (err || !FLAG_PAT.test(cc)) return <span className="inline-flex shrink-0 items-center rounded bg-muted px-1 py-0.5 text-[10px] font-medium text-muted-foreground">{cc}</span>
  return <img src={`/assets/flags/${cc}.svg`} alt={cc} title={cc} loading="lazy" decoding="async" onError={() => setErr(true)} className={cn("h-3.5 w-[21px] shrink-0 rounded-[3px] object-cover ring-1 ring-black/10 dark:ring-white/15", className)} />
}

// Preserve the same country fallback and pairing in tables and popovers.
// Only the clipped table headings need a native tooltip.
export const nodeHeading = (node: Node, className: string, tooltip = false) => (
  <><CountryFlag code={node.country} /><span className={className} title={tooltip ? node.name : undefined}>{node.name}</span></>
)

const modes = [["light", "themeLight", IconSun], ["dark", "themeDark", IconMoon], ["system", "themeSystem", IconSystem]] as const

function preferenceButtons<T extends string>(current: T, choose: (value: T) => void, size: string) {
  return (key: T, title: string, content: ComponentChildren) => {
    const active = current === key
    const tone = active ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground"
    return actionButton({
      key, title, "aria-pressed": active, onClick: () => choose(key),
      className: cn("inline-flex items-center justify-center rounded-md transition-all", size, tone),
    }, content)
  }
}

type Preference = { value: ThemePref; onChange: (value: ThemePref) => void; desktop?: boolean }
export function ThemeSwitch({ value, onChange, desktop }: Preference) {
  const option = preferenceButtons(value, onChange, desktop ? "h-full w-7" : "size-7")
  return <Box role="group" aria-label="Theme" className={cn(desktop ? "hidden h-8 sm:inline-flex" : "inline-flex", "items-center rounded-lg border bg-muted/60 p-0.5")}>
    {modes.map(([mode, tip, Icon]) => option(mode, translate(tip), <Icon className="size-3.5" />))}
  </Box>
}

export function LangSwitcher() {
  const { lang, setLang, t } = useI18n()
  const failed = useLanguageError()
  const option = preferenceButtons(lang, setLang, "h-full px-2 font-semibold leading-none")
  return flow({
    inline: true, gap: 0, role: "group", "aria-label": "Language",
    className: "h-8 rounded-lg border bg-muted/60 p-0.5 text-[11px]",
  }, LANGS.map(([code, short, title]) => {
    if (failed !== code) return option(code, title, short)
    const message = t("languageLoadFailed")
    return option(code, title + " · " + message,
      <span role="alert" className="text-danger">{short}!<span className="sr-only"> {message}</span></span>)
  }))
}

type BadgeProps = { node: Node; compact?: boolean }
export function StatusBadge({ node, compact = false }: BadgeProps) {
  const { t, lang } = useI18n()
  if (isInMaintenance(node)) {
    return <span title={muteRemainingText(node.mute_until)} className="tnum inline-flex h-6 shrink-0 items-center gap-1 rounded-full bg-maint/14 px-2 text-[11px] leading-none font-medium text-maint ring-1 ring-inset ring-maint/30"><span className="text-[10px] leading-none">🛠️</span><span>{t("maint")}</span></span>
  }
  const up = node.online
  const dep = deployed(node)
  const fullZh = !compact && lang === "zh-CN"
  const text = up ? (fullZh && node.metrics ? `${t("online")} ${uptime(node.metrics.uptime)}` : t("online")) : dep ? (fullZh ? `${t("offline")} ${sinceSeen(node) >= 60 ? uptime(sinceSeen(node)) : "刚刚"}` : t("offline")) : t("pending")
  const cls = up ? "bg-online/10 text-online ring-online/25" : dep ? "bg-danger/10 text-danger ring-danger/25" : "bg-muted text-muted-foreground ring-border"
  const dot = up ? "bg-online dot-pulse" : dep ? "bg-danger" : "bg-muted-foreground/50"
  return <span className={cn("tnum inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full px-2 text-[11px] leading-none font-medium ring-1 ring-inset", cls)}><span className={cn("size-1.5 rounded-full", dot)} />{text}</span>
}

export type EdgePillItem = { key: string; label: string; title: string; tone: "danger" | "warn" | "ok" | "info" }

export function collectEdgePills(node: Node, compact = false): EdgePillItem[] {
  const pills: EdgePillItem[] = []
  if (node.net_diag === "ip_blocked") pills.push({ key: "diag-ip", label: translate("ipBlocked"), title: `${translate("ipBlocked")} (ICMP & TCP cross-border unreachable while agent/global ok)`, tone: "danger" })
  else if (node.net_diag === "port_blocked") pills.push({ key: "diag-port", label: translate("portBlocked"), title: `${translate("portBlocked")} (ICMP reachable, service TCP port blocked)`, tone: "warn" })
  if (node.rbl_hits?.length) pills.push({ key: "rbl", label: `RBL ×${node.rbl_hits.length}`, title: `RBL DNSBL: ${node.rbl_hits.join(", ")}`, tone: "danger" })

  const m = liveMetrics(node)
  if (!m) return pills
  const lab: { prio: number; pill: EdgePillItem }[] = []
  if (m.zfs?.length) {
    const states = m.zfs.map(poolState)
    const severity = { danger: 3, warn: 2, info: 1, ok: 0 }
    const worst = states.reduce((a, b) => severity[b.tone] > severity[a.tone] ? b : a)
    const title = m.zfs.map((z, i) => `zpool ${z.name}: ${states[i].label} (${pair(z.alloc, z.size)})`).join("\n")
    lab.push({ prio: worst.tone === "ok" ? 2 : 0, pill: {
      key: "zfs", label: compact && worst.tone === "ok" ? "ZFS" : `ZFS ${worst.label}`, title, tone: worst.tone,
    } })
  }
  if (m.ups?.status) {
    const st = m.ups.status.toUpperCase()
    const tone = upsTone(st)
    const chg = m.ups.charge_pct != null ? `${Math.round(m.ups.charge_pct)}%` : st
    const tip = [`UPS: ${m.ups.status}`, m.ups.charge_pct != null ? `${Math.round(m.ups.charge_pct)}%` : "", m.ups.power_w != null ? `${Math.round(m.ups.power_w)}W` : "", m.ups.runtime_secs != null ? `续航 ${Math.round(m.ups.runtime_secs / 60)}m` : ""].filter(Boolean).join(" · ")
    const label = tone === "warn" ? translate("upsOnBattery") : `UPS ${tone === "ok" ? chg : st}`
    lab.push({ prio: tone === "ok" ? 2 : 0, pill: { key: "ups", label, title: tip, tone } })
  }
  if (m.pve && m.pve.lxc_total + m.pve.qemu_total > 0) {
    lab.push({ prio: 1, pill: { key: "pve", label: `PVE ${m.pve.lxc_running + m.pve.qemu_running}/${m.pve.lxc_total + m.pve.qemu_total}`, title: `Proxmox VE: LXC ${m.pve.lxc_running}/${m.pve.lxc_total} · QEMU ${m.pve.qemu_running}/${m.pve.qemu_total}`, tone: "info" } })
  }
  lab.sort((a, b) => a.prio - b.prio)
  return [...pills, ...lab.slice(0, 2).map((x) => x.pill)]
}

export function EdgeTelemetryPills({ node, compact = false }: BadgeProps) {
  useI18n()
  const list = collectEdgePills(node, compact)
  if (!list.length) return null
  return <>{list.map((it) => <span key={it.key} title={it.title} className={cn("tnum inline-flex shrink-0 items-center gap-0.5 rounded px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", PILL_CLS[it.tone])}>{it.label}</span>)}</>
}

export function TempBadge({ temp }: { temp?: number | null }) {
  if (!(temp && temp > 0)) return null
  const tone = temp >= 80 ? "bg-danger/12 text-danger ring-danger/30" : temp >= 65 ? "bg-warn/12 text-warn ring-warn/30" : "bg-muted/80 text-muted-foreground ring-border/70"
  return <span title={`处理器温度 ${temp.toFixed(1)}°C`} className={cn("tnum inline-flex shrink-0 items-center rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", tone)}>{Math.round(temp)}°C</span>
}

export function WorkloadBadges({ node, compact = false }: BadgeProps) {
  const m = liveMetrics(node)
  if (m === null) return null
  const gpus = m.gpus ?? []
  const svcs = m.services ?? []
  const cTot = m.containers_total ?? m.containers?.length ?? 0
  const cRun = m.containers_running ?? m.containers?.filter((c) => c.state === "running").length ?? 0
  const hasC = cTot > 0 || m.containers_running !== undefined
  const ooms = m.oom_kills ?? 0
  if (!gpus.length && !hasC && !svcs.length && ooms <= 0) return null
  const badSvcs = svcs.filter((s) => !s.ok)
  const badges = (
    <>
      {ooms > 0 && <span title={`内核/容器自启动以来累计触发 ${ooms} 次 OOM Kill`} className="tnum inline-flex shrink-0 items-center gap-0.5 rounded bg-danger/14 px-1.5 py-0.5 text-[10px] font-semibold text-danger ring-1 ring-inset ring-danger/32">OOM ×{ooms}</span>}
      {svcs.length > 0 && (
        <Inline title={svcs.map((s) => `${s.ok ? "✓" : "✕"} ${s.name} (${s.target}): ${s.detail}`).join("\n")} numeric fixed className={cn("rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", badSvcs.length ? "bg-danger/14 font-semibold text-danger ring-danger/32" : "bg-online/11 text-online ring-online/25")}>
          <span>{badSvcs.length ? (compact ? `⚠${badSvcs.length}异常` : `${badSvcs.length} 服务异常`) : (compact ? `✓${svcs.length}` : `${svcs.length}/${svcs.length} 守护正常`)}</span>
        </Inline>
      )}
      {gpus.length > 0 && (
        <Inline title={gpus.map((g) => `${g.name}: ${g.util.toFixed(1)}% · ${Math.round(g.temp)}°C`).join("\n")} numeric fixed className="rounded bg-[oklch(0.62_0.20_300/0.13)] px-1.5 py-0.5 text-[10px] font-medium text-[oklch(0.48_0.19_300)] ring-1 ring-inset ring-[oklch(0.62_0.20_300/0.28)] dark:text-[oklch(0.78_0.16_300)]">
          <span>{gpus.length > 1 && !compact ? `${gpus.length}×GPU` : "GPU"}</span><span>{Math.round(Math.max(...gpus.map((g) => g.util)))}%</span>
        </Inline>
      )}
      {hasC && (
        <Inline title={`容器运行中 ${cRun} / 总计 ${cTot || cRun}`} numeric fixed gap={0.5} className={cn("rounded px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", cTot > 0 && cRun < cTot ? "bg-warn/14 text-warn ring-warn/30" : "bg-[oklch(0.68_0.14_205/0.13)] text-[oklch(0.46_0.13_210)] ring-[oklch(0.68_0.14_205/0.28)] dark:text-[oklch(0.78_0.13_205)]")}>
          <span className="text-[9px] leading-none">🐳</span><span>{cTot > 0 ? `${cRun}/${cTot}` : cRun}</span>
        </Inline>
      )}
    </>
  )
  return badges
}

export const carrierName = (c: string) => ISP_MAP[c.toUpperCase()] ?? c
export const routePillClass = (line: string) => ROUTE_CLS.find(([re]) => re.test(line))?.[1] ?? "bg-muted/85 text-foreground/85 ring-border"

export type IpNativeInfo = { kind: "native" | "non_native" | "domestic"; rirCountry: string; nodeCountry: string; label: string; shortLabel: string; detail: string }

export function ipNativeStatus(node: Pick<Node, "country" | "ip_rir_country">): IpNativeInfo | null {
  const geo = (node.country ?? "").trim().toUpperCase()
  if (geo === "CN") return { kind: "domestic", rirCountry: "CN", nodeCountry: "CN", label: "国内 IP · CN", shortLabel: "国内 IP", detail: "中国大陆国内服务器 IP" }
  const rir = (node.ip_rir_country ?? "").trim().toUpperCase()
  if (!CC_PAT.test(rir) || !CC_PAT.test(geo)) return null
  return rir === geo
    ? { kind: "native", rirCountry: rir, nodeCountry: geo, label: `原生 IP · ${geo}`, shortLabel: "原生 IP", detail: `WHOIS 注册地与当前节点地区一致 (${geo})，属于原生 IP` }
    : { kind: "non_native", rirCountry: rir, nodeCountry: geo, label: `非原生 IP · 注册 ${rir}`, shortLabel: `非原生 · ${rir}`, detail: `WHOIS 注册地 (${rir}) ≠ 当前地区 (${geo})，属于广播 / 非原生 IP` }
}

export function isCrossRegionUnlock(node: Pick<Node, "country">, u: Pick<UnlockInfo, "service" | "status" | "region">): boolean {
  if (u.status !== "ok" || u.service === "Bilibili 港澳台" || u.service === "Bahamut") return false
  const g = (node.country ?? "").trim().toUpperCase()
  const r = (u.region ?? "").trim().toUpperCase()
  return CC_PAT.test(g) && CC_PAT.test(r) && r !== g
}

export const hasDnsCrossRegionUnlock = (node: Pick<Node, "country">, unlocks?: UnlockInfo[]) => (unlocks ?? []).some((u) => isCrossRegionUnlock(node, u))

export function IpNativeBadge({ node, compact = false }: { node: Pick<Node, "country" | "ip_rir_country">; compact?: boolean }) {
  const status = ipNativeStatus(node)
  if (!status) return null
  const st = NATIVE_STYLE[status.kind]
  return inlineRow({
    title: status.detail,
    className: cn("rounded-full font-semibold ring-1 ring-inset", compact ? "px-1.5 py-px text-[10px]" : "px-2 py-0.5 text-[10.5px]", st.pill),
  },
    <span className={cn("size-1.5 shrink-0 rounded-full", st.dot)} />,
    compact ? status.shortLabel : status.label,
  )
}

export function unlockShortLabel(u: UnlockInfo): string {
  const en = getLang().startsWith("en")
  const name = SVC_SHORT[u.service] ?? (u.service === "Bilibili 港澳台" ? (en ? "Bilibili HKTW" : "B站港澳台") : u.service === "Bahamut" ? (en ? "Bahamut" : "动画疯") : u.service)
  return u.region ? `${name} ${u.region}` : name
}

export function RouteUnlockPills({ routes, unlocks, compact = false }: { routes?: RouteInfo[]; unlocks?: UnlockInfo[]; compact?: boolean }) {
  const rList = routes ?? []
  const uList = (unlocks ?? []).filter((u) => u.status === "ok" || u.status === "org")
  if (!rList.length && !uList.length) return null
  const rShow = rList.slice(0, compact ? 2 : 3)
  const uShow = uList.slice(0, compact ? 2 : 4)
  const extra = rList.length - rShow.length + (uList.length - uShow.length)
  return flow({ wrap: true, gap: 1 },
    rShow.map((r, i) => (
      <Inline key={`r-${r.carrier}-${i}`} title={`${carrierName(r.carrier)}回程: ${r.line} (${r.detail})${r.rtt_ms != null ? ` · ${r.rtt_ms}ms` : ""}`} numeric className={cn("rounded-md px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", routePillClass(r.line))}>
        {compact ? r.line : `${carrierName(r.carrier)} ${r.line}`}
      </Inline>
    )),
    uShow.map((u, i) => {
      const org = u.status === "org"
      return inlineRow({
        key: `u-${u.service}-${i}`,
        title: `${u.service}${u.region ? ` (${u.region})` : ""}: ${org ? "仅解锁自制剧" : "原生全量解锁"}`,
        gap: 0.5,
        className: cn("rounded-md px-1.5 py-0.5 text-[10px] font-medium ring-1 ring-inset", org ? "bg-warn/12 text-warn ring-warn/28" : "bg-[oklch(0.66_0.16_165/0.12)] text-[oklch(0.44_0.14_165)] ring-[oklch(0.66_0.16_165/0.26)] dark:text-[oklch(0.80_0.14_165)]"),
      },
        <span>{unlockShortLabel(u)}</span>,
        org && <span className="text-[9px] opacity-80">自制</span>,
      )
    }),
    extra > 0 && <span className="tnum text-[10px] text-muted-foreground">+{extra}</span>,
  )
}

type Remarks = Pick<Node, "public_remark" | "remark">
export const remarks = (node: Remarks) => splitRemarks(node.public_remark || node.remark)
export function RemarkPills({ node, max }: { node: Remarks; max?: number }) {
  const tags = remarks(node)
  return !tags.length ? null : (
    <Flow wrap gap={1}>
      {(max ? tags.slice(0, max) : tags).map((tag, i) => <span key={`${tag}-${i}`} title={tag} className="inline-flex max-w-44 truncate rounded-md bg-brand/8 px-1.5 py-0.5 text-[10px] font-medium text-brand ring-1 ring-inset ring-brand/18 dark:bg-brand/12 dark:ring-brand/25">{tag}</span>)}
      {max && tags.length > max && <span className="tnum text-[10px] text-muted-foreground">+{tags.length - max}</span>}
    </Flow>
  )
}

export const compactSignals = (node: Node, temp?: number) => <>
  <WorkloadBadges node={node} compact />
  <EdgeTelemetryPills node={node} compact />
  {temp && <TempBadge temp={temp} />}
</>

export const linkRates = (metrics: Node["metrics"]) => <>
  <span className="text-online">↓{metrics ? compactRate(metrics.net_rx) : "—"}</span>
  <span className="text-brand">↑{metrics ? compactRate(metrics.net_tx) : "—"}</span>
</>

export function BillingBadges({ node, targetCurrency, compact = false, showFreeBadge = false, fullRow = false }: { node: Node; targetCurrency: TargetCurrency; compact?: boolean; showFreeBadge?: boolean; fullRow?: boolean }) {
  useLiveRates()
  const { days, remaining: rem, monthly } = billingSnapshot(node, targetCurrency)
  const yearly = monthly * 12
  const paid = node.price > 0
  const tip = [paid ? `原价: ${money(node.price, node.currency)}/${cycleShort(node.billing_cycle)}` : "免费 / 未定价", yearly > 0 ? `折算年费: ${shortMoney(yearly, targetCurrency)}/年` : "", rem !== null && rem > 0 ? `剩余价值: ${shortMoney(rem, targetCurrency)}` : ""].filter(Boolean).join(" · ")

  const expEl = days === null
    ? <span title="长期有效 / 永不到期" className="inline-flex h-5 items-center rounded bg-muted/50 px-1.5 leading-none text-muted-foreground">{FOREVER}</span>
    : days < 0
      ? <span className="inline-flex h-5 items-center rounded bg-danger/12 px-1.5 leading-none font-medium text-danger ring-1 ring-inset ring-danger/25">已过期 {-days}天</span>
      : <span className={cn("inline-flex h-5 items-center rounded px-1.5 leading-none", days <= 7 ? "bg-warn/14 font-medium text-warn ring-1 ring-inset ring-warn/30" : "bg-muted/50 text-muted-foreground")}>{days === 0 ? "今日到期" : `${days}天`}</span>

  const priceEl = (fullRow || !compact) ? (paid ? <span className="inline-flex h-5 items-center rounded bg-muted/75 px-1.5 leading-none text-muted-foreground">{shortMoney(node.price, node.currency)}/{cycleShort(node.billing_cycle)}</span> : showFreeBadge ? <span className="inline-flex h-5 items-center rounded bg-muted/65 px-1.5 leading-none text-muted-foreground/85">免费</span> : null) : null
  const remEl = rem !== null && rem > 0 ? <span title={tip || `按当前周期剩余天数折算为 ${targetCurrency} 的剩余价值`} className="inline-flex h-5 items-center rounded bg-online/10 px-1.5 leading-none font-medium text-online ring-1 ring-inset ring-online/20">剩 {shortMoney(rem, targetCurrency)}</span> : null

  return fullRow
    ? <Flow split gap={1.5} className="tnum w-full text-[11px]" title={tip || undefined}><Flow wrap shrinkable gap={1}>{priceEl}{remEl}</Flow><div className="shrink-0">{expEl}</div></Flow>
    : <Flow wrap gap={1} className="tnum justify-end text-[11px]" title={tip || undefined}>{priceEl}{remEl}{expEl}</Flow>
}
