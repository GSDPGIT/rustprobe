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

type FrameProps = { path: string; go: (to: string) => void; role?: UserRole; site: string; refusal: string; totpEnabled: boolean; reloadMe: () => void }
type Page = FrameProps & { role: UserRole; versions: Versions | null; reload: () => void }
type Route = [path: string, name: string, icon: typeof Server, restricted: boolean, render: (ctx: Page) => React.ReactNode]

// One definition governs navigation, the sub-account allowlist and dispatch.
const menu: Route[] = [
  ["/admin/nodes", "节点", Server, false, p => <LiveFleetView site={p.site} refusal={p.refusal} role={p.role} />],
  ["/admin/status-pages", "状态页与公告", Globe, true, p => <StatusPages site={p.site} />],
  ["/admin/ping", "探测", Radio, false, p => <ProbeView {...p} />],
  ["/admin/notify", "通知", Bell, true, () => <Notify />],
  ["/admin/data", "数据", Database, true, () => <Data />],
  ["/admin/themes", "主题", Palette, true, () => <Themes />],
  ["/admin/security", "安全", Shield, true, p => <Security site={p.site} totpEnabled={p.totpEnabled} reloadMe={p.reloadMe} />],
  ["/admin/settings", "设置", Settings, true, p => <SettingsTab site={p.site} onSaved={p.reloadMe} />],
  ["/admin/update", "更新", ArrowUpCircle, true, p => <ReleaseView {...p} />],
  ["/admin/guide", "使用指南", BookOpen, false, p => <Guide site={p.site} role={p.role} go={p.go} />],
]
const shared = menu.filter(([, , , restricted]) => !restricted)

function UpdateIndicator({ info }: { info: Versions }) {
  const { nodes } = useNodes()
  const show = behind(info.hub, info.hub_latest) || nodes?.some(n => behind(n.agent_version, info.agent_latest))
  return show ? <span className="ml-1 size-1.5 shrink-0 rounded-full bg-foreground md:ml-auto" title="有新版本" /> : null
}

const LiveFleetView = memo(function LiveFleetView(p: { site: string; refusal: string; role: UserRole }) {
  const { nodes, refresh } = useNodes()
  return <FleetPage nodes={nodes ?? []} refresh={refresh} site={p.site} refusal={p.refusal} role={p.role} />
})

function ProbeView({ path, site, role, go }: Page) {
  const direct = path === "/admin/path-probes"
  return <Ping nodes={useStaticNodes().nodes} site={site} role={role} initialTab={direct ? "path" : "probe"}
    onTabChange={next => direct && next === "probe" && go("/admin/ping")} />
}

const ReleaseView = ({ versions, reload, site, refusal }: Page) => (
  <Update {...{ versions, reload, site, refusal }} nodes={useStaticNodes().nodes} />
)

export function Admin(props: FrameProps) {
  const { path, go, role = "admin" } = props
  const isAdmin = role === "admin"
  const { data: versions, refresh: reload } = useResource(fetchVersions, isAdmin)
  const navEl = useRef<HTMLElement>(null)

  const routes = isAdmin ? menu : shared
  const route = isAdmin && path === "/admin/path-probes" ? "/admin/ping" : path
  const current = routes.find(([url]) => url === route)
  useEffect(() => { if (!isAdmin && !current) go("/admin/nodes") }, [isAdmin, current, go])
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

  const render = (current ?? menu[0])[4]
  const content = render({ ...props, role, versions, reload })
  return (
    <Flow column align="stretch" gap={6} className="md:flex-row">
      <nav ref={navEl} className="flex gap-1 overflow-x-auto md:w-44 md:shrink-0 md:flex-col md:overflow-visible">
        {routes.map(([to, label, Icon]) => {
          const on = route === to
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
