import { FlexItem, Flow, Stack } from "@/components/ui/layout"
import { TooltipProvider } from "@/components/ui/HintBubble"
import { Badge, Button, Skeleton } from "@/components/ui"
import { onWindow } from "../../web-shared/viewport"
import { lazy, Suspense, useCallback, useEffect, useState, useSyncExternalStore } from "react"
import { BookOpen, ExternalLink, LogOut, Moon, Sun } from "lucide-react"
import { Toaster } from "sonner"
import { Admin } from "@/components/ConsoleFrame"
import { api, provisionRefusal, refreshNodes, useNodesStatus, type Me, type UserRole } from "@/lib/controlClient"
import { useResource } from "@/lib/useCollection"
import { clearSessionPrivateKey } from "@/lib/ed25519"

clearSessionPrivateKey()
export type { Me }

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

const canonicalPath = (p: string) => (p === "/admin" || p === "/admin/" ? "/admin/nodes" : p.replace(/\/$/, "") || "/admin/nodes")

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
  try {
    const value = localStorage.getItem(storageKey)
    if (value === "light" || value === "dark") return value
  } catch { /* System preference is also the storage fallback. */ }
  return "system"
}

function applyTheme(dark: boolean) {
  const root = document.documentElement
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
    try {
      if (next === "system") localStorage.removeItem(storageKey)
      else localStorage.setItem(storageKey, next)
    } catch { /* Private browsing may deny local persistence. */ }
    setChoice(next)
  }
  return { title, Icon, isDark, step }
}

const pageBody = "mx-auto max-w-7xl space-y-5 px-4 py-6"
function ShellBody({ path, go, me, reloadMe, role }: { role: UserRole; path: string; go: (to: string) => void; me: Me; reloadMe: () => void }) {
  const { ready, admin: sessionAdmin, error: nodeError } = useNodesStatus()
  useEffect(() => { if (me.authed && role === "admin" && sessionAdmin === false) reloadMe() }, [sessionAdmin, me.authed, role, reloadMe])
  const content = ready
    ? <Admin path={path} go={go} role={role} site={me.site || location.origin}
        refusal={provisionRefusal(location.origin, me.site)} totpEnabled={Boolean(me.totp_enabled)} reloadMe={reloadMe} />
    : <Skeleton className="h-64" />
  return <main className={pageBody}>
    {nodeError && <p className="text-sm text-destructive">{nodeError}</p>}
    {content}
  </main>
}

const COOKIE_KEY = "rustprobe_login_error"
function popAuthError(): string {
  const hit = document.cookie.split("; ").find((c) => c.startsWith(`${COOKIE_KEY}=`))
  if (!hit) return ""
  document.cookie = `${COOKIE_KEY}=; Path=/admin; Max-Age=0${location.protocol === "https:" ? "; Secure" : ""}`
  try { return decodeURIComponent(hit.slice(COOKIE_KEY.length + 1)) } catch { return "" }
}

// Consume the redirect notice at boot even when the session is already live.
// Only signed-out sessions need the sign-in form and passkey code.
let loginNotice = popAuthError()
const clearNotice = () => { loginNotice = "" }
const Login = lazy(() => import("@/components/SignInPanel"))

const AccountView = ({ muted, children }: React.PropsWithChildren<{ muted?: boolean }>) => (
  <div className={`grid min-h-svh place-items-center p-6${muted ? " text-sm text-muted-foreground" : ""}`}>{children}</div>
)

const AccountPending = ({ message, retry }: { message?: string; retry: () => void }) => (
  <AccountView muted>
    {message ? <Stack space={3} className="text-center"><p role="alert">加载失败：{message}</p><Button onClick={retry}>重试</Button></Stack> : "加载中…"}
  </AccountView>
)

export default function App() {
  const [path, go] = useRouteState()
  const { title, Icon, isDark, step } = useThemeToggle()
  const { data: me, error, refresh: reloadMe } = useResource(loadAccount)
  useEffect(() => { if (me?.site_name) document.title = `${me.site_name} · 后台` }, [me?.site_name])

  const pending = <AccountPending message={error?.message} retry={reloadMe} />
  if (!me) return pending

  const notices = <Toaster position="top-center" theme={isDark ? "dark" : "light"} />
  const signedIn = () => {
    void reloadMe()
    refreshNodes()
    go("/admin/nodes")
  }
  if (!me.authed) return <>
    <Suspense fallback={pending}>
      <AccountView><Login me={me} notice={loginNotice} clearNotice={clearNotice} onDone={signedIn} /></AccountView>
    </Suspense>
    {notices}
  </>

  const signOut = async () => { clearSessionPrivateKey(); await api("/auth/logout", { method: "POST" }).catch(() => {}); location.href = "/" }
  const role: UserRole = me.role ?? "admin"
  const isSub = role !== "admin" || Boolean(me.username && me.username !== "admin")
  const scopeTitle = me.allowed_groups?.length ? `授权分组：${me.allowed_groups.join("、")}` : "授权范围：全部分组"
  const siteTitle = me.site_name && !/^rustprobe$/i.test(me.site_name.trim()) ? me.site_name : "RustProbe"

  return (
    <TooltipProvider delayDuration={300}>
      <div className="min-h-svh">
        <header className="sticky top-0 z-10 border-b bg-background/80 backdrop-blur-md">
          <Flow gap={3} className="mx-auto max-w-7xl px-4 py-3">
            <a href="/" className="font-semibold tracking-tight transition-opacity hover:opacity-70">{siteTitle}</a>
            <span className="rounded-md bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground">后台</span>
            {isSub && <Badge variant="outline" title={scopeTitle} className="font-normal">{ROLE_LABELS[role]}{me.username && me.username !== "admin" ? ` · ${me.username}` : ""}</Badge>}
            <FlexItem grow />
            <Button variant={path === "/admin/guide" ? "secondary" : "ghost"} size="sm" onClick={() => go("/admin/guide")} title="打开内置中文操作指南"><BookOpen /> 使用指南</Button>
            <Button variant="ghost" size="sm" asChild><a href="/"><ExternalLink /> 状态面板</a></Button>
            <Button variant="ghost" size="icon" onClick={step} title={title} aria-label={title}><Icon /></Button>
            <Button variant="ghost" size="icon" onClick={signOut} title="退出登录" aria-label="退出登录"><LogOut /></Button>
          </Flow>
        </header>
        <ShellBody {...{ path, go, me, reloadMe, role }} />
        {notices}
      </div>
    </TooltipProvider>
  )
}
