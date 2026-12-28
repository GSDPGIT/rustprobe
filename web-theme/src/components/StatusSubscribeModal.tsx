import { useCurrent, useEscape, useRef, useState } from "@/lib/lifetime"
import { cancelPushSubscription, checkedRegistration, readPushSubscription, type PushState } from "../../../web-shared/pushSubscription"
import { Action, Flow, Stack, Tiles, Tracks } from "@/components/Layout"
import { api, apiPost } from "@/lib/fleetClient"
import { IconBell, IconCheck, IconCopy, IconRss, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"

export type StatusSubscribeModalProps = { slug: string; pageId: number; pageTitle: string; rssUrl: string; onClose: () => void }

function decodeVapidKey(b64Url: string): Uint8Array<ArrayBuffer> {
  const padded = (b64Url + "=".repeat((4 - (b64Url.length % 4)) % 4)).replace(/-/g, "+").replace(/_/g, "/")
  const raw = atob(padded), bytes = new Uint8Array(new ArrayBuffer(raw.length))
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i)
  return bytes
}

const TABS = [["webhook", "Webhook"], ["webpush", "浏览器推送"], ["rss", "RSS 2.0"]] as const

export default function StatusSubscribeModal({ slug, pageId, pageTitle, rssUrl, onClose }: StatusSubscribeModalProps) {
  const [tab, setTab] = useState<"webhook" | "webpush" | "rss">("webhook"), [webhookUrl, setWebhookUrl] = useState("")
  const [busy, setBusy] = useState(false), [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null)
  const [copied, setCopied] = useState(false), [device, setDevice] = useState<PushState>("checking")
  const scope = `status:${slug}`
  const post = (path: string, body: unknown) => apiPost(path, Object.assign({}, body, { page_id: pageId }))
  const operationRef = useRef(false), revisionRef = useRef(0)
  const fullRssUrl = `${location.origin}${rssUrl}`
  const pushSupported = typeof window !== "undefined" && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window

  useEscape(onClose)

  async function refreshDevice() {
    const request = ++revisionRef.current
    setDevice("checking")
    setMsg(null)
    try {
      const current = await readPushSubscription(scope, post)
      if (request === revisionRef.current) setDevice(current)
    } catch {
      if (request !== revisionRef.current) return
      setDevice("unknown")
      setMsg({ ok: false, text: "未能确认当前设备的订阅状态，请重新检查。" })
    }
  }

  useCurrent(() => {
    if (!pushSupported || tab !== "webpush") return
    void refreshDevice()
    return () => { revisionRef.current++ }
  }, [pushSupported, slug, pageId, tab])

  function changeTab(next: typeof tab) {
    if (operationRef.current || next === tab) return
    revisionRef.current++
    setDevice("checking")
    setTab(next)
    setMsg(null)
  }

  const submitWebhook = async (event: Event) => {
    event.preventDefault()
    if (operationRef.current) return
    const target = webhookUrl.trim()
    if (!target.startsWith("https://")) return setMsg({ ok: false, text: "请输入以 https:// 开头的公网 Webhook 地址" })
    operationRef.current = true
    setBusy(true); setMsg(null)
    try {
      checkedRegistration(await post(`/status-pages/${encodeURIComponent(slug)}/subscribe`, { kind: "webhook", target }))
      setMsg({ ok: true, text: "已订阅提交的 Webhook 地址。状态页发布或更新故障事件时将自动推送。" })
      setWebhookUrl(value => value.trim() === target ? "" : value)
    } catch (err) { setMsg({ ok: false, text: (err as Error | null)?.message || "订阅失败，请稍后再试" }) }
    finally { operationRef.current = false; setBusy(false) }
  }

  const toggleWebPush = async () => {
    if (!pushSupported) return setMsg({ ok: false, text: "当前浏览器环境不支持 Web Push 锁屏推送（需 HTTPS 或 localhost）。" })
    if (operationRef.current || device === "checking") return
    if (device === "unknown") return refreshDevice()
    operationRef.current = true
    revisionRef.current++
    setBusy(true); setMsg(null)
    try {
      if (device) {
        await cancelPushSubscription(scope, device, post)
        setDevice(false)
        setMsg({ ok: true, text: "已取消此状态页推送。" })
        return
      }
      if ((await Notification.requestPermission()) !== "granted") return setMsg({ ok: false, text: "浏览器通知权限未开启，请在地址栏允许通知后重试。" })
      const keyRes = await api<{ public_key?: string; vapid_public_key?: string; key?: string }>("/webpush/vapid-public-key")
      const pubKey = (keyRes.public_key || keyRes.vapid_public_key || keyRes.key || "").trim()
      if (!pubKey) throw new Error("站点尚未启用 VAPID Web Push 公钥")
      if (!(await navigator.serviceWorker.getRegistration())) await navigator.serviceWorker.register("/sw.js")
      const reg = await navigator.serviceWorker.ready
      const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decodeVapidKey(pubKey) }))
      const { p256dh, auth } = sub.toJSON().keys ?? {}
      if (!sub.endpoint || !p256dh || !auth) throw new Error("当前设备订阅信息不完整，请重新检查订阅")
      checkedRegistration(await post("/webpush/subscribe", { scope, endpoint: sub.endpoint, keys: { p256dh, auth } }))
      setDevice({ endpoint: sub.endpoint, auth })
      setMsg({ ok: true, text: "浏览器锁屏推送已成功开启！发生服务事件时将第一时间提醒。" })
    } catch (err) {
      setDevice("unknown")
      setMsg({ ok: false, text: (err as Error | null)?.message || (device ? "取消订阅失败" : "开启 Web Push 失败") })
    } finally { operationRef.current = false; setBusy(false) }
  }

  const copyRss = async () => { try { await navigator.clipboard.writeText(fullRssUrl); setCopied(true); setTimeout(() => setCopied(false), 2000) } catch {} }

  const modal = (
    <Tracks role="dialog" aria-modal="true" aria-label="订阅服务状态通知" onClick={onClose} className="fixed inset-0 z-50 place-items-center bg-black/50 p-4 backdrop-blur-xs">
      <Stack onClick={(e) => e.stopPropagation()} className="surface w-full max-w-md p-5 shadow-xl">
        <Flow split align="start" gap={3}>
          <Stack space={0.5}><h3 className="flex items-center gap-2 text-sm font-semibold text-foreground"><IconBell className="size-4 text-brand" />订阅故障与维护通知</h3><p className="truncate text-xs text-muted-foreground">{pageTitle}</p></Stack>
          <Action onClick={onClose} className="rounded-lg p-1 text-muted-foreground hover:bg-muted hover:text-foreground"><IconX className="size-4" /></Action>
        </Flow>

        <Tiles columns={3} gap={1} className="rounded-lg bg-muted/70 p-1 text-xs">
          {TABS.map(([k, label]) => (
            <Action key={k} disabled={busy} onClick={() => changeTab(k)} className={cn("rounded-md py-1.5 font-medium transition-all", tab === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{label}</Action>
          ))}
        </Tiles>

        {tab === "webhook" && (
          <form onSubmit={submitWebhook} className="space-y-3 text-xs">
            <p className="leading-relaxed text-muted-foreground">填入飞书、钉钉、企业微信、Slack、Discord 或自定义 HTTPS Webhook 地址，状态页创建或更新事件时将自动投递 JSON 通知。</p>
            <input type="url" required value={webhookUrl} onInput={(e) => setWebhookUrl((e.target as HTMLInputElement).value)} placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..." className="h-9 w-full rounded-lg border bg-background px-3 text-xs text-foreground placeholder:text-muted-foreground focus:border-brand focus:outline-none" />
            <button type="submit" disabled={busy} className="w-full rounded-lg bg-primary py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50">{busy ? "正在验证并订阅…" : "立即订阅 Webhook"}</button></form>
        )}

        {tab === "webpush" && (
          <Stack space={3} className="text-xs">
            <p className="leading-relaxed text-muted-foreground">使用原生 W3C VAPID Web Push 标准订阅本状态页，无需保持网页打开即可接收系统级桌面/锁屏推送提醒。</p>
            <Action disabled={busy || (pushSupported && device === "checking")} onClick={() => void toggleWebPush()} className="inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-primary py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50">
              <IconBell className="size-3.5" />{busy ? "正在处理订阅…" : !pushSupported ? "检查浏览器支持" : device === "checking" ? "正在检查订阅…" : device === "unknown" ? "重新检查订阅" : device ? "取消此状态页推送" : "开启当前设备浏览器推送"}
            </Action>
          </Stack>
        )}

        {tab === "rss" && (
          <Stack space={3} className="text-xs">
            <p className="leading-relaxed text-muted-foreground">将以下 RSS 2.0 订阅源添加至 Feedly、Inoreader、NetNewsWire 或监控机器人：</p>
            <Flow gap={1.5}>
              <input type="text" readOnly value={fullRssUrl} className="h-9 min-w-0 flex-1 rounded-lg border bg-muted/40 px-2.5 font-mono text-[11px] text-foreground focus:outline-none" />
              <Action onClick={() => void copyRss()} className="inline-flex h-9 shrink-0 items-center gap-1 rounded-lg border bg-card px-3 font-medium text-foreground hover:bg-accent">
                {copied ? <IconCheck className="size-3.5 text-online" /> : <IconCopy className="size-3.5" />}{copied ? "已复制" : "复制"}
              </Action>
            </Flow>
            <a href={rssUrl} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1 text-brand underline"><IconRss className="size-3.5" />在新标签页打开 RSS XML</a>
          </Stack>
        )}

        {msg && <div role="status" className={cn("rounded-lg border px-3 py-2 text-xs", msg.ok ? "border-online/30 bg-online/10 text-online" : "border-danger/30 bg-danger/10 text-danger")}>{msg.text}</div>}
      </Stack>
    </Tracks>
  )
  return modal
}
