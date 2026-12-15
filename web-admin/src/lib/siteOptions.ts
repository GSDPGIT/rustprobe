import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"
import { useResource } from "./useCollection.ts"
import { api } from "./controlClient.ts"

type SettingValue = string | boolean | number | string[]
export type Settings = Record<string, SettingValue>

function threshold<K extends string>(key: K, label: string, max: number, caption: string,
  hint: string, fallback = 0, min = 0) {
  return { key, label, caption, hint, min, max, fallback: String(fallback) }
}

export const NOTIFY_BASE_RULES = [
  threshold("notify_grace", "离线宽限期", 30, "离线宽限期（分钟）",
    "断开超过这么久才算离线，1–30", 3, 1),
  threshold("notify_traffic", "流量提醒", 100, "流量提醒（%）",
    "本期用量达到该比例和 100% 时各提醒一次，填 0 关闭", 80),
  threshold("notify_expiry", "到期提醒", 365, "到期提醒（天）",
    "每天 9 点汇总这么多天内到期的节点，自动续期时也提醒，填 0 关闭", 7),
]

export const NOTIFY_RESOURCE_RULES = [
  threshold("notify_cpu", "CPU 高负载阈值", 100, "CPU 持续高负载阈值（%）",
    "0–100，持续超限触发告警，填 0 关闭（推荐 90）"),
  threshold("notify_mem", "内存高占用阈值", 100, "内存高占用阈值（%）",
    "0–100，已用内存达到该比例时告警，填 0 关闭（推荐 90）"),
  threshold("notify_disk", "磁盘满载阈值", 100, "总盘 / 单分区满载阈值（%）",
    "0–100，总磁盘或任一挂载分区超限告警，填 0 关闭（推荐 90）"),
  threshold("notify_loss", "探测丢包率阈值", 100, "探测丢包率阈值（%）",
    "0–100，TCP / ICMP / HTTP 拨测丢包率超限告警，填 0 关闭"),
  threshold("notify_loss_mins", "丢包防抖时长", 30, "丢包持续防抖（分钟）",
    "0–30，填 0 默认 90 秒 / 3 次连续确认，填 2–15 分钟可有效过滤短时波动"),
  threshold("notify_metric_mins", "负载防抖时长", 30, "CPU / 内存 / 磁盘防抖（分钟）",
    "0–30，填 0 默认 90 秒 / 3 次连续确认，避免瞬时飙高误报"),
  threshold("notify_cert", "HTTPS 证书到期预警", 365, "HTTPS 证书到期预警（天）",
    "0–365，SSL 证书剩余天数不足时提醒，默认 14，填 0 关闭", 14),
]

export type ThresholdRule = (typeof NOTIFY_BASE_RULES | typeof NOTIFY_RESOURCE_RULES)[number]
export type ThresholdKey = ThresholdRule["key"]
export type NotifySettingKey = ThresholdKey | "notify_login" | "notify_container" | "notify_smart"
  | "notify_service" | "notify_oom" | "notify_ssh" | "notify_rbl" | "notify_domain" | "notify_push" | "notify_homelab"

type CheckedPatch = { ok: true; patch: Record<string, string>; error?: undefined }
  | { ok: false; error: string; patch?: undefined }

export function normalizeNotifyPatch<R extends ThresholdRule>(
  rules: readonly R[],
  read: (key: R["key"], fallback: string) => string,
): CheckedPatch {
  const values: Record<string, string> = {}
  for (const { key, min, max, fallback, label } of rules) {
    const n = Number(read(key, fallback).trim() || (min ? fallback : "0"))
    if (!Number.isInteger(n) || n < min || n > max) {
      return { ok: false, error: `「${label}」需填写 ${min}–${max} 之间的整数` }
    }
    values[key] = String(n)
  }
  return { ok: true, patch: values }
}

export function notificationSelection(
  nodes: readonly { id: number; notify?: boolean | number }[],
  changes: ReadonlyMap<number, boolean>,
) {
  const chosen = new Set<number>()
  const onIds: number[] = []
  const offIds: number[] = []
  let enabled = 0
  for (const node of nodes) {
    const saved = Boolean(node.notify)
    if (saved) enabled++
    const active = changes.get(node.id) ?? saved
    if (active) chosen.add(node.id)
    if (active !== saved) (active ? onIds : offIds).push(node.id)
  }
  return { chosen, enabled, onIds, offIds }
}

function zoneList(value?: SettingValue) {
  return Array.isArray(value) ? value : []
}

export const zonesOf = (s: Settings | null) => zoneList(s?.timezones)
export const unresolvedOf = (s: Settings | null) => zoneList(s?.timezones_unresolved)

const loadSettings = () => api<Settings>("/settings")
const reportFailure = (err: Error) => toast.error(err.message)

const DERIVED_KEYS = [
  "your_address", "timezone_offset", "backup_last_at", "backup_last_success_at",
  "backup_last_status", "backup_last_filename", "backup_last_sha256", "backup_last_target",
] as const

export function useSettings(quiet = false, enabled = true) {
  const { data, replace: setData, refresh: reload, error } = useResource(loadSettings, enabled)
  useEffect(() => { if (error && !quiet) reportFailure(error) }, [error, quiet])

  const set = (key: string, val: string) => setData((prev) => ({ ...(prev ?? {}), [key]: val }))

  const save = async (patch: Record<string, string>, notice = "已保存") => {
    let persisted = false
    try {
      await api("/settings", { method: "PUT", body: JSON.stringify(patch) })
      persisted = true
      toast.success(notice)
      const latest = await loadSettings()
      const keys = [...Object.keys(patch), ...DERIVED_KEYS, ...Object.keys(latest).filter(k => k.endsWith("_set"))]
      const updated = Object.fromEntries(keys.map(k => [k, latest[k]]))
      setData(current => ({ ...current, ...updated }))
    } catch (failure) {
      reportFailure(failure as Error)
    }
    return persisted
  }

  // Bind the read and write sides together. A stored secret is only a
  // placeholder; it must never enter the editable value.
  const get = (key: string, fallback = "") => String(data?.[key] ?? fallback)
  const text = (key: string, fallback?: string) => ({
    value: get(key, fallback),
    onValue: (value: string) => set(key, value),
  })
  const secret = (key: string, placeholder = "", storedKey = `${key}_set`) => {
    const stored = data?.[storedKey]
    return {
      ...text(key),
      type: "password",
      autoComplete: "off",
      hint: stored ? "已设置，留空不变" : "未设置",
      placeholder: stored ? "••••••••" : placeholder,
    }
  }
  return { s: data, reload, set, save, get, text, secret }
}

// The fleet header and registration countdown share a single initial
// settings read. No request or key is cached outside this mounted page.
const seconds = () => Math.floor(Date.now() / 1000)

export function useFleetSettings(enabled: boolean) {
  const [settings, setSettings] = useState<Settings | null>(null)
  const [registrationWindow, setWindow] = useState({ key: "", until: 0 })
  const [now, setNow] = useState(seconds)
  const revision = useRef(0)
  const accept = useCallback((cfg: Settings) => {
    const at = seconds()
    setNow(at)
    setWindow({ key: String(cfg.register_key ?? ""), until: at + Number(cfg.register_left ?? 0) })
  }, [])
  const sync = useCallback(() => {
    if (!enabled) return
    const ticket = ++revision.current
    void loadSettings().then(data => {
      if (ticket !== revision.current) return
      setSettings(data)
      accept(data)
    }).catch(() => {})
    return () => { revision.current++ }
  }, [enabled, accept])
  useEffect(sync, [sync])

  const left = enabled && registrationWindow.key ? Math.max(0, registrationWindow.until - now) : 0
  const running = left > 0
  useEffect(() => {
    if (!running) return
    let timer: ReturnType<typeof setInterval> | undefined
    const tick = () => setNow(seconds())
    const update = () => {
      clearInterval(timer)
      if (document.visibilityState === "visible") {
        tick()
        timer = setInterval(tick, 1000)
      }
    }
    update()
    document.addEventListener("visibilitychange", update)
    return () => {
      clearInterval(timer)
      document.removeEventListener("visibilitychange", update)
    }
  }, [running])

  async function change(method: "POST" | "DELETE") {
    try {
      const data = await api<Settings>("/register-window", { method })
      revision.current++
      accept(method === "POST" ? data : {})
      if (method === "DELETE") toast.success("注册窗口已关闭")
    } catch (failure) { reportFailure(failure as Error) }
  }
  const registration = { key: enabled ? registrationWindow.key : "", left, sync, open: () => change("POST"), close: () => change("DELETE") }
  return { settings: enabled ? settings : null, registration }
}

export type Registration = ReturnType<typeof useFleetSettings>["registration"]
