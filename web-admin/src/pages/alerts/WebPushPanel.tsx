import { savedNotice, showFailure, useCallback, useDialogSave, useEffect, useRef, useState } from "@/lib/editor"
import { cancelPushSubscription, readPushSubscription, type PushState } from "../../../../web-shared/pushSubscription"
import { Badge, Button, Flow } from "@/components/ui"
import { BellRing, Send } from "lucide-react"
import { foldSection } from "@/components/FieldKit"
import { api, getVapidPublicKey, subscribeWebPush, testWebPush } from "@/lib/controlClient"
import { fromBase64Url } from "@/lib/webauthn"

const post = (path: string, body: unknown) => api(path, { method: "POST", body: JSON.stringify(body) })

export function WebPushFold() {
  const supported = typeof window !== "undefined" && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window
  const [device, setDevice] = useState<PushState>("checking")
  const active = typeof device === "object" ? device : null
  const revisionRef = useRef(0), writingRef = useRef(false), testingRef = useRef(false)
  const [subBusy, changeSubscription] = useDialogSave()
  const [testBusy, runTest] = useDialogSave()

  const syncStatus = useCallback(() => {
    if (!supported || writingRef.current) return
    const id = ++revisionRef.current
    setDevice("checking")
    readPushSubscription("admin", post).then(result => {
      if (id === revisionRef.current) setDevice(result)
    }).catch(() => { if (id === revisionRef.current) setDevice("unknown") })
    return () => { revisionRef.current++ }
  }, [supported])
  useEffect(syncStatus, [syncStatus])

  function save(action: () => Promise<void>) {
    if (writingRef.current || testingRef.current || typeof device === "string") return
    writingRef.current = true
    revisionRef.current++
    return changeSubscription(action, {
      fallback: "订阅 Web Push 失败",
      onError: () => setDevice("unknown"),
      onSettled: () => { writingRef.current = false },
    })
  }

  function enablePush() {
    if (!supported) return void showFailure("当前浏览器或非 HTTPS 环境不支持 Web Push 原生推送")
    return save(async () => {
      if ((await Notification.requestPermission()) !== "granted") return void showFailure("未授予系统通知权限，请在浏览器地址栏允许通知后重试")
      await navigator.serviceWorker.register("/sw.js")
      const reg = await navigator.serviceWorker.ready, { public_key } = await getVapidPublicKey()
      if (!public_key) return void showFailure("Hub 未返回有效的 VAPID 公钥")
      const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: fromBase64Url(public_key) }))
      const { p256dh = "", auth = "" } = sub.toJSON().keys ?? {}
      if (!sub.endpoint || !p256dh || !auth) return void showFailure("浏览器生成的推送密钥不完整")
      await subscribeWebPush({ scope: "admin", endpoint: sub.endpoint, keys: { p256dh, auth } })
      setDevice({ endpoint: sub.endpoint, auth }); savedNotice("已开启此设备的浏览器原生 Web Push 锁屏推送")
    })
  }

  const cancelPush = () => save(async () => {
    if (!active) return
    await cancelPushSubscription("admin", active, post)
    setDevice(false)
    savedNotice("已取消此设备的管理告警订阅")
  })

  function sendTest() {
    if (testingRef.current || writingRef.current) return
    testingRef.current = true
    return runTest(async () => {
      const r = await testWebPush()
      savedNotice(`测试锁屏通知已发送（投递 ${r.sent} 台已订阅设备）`)
    }, { onSettled: () => { testingRef.current = false } })
  }

  return foldSection({
    title: "浏览器原生 Web Push 锁屏推送",
    summary: "基于标准 VAPID 协议与 PWA Service Worker，无需安装第三方 App 即可在桌面及 iOS 主屏幕锁屏接收告警", onOpen: syncStatus,
    badge: <Badge variant={active ? "secondary" : "outline"} className="font-normal">{!supported ? "不支持" : device === "checking" ? "检查中…" : device === "unknown" ? "订阅状态未确认" : active ? "本机已订阅" : "本机未订阅"}</Badge>,
  }, <>
    {supported ? (
      <Flow wrap split gap={3}>
        <p className="flex items-center gap-1.5 text-xs leading-relaxed text-muted-foreground"><BellRing className="size-3.5 shrink-0" /><span>iOS Safari 请先「添加到主屏幕」后打开订阅；macOS / Windows / Android 现代浏览器可直接一键开启。</span></p>
        <Flow wrap>
          <Button size="sm" disabled={testBusy || subBusy || device === "checking"} onClick={device === "unknown" ? syncStatus : enablePush}><BellRing className="size-3.5" />{subBusy ? "正在处理订阅…" : device === "checking" ? "正在检查订阅…" : device === "unknown" ? "重新检查订阅" : active ? "重新同步本机订阅" : "一键开启此设备锁屏推送"}</Button>
          {active && <Button size="sm" variant="ghost" disabled={testBusy || subBusy} onClick={cancelPush}>取消管理告警订阅</Button>}
          <Button size="sm" variant="secondary" disabled={testBusy || subBusy} onClick={sendTest}><Send className="size-3.5" /> {testBusy ? "推送中…" : "发送测试锁屏通知"}</Button>
        </Flow>
      </Flow>
    ) : <p className="text-xs text-muted-foreground">当前环境不支持 Web Push API，请通过 HTTPS 域名或 localhost 访问后台（iOS 需添加到主屏幕以 PWA 运行）。</p>}
  </>)
}
