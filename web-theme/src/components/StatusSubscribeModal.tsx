import { Row, Split, Stack, Tiles } from "@/components/Layout"
import { useEffect, useState } from "preact/hooks"
import { api, apiPost } from "@/lib/fleetClient"
import { IconBell, IconCheck, IconCopy, IconRss, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"

export type StatusSubscribeModalProps = { slug: string; pageTitle: string; rssUrl: string; onClose: () => void }

function decodeVapidKey(b64Url: string): Uint8Array<ArrayBuffer> {
  const padded = (b64Url + "=".repeat((4 - (b64Url.length % 4)) % 4)).replace(/-/g, "+").replace(/_/g, "/")
  const raw = atob(padded), out = new Uint8Array(new ArrayBuffer(raw.length))
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i)
  return out
}

const TABS = [["webhook", "Webhook"], ["webpush", "浏览器推送"], ["rss", "RSS 2.0"]] as const

export function StatusSubscribeModal({ slug, pageTitle, rssUrl, onClose }: StatusSubscribeModalProps) {
  const [tab, setTab] = useState<"webhook" | "webpush" | "rss">("webhook"), [webhookUrl, setWebhookUrl] = useState("")
  const [busy, setBusy] = useState(false), [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null)
  const [copied, setCopied] = useState(false), [pushActive, setPushActive] = useState(false)
  const fullRssUrl = `${location.origin}${rssUrl}`
  const pushSupported = typeof window !== "undefined" && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose() }
    addEventListener("keydown", onKey); return () => removeEventListener("keydown", onKey)
  }, [onClose])

  useEffect(() => {
    if (!pushSupported || tab !== "webpush") return
    let cancelled = false
    setPushActive(false)
    navigator.serviceWorker.getRegistration().then((r) => r?.pushManager.getSubscription()).then(async (sub) => {
      const auth = sub?.toJSON().keys?.auth
      if (!sub || !auth) return
      const { active } = await apiPost<{ active: boolean }>("/webpush/subscription", { scope: `status:${slug}`, endpoint: sub.endpoint, auth })
      if (!cancelled) setPushActive(active)
    }).catch(() => {})
    return () => { cancelled = true }
  }, [pushSupported, slug, tab])

  const submitWebhook = async (e: Event) => {
    e.preventDefault()
    const target = webhookUrl.trim()
    if (!target.startsWith("https://")) return setMsg({ ok: false, text: "请输入以 https:// 开头的公网 Webhook 地址" })
    setBusy(true); setMsg(null)
    try {
      await apiPost(`/status-pages/${encodeURIComponent(slug)}/subscribe`, { kind: "webhook", target })
      setMsg({ ok: true, text: "Webhook 订阅成功！状态页发布或更新故障事件时将自动推送。" }); setWebhookUrl("")
    } catch (err) { setMsg({ ok: false, text: (err as Error).message || "订阅失败，请稍后再试" }) } finally { setBusy(false) }
  }

  const toggleWebPush = async () => {
    if (!pushSupported) return setMsg({ ok: false, text: "当前浏览器环境不支持 Web Push 锁屏推送（需 HTTPS 或 localhost）。" })
    setBusy(true); setMsg(null)
    try {
      if (pushActive) {
        const sub = await (await navigator.serviceWorker.getRegistration())?.pushManager.getSubscription()
        const auth = sub?.toJSON().keys?.auth
        if (sub && auth) await apiPost("/webpush/subscription", { scope: `status:${slug}`, endpoint: sub.endpoint, auth, cancel: true })
        setPushActive(false); return
      }
      if ((await Notification.requestPermission()) !== "granted") return setMsg({ ok: false, text: "浏览器通知权限未开启，请在地址栏允许通知后重试。" })
      const keyRes = await api<{ public_key?: string; vapid_public_key?: string; key?: string }>("/webpush/vapid-public-key")
      const pubKey = (keyRes.public_key || keyRes.vapid_public_key || keyRes.key || "").trim()
      if (!pubKey) throw new Error("站点尚未启用 VAPID Web Push 公钥")
      if (!(await navigator.serviceWorker.getRegistration())) await navigator.serviceWorker.register("/sw.js")
      const reg = await navigator.serviceWorker.ready
      const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decodeVapidKey(pubKey) }))
      const raw = sub.toJSON()
      await apiPost("/webpush/subscribe", { scope: `status:${slug}`, endpoint: raw.endpoint ?? sub.endpoint, keys: { p256dh: raw.keys?.p256dh ?? "", auth: raw.keys?.auth ?? "" } })
      setPushActive(true); setMsg({ ok: true, text: "浏览器锁屏推送已成功开启！发生服务事件时将第一时间提醒。" })
    } catch (err) { setMsg({ ok: false, text: (err as Error).message || (pushActive ? "取消订阅失败" : "开启 Web Push 失败") }) } finally { setBusy(false) }
  }

  const copyRss = async () => { try { await navigator.clipboard.writeText(fullRssUrl); setCopied(true); setTimeout(() => setCopied(false), 2000) } catch {} }

  return (
    <div role="dialog" aria-modal="true" aria-label="订阅服务状态通知" onClick={onClose} className="fixed inset-0 z-50 grid place-items-center bg-black/50 p-4 backdrop-blur-xs">
      <Stack onClick={(e) => e.stopPropagation()} className="surface w-full max-w-md p-5 shadow-xl">
        <Split align="start" gap={3}>
          <Stack space={0.5}><h3 className="flex items-center gap-2 text-sm font-semibold text-foreground"><IconBell className="size-4 text-brand" />订阅故障与维护通知</h3><p className="truncate text-xs text-muted-foreground">{pageTitle}</p></Stack>
          <button type="button" onClick={onClose} className="rounded-lg p-1 text-muted-foreground hover:bg-muted hover:text-foreground"><IconX className="size-4" /></button>
        </Split>

        <Tiles columns={3} gap={1} className="rounded-lg bg-muted/70 p-1 text-xs">
          {TABS.map(([k, label]) => (
            <button key={k} type="button" onClick={() => { setTab(k); setMsg(null) }} className={cn("rounded-md py-1.5 font-medium transition-all", tab === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{label}</button>
          ))}
        </Tiles>

        {tab === "webhook" && (
          <form onSubmit={submitWebhook} className="space-y-3 text-xs">
            <p className="leading-relaxed text-muted-foreground">填入飞书、钉钉、企业微信、Slack、Discord 或自定义 HTTPS Webhook 地址，状态页创建或更新事件时将自动投递 JSON 通知。</p>
            <input type="url" required value={webhookUrl} onInput={(e) => setWebhookUrl((e.target as HTMLInputElement).value)} placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..." className="h-9 w-full rounded-lg border bg-background px-3 text-xs text-foreground placeholder:text-muted-foreground focus:border-brand focus:outline-none" />
            <button type="submit" disabled={busy} className="w-full rounded-lg bg-primary py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50">{busy ? "正在验证并订阅…" : "立即订阅 Webhook"}</button>
          </form>
        )}

        {tab === "webpush" && (
          <Stack space={3} className="text-xs">
            <p className="leading-relaxed text-muted-foreground">使用原生 W3C VAPID Web Push 标准订阅本状态页，无需保持网页打开即可接收系统级桌面/锁屏推送提醒。</p>
            <button type="button" disabled={busy} onClick={() => void toggleWebPush()} className="inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-primary py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50">
              <IconBell className="size-3.5" />{busy ? "正在处理订阅…" : pushActive ? "取消此状态页推送" : "开启当前设备浏览器推送"}
            </button>
          </Stack>
        )}

        {tab === "rss" && (
          <Stack space={3} className="text-xs">
            <p className="leading-relaxed text-muted-foreground">将以下 RSS 2.0 订阅源添加至 Feedly、Inoreader、NetNewsWire 或监控机器人：</p>
            <Row gap={1.5}>
              <input type="text" readOnly value={fullRssUrl} className="h-9 min-w-0 flex-1 rounded-lg border bg-muted/40 px-2.5 font-mono text-[11px] text-foreground focus:outline-none" />
              <button type="button" onClick={() => void copyRss()} className="inline-flex h-9 shrink-0 items-center gap-1 rounded-lg border bg-card px-3 font-medium text-foreground hover:bg-accent">
                {copied ? <IconCheck className="size-3.5 text-online" /> : <IconCopy className="size-3.5" />}{copied ? "已复制" : "复制"}
              </button>
            </Row>
            <a href={rssUrl} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1 text-brand underline"><IconRss className="size-3.5" />在新标签页打开 RSS XML</a>
          </Stack>
        )}

        {msg && <div role="status" className={cn("rounded-lg border px-3 py-2 text-xs", msg.ok ? "border-online/30 bg-online/10 text-online" : "border-danger/30 bg-danger/10 text-danger")}>{msg.text}</div>}
      </Stack>
    </div>
  )
}
