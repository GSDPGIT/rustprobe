import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { isValidElement, toChildArray, type ComponentChildren } from "preact"
import StatusSubscribeModal from "./StatusSubscribeModal"

const post = vi.fn()
const fields: unknown[] = []
let index = 0
let effect: string | undefined
let version = 0
vi.mock("@/components/Glyphs", () => ({
  IconBell: () => null, IconCheck: () => null, IconCopy: () => null, IconRss: () => null, IconX: () => null,
}))
vi.mock("@/lib/fleetClient", () => ({
  api: async () => ({ public_key: "a2V5" }),
  apiPost: (...args: unknown[]) => post(...args),
}))
vi.mock("@/lib/lifetime", () => ({
  useEscape: () => {},
  useCurrent(start: (live: () => boolean) => void, deps: unknown[]) {
    const key = JSON.stringify(deps)
    if (key === effect) return
    effect = key
    const token = ++version
    start(() => version === token)
  },
  useRef(current: unknown) {
    const i = index++
    return fields[i] ??= { current }
  },
  useState(value: unknown) {
    const i = index++
    if (!(i in fields)) fields[i] = value
    return [fields[i], (update: unknown) => {
      fields[i] = typeof update === "function" ? update(fields[i]) : update
    }]
  },
}))

type Props = {
  children?: ComponentChildren; disabled?: boolean; onClick?: () => void; onSubmit?: (e: Event) => Promise<void>
  onInput?: (e: { target: { value: string } }) => void; value?: string; role?: string
}
function render() {
  index = 0
  const children: Props[] = []
  function visit(tree: ComponentChildren) {
    for (const node of toChildArray(tree)) {
      if (!isValidElement(node)) continue
      const props = node.props as Props
      children.push(props)
      if (props.children) visit(props.children)
    }
  }
  visit(StatusSubscribeModal({ slug: "east", pageId: 7, pageTitle: "East", rssUrl: "/rss", onClose() {} }))
  const button = (label: string) => children.find(c => c.onClick && toChildArray(c.children).includes(label))
  return { button, status: children.find(c => c.role === "status")?.children,
    input: children.find(c => c.onInput), form: children.find(c => c.onSubmit) }
}

const tick = () => new Promise(resolve => setTimeout(resolve, 0))
const permission = vi.fn(async () => "granted")
const getSubscription = vi.fn()
beforeEach(() => {
  fields.length = 0
  effect = undefined
  permission.mockClear()
  post.mockReset()
  getSubscription.mockReset().mockResolvedValue({
    endpoint: "https://example.invalid/device", toJSON: () => ({ keys: { p256dh: "key", auth: "proof" } }),
  })
  const reg = { pushManager: { getSubscription } }
  vi.stubGlobal("location", { origin: "https://example.invalid" })
  vi.stubGlobal("window", { PushManager: {}, Notification: {} })
  vi.stubGlobal("Notification", { requestPermission: permission })
  vi.stubGlobal("navigator", { serviceWorker: { getRegistration: async () => reg, ready: Promise.resolve(reg) } })
})
afterEach(() => { vi.unstubAllGlobals() })

function openPush() {
  render().button("浏览器推送")!.onClick!()
  return render()
}

it("checks the existing device before allowing any change, and retries reads without asking for permission", async () => {
  post.mockResolvedValueOnce({}).mockResolvedValueOnce({ active: true })
  expect(openPush().button("开启当前设备浏览器推送")?.disabled ?? true).toBe(true)
  await tick()
  render().button("重新检查订阅")!.onClick!()
  await tick()
  expect(render().button("取消此状态页推送")).toBeDefined()
  expect(permission).not.toHaveBeenCalled()
})

it("does not confirm cancellation while the server still reports active", async () => {
  post.mockResolvedValueOnce({ active: true }).mockResolvedValueOnce({ active: true })
  openPush()
  await tick()
  render().button("取消此状态页推送")!.onClick!()
  await tick()
  expect(render().status).toMatch(/确认|失败/)
})

it("does not cancel a different subscription when the original device is gone", async () => {
  post.mockResolvedValueOnce({ active: true })
  openPush()
  await tick()
  getSubscription.mockResolvedValueOnce({ endpoint: "https://example.invalid/other", toJSON: () => ({ keys: { auth: "other" } }) })
  render().button("取消此状态页推送")!.onClick!()
  await tick()
  expect(post).toHaveBeenCalledTimes(1)
  expect(render().button("重新检查订阅")).toBeDefined()
})

it("submits enable just once and rejects an empty registration receipt", async () => {
  post.mockResolvedValueOnce({ active: false }).mockResolvedValue({})
  openPush()
  await tick()
  const click = render().button("开启当前设备浏览器推送")!.onClick!
  click()
  click()
  await tick()
  expect(post).toHaveBeenCalledTimes(2)
  expect(render().status).toMatch(/确认|失败/)
})

it("preserves edited webhook text while an earlier submission finishes", async () => {
  post.mockResolvedValue({ ok: true, id: 1 })
  render().input!.onInput!({ target: { value: "https://example.invalid/a" } })
  const submit = render().form!.onSubmit!(new Event("submit"))
  render().input!.onInput!({ target: { value: "https://example.invalid/b" } })
  await submit
  expect(post.mock.calls[0][1].page_id).toBe(7)
  expect(render().input!.value).toBe("https://example.invalid/b")
})

it("keeps the webhook draft on an unconfirmed reply", async () => {
  post.mockResolvedValue({ ok: true, id: 0 })
  render().input!.onInput!({ target: { value: "https://example.invalid/a" } })
  await render().form!.onSubmit!(new Event("submit"))
  expect(render().input!.value).toBe("https://example.invalid/a")
  expect(render().status).toMatch(/确认/)
})

it("ignores an older read after switching tabs", async () => {
  let reply!: (result: unknown) => void
  post.mockReturnValueOnce(new Promise(resolve => { reply = resolve })).mockResolvedValueOnce({ active: true })
  openPush()
  await tick()
  render().button("Webhook")!.onClick!()
  openPush()
  await tick()
  reply({ active: false })
  await tick()
  expect(render().button("取消此状态页推送")).toBeDefined()
})

it("enables and cancels only the selected page on the current device", async () => {
  post.mockResolvedValueOnce({ active: false }).mockResolvedValueOnce({ ok: true, id: 7 }).mockResolvedValueOnce({ active: false })
  openPush()
  await tick()
  render().button("开启当前设备浏览器推送")!.onClick!()
  await tick()
  render().button("取消此状态页推送")!.onClick!()
  await tick()
  expect(post.mock.calls[0][1].page_id).toBe(7)
  expect(post.mock.calls[1][1].page_id).toBe(7)
  expect(post.mock.calls[2]).toEqual(["/webpush/subscription", {
    page_id: 7,
    scope: "status:east", endpoint: "https://example.invalid/device", auth: "proof", cancel: true,
  }])
  expect(render().button("开启当前设备浏览器推送")).toBeDefined()
})
