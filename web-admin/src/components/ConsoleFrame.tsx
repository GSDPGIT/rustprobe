import { FlexItem, Flow } from "@/components/ui/layout"
import { Skeleton } from "@/components/ui"
import { lazy, memo, Suspense, useEffect, useRef } from "react"
import { ArrowUpCircle, Bell, BookOpen, Database, Globe, Palette, Radio, Server, Settings, Shield } from "lucide-react"
import { api, behind, useNodes, useStaticNodes, type UserRole } from "@/lib/controlClient"
import { FleetPage } from "@/pages/fleet/FleetPage"
import { useResource } from "@/lib/useCollection"
import type { Versions } from "@/pages/ReleaseCenter"

const fetchVersions = () => api<Versions>("/version")
const loadSettings = () => import("@/pages/SitePreferences")
const Update = lazy(() => loadSettings().then(m => ({ default: m.Update })))

// The fleet is the landing route. Load editors and infrequent tools only on demand.
const Data = lazy(() => import("@/pages/DataPortability").then(m => ({ default: m.Data })))
const Guide = lazy(() => import("@/pages/Guide").then(m => ({ default: m.Guide })))
const Notify = lazy(() => import("@/pages/AlertChannels").then(m => ({ default: m.Notify })))
const Ping = lazy(() => import("@/pages/ProbeSchedule").then(m => ({ default: m.Ping })))
const Security = lazy(() => import("@/pages/AccessPolicy").then(m => ({ default: m.Security })))
const SettingsTab = lazy(() => loadSettings().then(m => ({ default: m.SettingsTab })))
const StatusPages = lazy(() => import("@/pages/StatusPages").then(m => ({ default: m.StatusPages })))
const Themes = lazy(() => import("@/pages/ThemeLibrary").then(m => ({ default: m.Themes })))

const MENU = [
  ["/admin/nodes", "节点", Server, false],
  ["/admin/status-pages", "状态页与公告", Globe, true],
  ["/admin/ping", "探测", Radio, false],
  ["/admin/notify", "通知", Bell, true],
  ["/admin/data", "数据", Database, true],
  ["/admin/themes", "主题", Palette, true],
  ["/admin/security", "安全", Shield, true],
  ["/admin/settings", "设置", Settings, true],
  ["/admin/update", "更新", ArrowUpCircle, true],
  ["/admin/guide", "使用指南", BookOpen, false],
] as const

const SHARED_ROUTES = new Set<string>(MENU.filter(([, , , restricted]) => !restricted).map(([path]) => path))

function UpdateIndicator({ info }: { info: Versions }) {
  const { nodes } = useNodes()
  const show = behind(info.hub, info.hub_latest) || nodes?.some(n => behind(n.agent_version, info.agent_latest))
  return show ? <span className="ml-1 size-1.5 shrink-0 rounded-full bg-foreground md:ml-auto" title="有新版本" /> : null
}

const LiveFleetView = memo(function LiveFleetView(p: { site: string; refusal: string; role: UserRole }) {
  const { nodes, refresh } = useNodes()
  return <FleetPage nodes={nodes ?? []} refresh={refresh} site={p.site} refusal={p.refusal} role={p.role} />
})

const ProbeView = (p: { site: string; role: UserRole; initialTab: "probe" | "path"; onTabChange?: (next: "probe" | "path") => void }) => (
  <Ping nodes={useStaticNodes().nodes} site={p.site} role={p.role} initialTab={p.initialTab} onTabChange={p.onTabChange} />
)

const ReleaseView = (p: { versions: Versions | null; reload: () => void; site: string; refusal: string }) => (
  <Update versions={p.versions} reload={p.reload} nodes={useStaticNodes().nodes} site={p.site} refusal={p.refusal} />
)

export function Admin(props: { path: string; go: (to: string) => void; role?: UserRole; site: string; refusal: string; totpEnabled: boolean; reloadMe: () => void }) {
  const { path, go, role = "admin", site, refusal, totpEnabled, reloadMe } = props
  const isAdmin = role === "admin"
  const { data: versions, refresh: reload } = useResource(fetchVersions, isAdmin)
  const navEl = useRef<HTMLElement>(null)

  useEffect(() => { if (!isAdmin && !SHARED_ROUTES.has(path)) go("/admin/nodes") }, [isAdmin, path, go])
  useEffect(() => {
    // Only the horizontal mobile strip scrolls. Avoid synchronously
    // laying out the entire fleet to center a desktop sidebar item.
    if (matchMedia("(min-width: 48rem)").matches) return
    const bar = navEl.current
    const cur = bar?.querySelector<HTMLElement>("[aria-current=page]")
    if (!bar || !cur) return
    const br = bar.getBoundingClientRect()
    const cr = cur.getBoundingClientRect()
    if (cr.left < br.left || cr.right > br.right) bar.scrollLeft += cr.left - br.left - (br.width - cr.width) / 2
  }, [path])

  const content = (() => {
    if (path === "/admin/ping" || (isAdmin && path === "/admin/path-probes")) {
      return <ProbeView site={site} role={role} initialTab={path === "/admin/path-probes" ? "path" : "probe"} onTabChange={(next) => path === "/admin/path-probes" && next === "probe" && go("/admin/ping")} />
    }
    if (path === "/admin/guide") return <Guide site={site} role={role} go={go} />
    if (isAdmin) {
      if (path === "/admin/status-pages") return <StatusPages site={site} />
      if (path === "/admin/notify") return <Notify />
      if (path === "/admin/data") return <Data />
      if (path === "/admin/themes") return <Themes />
      if (path === "/admin/security") return <Security site={site} totpEnabled={totpEnabled} reloadMe={reloadMe} />
      if (path === "/admin/settings") return <SettingsTab site={site} onSaved={reloadMe} />
      if (path === "/admin/update") return <ReleaseView versions={versions} reload={reload} site={site} refusal={refusal} />
    }
    return <LiveFleetView site={site} refusal={refusal} role={role} />
  })()

  return (
    <Flow column align="stretch" gap={6} className="md:flex-row">
      <nav ref={navEl} className="flex gap-1 overflow-x-auto md:w-44 md:shrink-0 md:flex-col md:overflow-visible">
        {MENU.filter(([, , , restricted]) => isAdmin || !restricted).map(([to, label, Icon]) => {
          const on = path === to || (to === "/admin/ping" && path === "/admin/path-probes")
          return (
            <button key={to} onClick={() => go(to)} aria-current={on ? "page" : undefined} className={`flex shrink-0 items-center gap-2 rounded-md px-3 py-2 text-sm transition-colors ${on ? "bg-secondary font-medium" : "text-muted-foreground hover:bg-muted hover:text-foreground"}`}>
              <Icon className="size-4" />{label}{to === "/admin/update" && versions?.notice && <UpdateIndicator info={versions} />}
            </button>
          )
        })}
      </nav>
      <FlexItem grow>
        <Suspense fallback={<Skeleton className="h-64" />}>{content}</Suspense>
      </FlexItem>
    </Flow>
  )
}
