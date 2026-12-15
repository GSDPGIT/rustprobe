import { useCallback, useEffect, useState } from "react"
import { toast } from "sonner"
import { api } from "./controlClient.ts"

export type Settings = Record<string, string | boolean | number | string[]>

export type NotifySettingKey =
  | "notify_grace" | "notify_traffic" | "notify_expiry" | "notify_login"
  | "notify_cpu" | "notify_mem" | "notify_disk" | "notify_loss"
  | "notify_loss_mins" | "notify_metric_mins" | "notify_cert"
  | "notify_container" | "notify_smart" | "notify_service" | "notify_oom"
  | "notify_ssh" | "notify_rbl" | "notify_domain" | "notify_push" | "notify_homelab"

export type ThresholdKey =
  | "notify_grace" | "notify_traffic" | "notify_expiry"
  | "notify_cpu" | "notify_mem" | "notify_disk" | "notify_loss"
  | "notify_loss_mins" | "notify_metric_mins" | "notify_cert"

export interface ThresholdRule<K extends ThresholdKey = ThresholdKey> {
  key: K
  label: string
  caption: string
  hint: string
  min: number
  max: number
  fallback: string
}

export const NOTIFY_BASE_RULES: ThresholdRule<"notify_grace" | "notify_traffic" | "notify_expiry">[] = [
  {
    key: "notify_grace", label: "离线宽限期", min: 1, max: 30, fallback: "3",
    caption: "离线宽限期（分钟）", hint: "断开超过这么久才算离线，1–30",
  },
  {
    key: "notify_traffic", label: "流量提醒", min: 0, max: 100, fallback: "80",
    caption: "流量提醒（%）", hint: "本期用量达到该比例和 100% 时各提醒一次，填 0 关闭",
  },
  {
    key: "notify_expiry", label: "到期提醒", min: 0, max: 365, fallback: "7",
    caption: "到期提醒（天）", hint: "每天 9 点汇总这么多天内到期的节点，自动续期时也提醒，填 0 关闭",
  },
]

export const NOTIFY_RESOURCE_RULES: ThresholdRule<
  "notify_cpu" | "notify_mem" | "notify_disk" | "notify_loss" | "notify_loss_mins" | "notify_metric_mins" | "notify_cert"
>[] = [
  {
    key: "notify_cpu", label: "CPU 高负载阈值", min: 0, max: 100, fallback: "0",
    caption: "CPU 持续高负载阈值（%）", hint: "0–100，持续超限触发告警，填 0 关闭（推荐 90）",
  },
  {
    key: "notify_mem", label: "内存高占用阈值", min: 0, max: 100, fallback: "0",
    caption: "内存高占用阈值（%）", hint: "0–100，已用内存达到该比例时告警，填 0 关闭（推荐 90）",
  },
  {
    key: "notify_disk", label: "磁盘满载阈值", min: 0, max: 100, fallback: "0",
    caption: "总盘 / 单分区满载阈值（%）", hint: "0–100，总磁盘或任一挂载分区超限告警，填 0 关闭（推荐 90）",
  },
  {
    key: "notify_loss", label: "探测丢包率阈值", min: 0, max: 100, fallback: "0",
    caption: "探测丢包率阈值（%）", hint: "0–100，TCP / ICMP / HTTP 拨测丢包率超限告警，填 0 关闭",
  },
  {
    key: "notify_loss_mins", label: "丢包防抖时长", min: 0, max: 30, fallback: "0",
    caption: "丢包持续防抖（分钟）", hint: "0–30，填 0 默认 90 秒 / 3 次连续确认，填 2–15 分钟可有效过滤短时波动",
  },
  {
    key: "notify_metric_mins", label: "负载防抖时长", min: 0, max: 30, fallback: "0",
    caption: "CPU / 内存 / 磁盘防抖（分钟）", hint: "0–30，填 0 默认 90 秒 / 3 次连续确认，避免瞬时飙高误报",
  },
  {
    key: "notify_cert", label: "HTTPS 证书到期预警", min: 0, max: 365, fallback: "14",
    caption: "HTTPS 证书到期预警（天）", hint: "0–365，SSL 证书剩余天数不足时提醒，默认 14，填 0 关闭",
  },
]

export function normalizeNotifyPatch<K extends ThresholdKey>(
  rules: ThresholdRule<K>[],
  read: (key: K, fallback: string) => string,
): { ok: true; patch: Record<string, string>; error?: undefined } | { ok: false; patch?: undefined; error: string } {
  const patch: Record<string, string> = {}
  for (const r of rules) {
    const trimmed = read(r.key, r.fallback).trim()
    const raw = trimmed || (r.min === 0 ? "0" : r.fallback)
    const parsed = Number(raw)
    if (!Number.isInteger(parsed) || parsed < r.min || parsed > r.max) {
      return { ok: false, error: `「${r.label}」需填写 ${r.min}–${r.max} 之间的整数` }
    }
    patch[r.key] = String(parsed)
  }
  return { ok: true, patch }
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

export const zonesOf = (s: Settings | null): string[] => (Array.isArray(s?.timezones) ? s.timezones : [])
export const unresolvedOf = (s: Settings | null): string[] =>
  Array.isArray(s?.timezones_unresolved) ? s.timezones_unresolved : []

const DERIVED_KEYS = [
  "your_address", "timezone_offset", "backup_last_at", "backup_last_success_at",
  "backup_last_status", "backup_last_filename", "backup_last_sha256", "backup_last_target",
] as const

export function useSettings(quiet = false, enabled = true) {
  const [data, setData] = useState<Settings | null>(null)

  const reload = useCallback(() => api<Settings>("/settings")
    .then(setData)
    .catch((err: Error) => {
      if (!quiet) toast.error(err.message)
    }), [quiet])

  useEffect(() => {
    if (enabled) void reload()
  }, [reload, enabled])

  const set = (key: string, val: string) => setData((prev) => ({ ...(prev ?? {}), [key]: val }))

  const save = async (patch: Record<string, string>, notice = "已保存") => {
    try {
      await api("/settings", { method: "PUT", body: JSON.stringify(patch) })
    } catch (err) {
      toast.error((err as Error).message)
      return false
    }
    toast.success(notice)
    try {
      const latest = await api<Settings>("/settings")
      setData((prev) => {
        const merged: Settings = { ...prev }
        for (const k of [...Object.keys(patch), ...DERIVED_KEYS]) merged[k] = latest[k]
        for (const [k, v] of Object.entries(latest)) if (k.endsWith("_set")) merged[k] = v
        return merged
      })
    } catch (err) {
      toast.error((err as Error).message)
    }
    return true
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
