import { useEffect, useState } from "react"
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
  min: number
  max: number
  fallback: string
}

export const NOTIFY_BASE_RULES: ThresholdRule<"notify_grace" | "notify_traffic" | "notify_expiry">[] = [
  { key: "notify_grace", label: "离线宽限期", min: 1, max: 30, fallback: "3" },
  { key: "notify_traffic", label: "流量提醒", min: 0, max: 100, fallback: "80" },
  { key: "notify_expiry", label: "到期提醒", min: 0, max: 365, fallback: "7" },
]

export const NOTIFY_RESOURCE_RULES: ThresholdRule<
  "notify_cpu" | "notify_mem" | "notify_disk" | "notify_loss" | "notify_loss_mins" | "notify_metric_mins" | "notify_cert"
>[] = [
  { key: "notify_cpu", label: "CPU 高负载阈值", min: 0, max: 100, fallback: "0" },
  { key: "notify_mem", label: "内存高占用阈值", min: 0, max: 100, fallback: "0" },
  { key: "notify_disk", label: "磁盘满载阈值", min: 0, max: 100, fallback: "0" },
  { key: "notify_loss", label: "探测丢包率阈值", min: 0, max: 100, fallback: "0" },
  { key: "notify_loss_mins", label: "丢包防抖时长", min: 0, max: 30, fallback: "0" },
  { key: "notify_metric_mins", label: "负载防抖时长", min: 0, max: 30, fallback: "0" },
  { key: "notify_cert", label: "HTTPS 证书到期预警", min: 0, max: 365, fallback: "14" },
]

export function normalizeNotifyPatch<K extends ThresholdKey>(
  rules: ThresholdRule<K>[],
  read: (key: K) => string,
): { ok: true; patch: Record<string, string>; error?: undefined } | { ok: false; patch?: undefined; error: string } {
  const patch: Record<string, string> = {}
  for (const r of rules) {
    const trimmed = read(r.key).trim()
    const raw = trimmed || (r.min === 0 ? "0" : r.fallback)
    const parsed = Number(raw)
    if (!Number.isInteger(parsed) || parsed < r.min || parsed > r.max) {
      return { ok: false, error: `「${r.label}」需填写 ${r.min}–${r.max} 之间的整数` }
    }
    patch[r.key] = String(parsed)
  }
  return { ok: true, patch }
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

  const reload = () =>
    api<Settings>("/settings")
      .then(setData)
      .catch((err: Error) => {
        if (!quiet) toast.error(err.message)
      })

  useEffect(() => {
    if (!enabled) return
    void api<Settings>("/settings")
      .then(setData)
      .catch((err: Error) => {
        if (!quiet) toast.error(err.message)
      })
  }, [quiet, enabled])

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

  return { s: data, reload, set, save }
}
