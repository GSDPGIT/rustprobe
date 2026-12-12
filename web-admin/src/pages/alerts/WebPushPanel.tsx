import { useCallback, useEffect, useState } from "react"
import { BellRing, Send } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold } from "@/components/common"
import { Badge, Button, Row } from "@/components/ui"
import { api, getVapidPublicKey, subscribeWebPush, testWebPush } from "@/lib/api"
import { fromBase64Url } from "@/lib/webauthn"

export function WebPushFold() {
  const supported = typeof window !== "undefined" && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window
  const [active, setActive] = useState(false), [subBusy, setSubBusy] = useState(false), [testBusy, setTestBusy] = useState(false)

  const syncStatus = useCallback(() => {
    if (!supported) return
    navigator.serviceWorker.getRegistration().then((r) => r?.pushManager.getSubscription()).then(async (sub) => {
      const auth = sub?.toJSON().keys?.auth
      if (!sub || !auth) return setActive(false)
      setActive((await api<{ active: boolean }>("/webpush/subscription", { method: "POST", body: JSON.stringify({ scope: "admin", endpoint: sub.endpoint, auth }) })).active)
    }).catch(() => {})
  }, [supported])
  useEffect(() => { syncStatus() }, [syncStatus])

  async function enablePush() {
    if (!supported) return void toast.error("当前浏览器或非 HTTPS 环境不支持 Web Push 原生推送")
    setSubBusy(true)
    try {
      if ((await Notification.requestPermission()) !== "granted") return void toast.error("未授予系统通知权限，请在浏览器地址栏允许通知后重试")
      await navigator.serviceWorker.register("/sw.js")
      const reg = await navigator.serviceWorker.ready, { public_key } = await getVapidPublicKey()
      if (!public_key) return void toast.error("Hub 未返回有效的 VAPID 公钥")
      const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: fromBase64Url(public_key) }))
      const { p256dh = "", auth = "" } = sub.toJSON().keys ?? {}
      if (!p256dh || !auth) return void toast.error("浏览器生成的推送密钥不完整")
      await subscribeWebPush({ scope: "admin", endpoint: sub.endpoint, keys: { p256dh, auth } })
      setActive(true); toast.success("已开启此设备的浏览器原生 Web Push 锁屏推送")
    } catch (err) { toast.error((err as Error).message || "订阅 Web Push 失败") } finally { setSubBusy(false) }
  }

  async function cancelPush() {
    setSubBusy(true)
    try {
      const sub = await (await navigator.serviceWorker.getRegistration())?.pushManager.getSubscription(), auth = sub?.toJSON().keys?.auth
      if (sub && auth) await api("/webpush/subscription", { method: "POST", body: JSON.stringify({ scope: "admin", endpoint: sub.endpoint, auth, cancel: true }) })
      setActive(false)
    } catch (err) { toast.error((err as Error).message) } finally { setSubBusy(false) }
  }

  async function sendTest() {
    setTestBusy(true)
    try { const r = await testWebPush(); toast.success(typeof r.sent === "number" ? `测试锁屏通知已发送（投递 ${r.sent} 台已订阅设备）` : "测试锁屏通知已发出") }
    catch (err) { toast.error((err as Error).message) } finally { setTestBusy(false) }
  }

  return (
    <AdvancedFold title="浏览器原生 Web Push 锁屏推送" summary="基于标准 VAPID 协议与 PWA Service Worker，无需安装第三方 App 即可在桌面及 iOS 主屏幕锁屏接收告警" onOpen={syncStatus}
      badge={<Badge variant={active ? "secondary" : "outline"} className="font-normal">{active ? "本机已订阅" : "本机未订阅"}</Badge>}>
      {supported ? (
        <Row wrap split gap={3}>
          <p className="flex items-center gap-1.5 text-xs leading-relaxed text-muted-foreground"><BellRing className="size-3.5 shrink-0" /><span>iOS Safari 请先「添加到主屏幕」后打开订阅；macOS / Windows / Android 现代浏览器可直接一键开启。</span></p>
          <Row wrap>
            <Button size="sm" disabled={subBusy} onClick={enablePush}><BellRing className="size-3.5" />{subBusy ? "正在请求浏览器授权…" : active ? "重新同步本机订阅" : "一键开启此设备锁屏推送"}</Button>
            {active && <Button size="sm" variant="ghost" disabled={subBusy} onClick={cancelPush}>取消管理告警订阅</Button>}
            <Button size="sm" variant="secondary" disabled={testBusy} onClick={sendTest}><Send className="size-3.5" /> {testBusy ? "推送中…" : "发送测试锁屏通知"}</Button>
          </Row>
        </Row>
      ) : <p className="text-xs text-muted-foreground">当前环境不支持 Web Push API，请通过 HTTPS 域名或 localhost 访问后台（iOS 需添加到主屏幕以 PWA 运行）。</p>}
    </AdvancedFold>
  )
}
