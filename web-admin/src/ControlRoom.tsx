import { lazy, StrictMode, Suspense, useCallback, useEffect, useState, useSyncExternalStore } from "react"
import { createRoot } from "react-dom/client"
import { attempt } from "@/lib/textInput"
import { FlexItem, Flow, Stack } from "@/components/ui/layout"
import { TooltipProvider } from "@/components/ui/HintBubble"
import { Badge, Button, iconAction, Skeleton } from "@/components/ui"
import { onWindow } from "../../web-shared/viewport"
import { BookOpen, ExternalLink, LogOut, Moon, Sun } from "lucide-react"
import { Toaster } from "sonner"
import { Admin } from "@/components/ConsoleFrame"
import { api, provisionRefusal, refreshNodes, useNodesStatus, type Me, type UserRole } from "@/lib/fleetClient"
import { useResource } from "@/lib/useCollection"
import { clearSessionPrivateKey } from "@/lib/ed25519"
import "./console.css"

clearSessionPrivateKey()

const SystemDisplay = () => (
  <svg aria-hidden="true" className="lucide" width="24" height="24" viewBox="0 0 24 24"
    fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <rect x="2" y="3" width="20" height="14" rx="2" />
    <path d="M8 21h8M12 17v4" />
  </svg>
)

type ThemeChoice = "light" | "dark" | "system"
const ROLE_LABELS: Record<UserRole, string> = { admin: "Admin", operator: "Operator", viewer: "Viewer" }
const themes = {
  light: { next: "dark", icon: Sun, title: "主题：亮色（点击切换暗色）" },
  dark: { next: "system", icon: Moon, title: "主题：暗色（点击切换跟随系统）" },
  system: { next: "light", icon: SystemDisplay, title: "主题：跟随系统（点击切换亮色）" },
} as const
const SYS_DARK_MQ = matchMedia("(prefers-color-scheme: dark)")

const landing = "/admin/nodes"
function canonicalPath(path: string) {
  const page = path.replace(/\/$/, "")
  return !page || page === "/admin" ? landing : page
}

const loadAccount = () => api<Me>("/me")
const watchDark = (notify: () => void) => {
  SYS_DARK_MQ.addEventListener("change", notify)
  return () => SYS_DARK_MQ.removeEventListener("change", notify)
}

function useRouteState() {
  const [cur, setCur] = useState(() => {
    const fixed = canonicalPath(location.pathname)
    if (fixed !== location.pathname) history.replaceState({}, "", fixed + location.search)
    return fixed
  })
  useEffect(() => onWindow("popstate", () => setCur(canonicalPath(location.pathname))), [])
  const push = useCallback((to: string) => {
    const fixed = canonicalPath(to)
    history.pushState({}, "", fixed)
    setCur(fixed)
  }, [])
  return [cur, push] as const
}

const storageKey = "theme"
function initialTheme(): ThemeChoice {
  const theme = attempt(() => localStorage.getItem(storageKey))
  return theme === "light" || theme === "dark" ? theme : "system"
}

function applyTheme(dark: boolean) {
  const { documentElement: root } = document
  if (root.classList.contains("dark") === dark) return
  const style = document.createElement("style")
  style.textContent = "*,*::before,*::after{transition:none!important}"
  document.head.append(style)
  root.classList.toggle("dark", dark)
  void root.offsetWidth
  style.remove()
}

function useThemeToggle() {
  const [choice, setChoice] = useState(initialTheme)
  const osDark = useSyncExternalStore(watchDark, () => SYS_DARK_MQ.matches)
  const isDark = choice === "system" ? osDark : choice === "dark"
  useEffect(() => applyTheme(isDark), [isDark])
  const { next, title, icon: Icon } = themes[choice]
  function step() {
    attempt(() => {
      if (next === "system") localStorage.removeItem(storageKey)
      else localStorage.setItem(storageKey, next)
    })
    setChoice(next)
  }
  return { title, Icon, isDark, step }
}

const adminBadge = <span className="rounded-md bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground">后台</span>
const guidePath = "/admin/guide"
const statusPanel = <Button variant="ghost" size="sm" asChild><a href="/"><ExternalLink /> 状态面板</a></Button>
const signOut = async () => {
  clearSessionPrivateKey()
  await api("/auth/logout", { method: "POST" }).catch(() => {})
  location.href = "/"
}

function ShellBody({ path, go, me, reloadMe, role }: { role: UserRole; path: string; go: (to: string) => void; me: Me; reloadMe: () => void }) {
  const { ready, admin: sessionAdmin, error: nodeError } = useNodesStatus()
  useEffect(() => { if (me.authed && role === "admin" && sessionAdmin === false) reloadMe() }, [sessionAdmin, me.authed, role, reloadMe])
  const content = ready
    ? <Admin path={path} go={go} role={role} site={me.site || location.origin}
        refusal={provisionRefusal(location.origin, me.site)} totpEnabled={Boolean(me.totp_enabled)} reloadMe={reloadMe} />
    : <Skeleton className="h-64" />
  return <main className="mx-auto max-w-7xl space-y-5 px-4 py-6">
    {nodeError && <p className="text-sm text-destructive">{nodeError}</p>}
    {content}
  </main>
}

const COOKIE_KEY = "rustprobe_login_error"
function popAuthError(): string {
  const hit = document.cookie.split("; ").find((c) => c.startsWith(`${COOKIE_KEY}=`))
  if (!hit) return ""
  document.cookie = `${COOKIE_KEY}=; Path=/admin; Max-Age=0${location.protocol === "https:" ? "; Secure" : ""}`
  return attempt(() => decodeURIComponent(hit.slice(COOKIE_KEY.length + 1))) ?? ""
}

// Consume the redirect notice at boot even when the session is already live.
// Only signed-out sessions need the sign-in form and passkey code.
let loginNotice = popAuthError()
const clearNotice = () => { loginNotice = "" }
const Login = lazy(() => import("@/components/SignInPanel"))

const accountFrame = "grid min-h-svh place-items-center p-6"
const pendingAccount = (error: Error | null, retry: () => void) => (
  <div className={accountFrame + " text-sm text-muted-foreground"}>
    {error?.message ? <Stack space={3} className="text-center"><p role="alert">加载失败：{error.message}</p><Button onClick={retry}>重试</Button></Stack> : "加载中…"}
  </div>
)

function App() {
  const [path, go] = useRouteState()
  const { title, Icon, isDark, step } = useThemeToggle()
  const { data: me, error, refresh: reloadMe } = useResource(loadAccount)
  useEffect(() => { if (me?.site_name) document.title = `${me.site_name} · 后台` }, [me?.site_name])

  if (!me) return pendingAccount(error, reloadMe)
  const notices = <Toaster position="top-center" theme={isDark ? "dark" : "light"} />
  if (!me.authed) {
    const signedIn = () => {
      void reloadMe()
      refreshNodes()
      go(landing)
    }
    return <>
      <Suspense fallback={pendingAccount(error, reloadMe)}>
        <div className={accountFrame}><Login me={me} notice={loginNotice} clearNotice={clearNotice} onDone={signedIn} /></div>
      </Suspense>
      {notices}
    </>
  }

  const role: UserRole = me.role ?? "admin"
  const subAccount = me.username && me.username !== "admin" ? " · " + me.username : ""
  const scopeTitle = me.allowed_groups?.length ? `授权分组：${me.allowed_groups.join("、")}` : "授权范围：全部分组"
  const siteTitle = me.site_name && !/^rustprobe$/i.test(me.site_name.trim()) ? me.site_name : "RustProbe"

  const header = (
    <header className="sticky top-0 z-10 border-b bg-background/80 backdrop-blur-md">
      <Flow gap={3} className="mx-auto max-w-7xl px-4 py-3">
        <a href="/" className="font-semibold tracking-tight transition-opacity hover:opacity-70">{siteTitle}</a>
        {adminBadge}
        {(role !== "admin" || subAccount) && <Badge variant="outline" title={scopeTitle} className="font-normal">{ROLE_LABELS[role]}{subAccount}</Badge>}
        <FlexItem grow />
        <Button variant={path === guidePath ? "secondary" : "ghost"} size="sm" onClick={() => go(guidePath)} title="打开内置中文操作指南"><BookOpen /> 使用指南</Button>
        {statusPanel}
        {iconAction(title, step, <Icon />)}
        {iconAction("退出登录", signOut, <LogOut />)}
      </Flow>
    </header>
  )
  return <TooltipProvider delayDuration={300}>
    <div className="min-h-svh">
      {header}
      <ShellBody {...{ path, go, me, reloadMe, role }} />
      {notices}
    </div>
  </TooltipProvider>
}

const root = createRoot(document.getElementById("root")!)
root.render(
  <StrictMode>
    <App />
  </StrictMode>,
)
