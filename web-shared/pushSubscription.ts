// A subscription is shared by several scopes. Cancelling one scope must
// never unsubscribe the browser itself or act on a replacement device.
type PushDevice = { endpoint: string; auth: string }
type Post = (path: string, body: unknown) => Promise<unknown>
export type PushState = "checking" | "unknown" | false | PushDevice

export function checkedRegistration(result: unknown) {
  const receipt = result as { ok?: unknown; error?: unknown; id?: unknown } | null
  if (receipt?.ok !== true || receipt.error ||
      (receipt.id !== undefined && (typeof receipt.id !== "number" || !Number.isSafeInteger(receipt.id) || receipt.id <= 0))) {
    throw new Error("未能确认订阅结果，请重新检查订阅")
  }
}

async function currentDevice(): Promise<PushDevice | null> {
  const sub = await (await navigator.serviceWorker.getRegistration())?.pushManager.getSubscription()
  if (!sub) return null
  const auth = sub.toJSON().keys?.auth
  if (!auth || !sub.endpoint) throw new Error("当前设备订阅信息不完整，请重新检查订阅")
  return { endpoint: sub.endpoint, auth }
}

function checkedActivity(result: unknown) {
  const receipt = result as { active?: unknown; ok?: unknown; error?: unknown } | null
  if (typeof receipt?.active !== "boolean" || receipt.ok === false || receipt.error) {
    throw new Error("未能确认设备订阅状态，请重新检查订阅")
  }
  return receipt.active
}

export async function readPushSubscription(scope: string, post: Post): Promise<PushDevice | false> {
  const device = await currentDevice()
  if (!device) return false
  return checkedActivity(await post("/webpush/subscription", { scope, ...device })) && device
}

export async function cancelPushSubscription(scope: string, original: PushDevice, post: Post) {
  const current = await currentDevice()
  if (current?.endpoint !== original.endpoint || current.auth !== original.auth) {
    throw new Error("当前设备订阅已变化，未提交取消请求，请重新检查订阅")
  }
  if (checkedActivity(await post("/webpush/subscription", { scope, ...current, cancel: true }))) {
    throw new Error("未能确认取消订阅，请重新检查订阅")
  }
}
