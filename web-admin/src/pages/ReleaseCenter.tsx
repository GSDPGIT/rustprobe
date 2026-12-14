import { useCallback, useEffect, useState } from "react"
import { ChevronRight, Copy } from "lucide-react"
import { toast } from "sonner"
import { copy, OptionRow } from "@/components/FieldKit"
import { Badge, Button, Card, Cluster, Row, Stack, Switch, Toolbar } from "@/components/ui"
import { api, behind, type Node, outdatedAgents } from "@/lib/controlClient"
import { type CommandPlatform, upgradeCommand } from "@/lib/agentCommands"
import { CommandPanel } from "@/pages/shared/PagePrimitives"

export type Versions = { hub: string; hub_latest: string; agent_latest: string; notice: boolean }

const REPO = "https://github.com/GSDPGIT/rustprobe"
const releaseHref = (v: string) => `${REPO}/releases/tag/v${v}`
const PLATFORMS: { key: CommandPlatform; label: string }[] = [{ key: "unix", label: "Linux / macOS / BSD" }, { key: "windows", label: "Windows" }]
const HINTS: Record<CommandPlatform, string> = {
  unix: "以 root 在每台机器上执行一次（支持 systemd / OpenRC / procd / launchd / rc.d）。",
  windows: "在管理员 PowerShell 执行一次。不含凭证，沿用已有设置。",
}

export function useVersions(enabled = true) {
  const [versions, setVersions] = useState<Versions | null>(null)
  const reload = useCallback(() => { api<Versions>("/version").then(setVersions).catch(() => {}) }, [])
  useEffect(() => { if (enabled) reload() }, [enabled, reload])
  return { versions, reload }
}

function bucketByVer(nodes: Node[]): [string, Node[]][] {
  const map = new Map<string, Node[]>()
  for (const node of nodes) {
    const bucket = map.get(node.agent_version)
    if (bucket) bucket.push(node)
    else map.set(node.agent_version, [node])
  }
  return [...map.entries()].sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true }))
}

export function Update({ versions, reload, nodes, site, refusal }: { versions: Versions | null; reload: () => void; nodes: Node[]; site: string; refusal: string }) {
  const [saving, setSaving] = useState(false)
  const [plat, setPlat] = useState<CommandPlatform>("unix")
  if (!versions) return null

  const seen = nodes.filter((n) => Boolean(n.agent_version))
  const unjoined = nodes.length - seen.length
  const behindNodes = outdatedAgents(nodes, versions.agent_latest)
  const offBehind = behindNodes.filter((n) => !n.online).length
  const upToDate = Math.max(0, seen.length - behindNodes.length)
  const ratio = seen.length ? Math.round((upToDate / seen.length) * 100) : 100
  const cmd = refusal ? "" : upgradeCommand(site, plat)
  const hubStale = behind(versions.hub, versions.hub_latest)

  const setNotice = async (on: boolean) => {
    setSaving(true)
    try { await api("/settings", { method: "PUT", body: JSON.stringify({ update_notice: on ? "on" : "off" }) }); reload() }
    catch (e) { toast.error((e as Error).message) } finally { setSaving(false) }
  }

  return (
    <Stack>
      {!versions.hub_latest && !versions.agent_latest && (
        <Card className="p-5"><p className="text-sm text-muted-foreground">查不到最新版本：这台 hub 连不上 api.github.com。GitHub 代理不作用于这一项。</p></Card>
      )}
      <Card variant="panel">
        <Toolbar>
          <h3 className="text-sm font-medium">hub</h3>
          <Row gap={3}>
            <span className="tnum text-xs text-muted-foreground">
              {hubStale ? <>v{versions.hub}<span className="px-0.5">→</span><span className="ml-0.5 font-medium text-foreground">v{versions.hub_latest}</span></> : versions.hub_latest ? `已是最新 v${versions.hub}` : `当前 v${versions.hub}`}
            </span>
            {hubStale && <Button size="sm" variant="ghost" asChild><a href={releaseHref(versions.hub_latest)} target="_blank" rel="noreferrer">发布说明</a></Button>}
          </Row>
        </Toolbar>
      </Card>
      <Card variant="panel">
        <Toolbar>
          <h3 className="text-sm font-medium">agent</h3>
          <span className="tnum text-xs text-muted-foreground">
            {!versions.agent_latest ? "查不到版本" : behindNodes.length > 0 ? <>最新 v{versions.agent_latest} · <span className="font-medium text-foreground">{behindNodes.length} 台待升级</span></> : `全部已是最新 v${versions.agent_latest}`}
          </span>
        </Toolbar>
        {versions.agent_latest && seen.length > 0 && (
          <Stack space={1.5}>
            <Toolbar className="tnum text-xs text-muted-foreground">
              <span>升级进度：<strong className="font-medium text-foreground">{upToDate}/{seen.length}</strong> 台已最新 ({ratio}%){unjoined > 0 ? ` · ${unjoined} 台未接入` : ""}</span>
              {behindNodes.length > 0 && <span>在线待升 {behindNodes.length - offBehind} 台{offBehind > 0 ? ` · 离线 ${offBehind} 台` : ""}</span>}
            </Toolbar>
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted"><div className="h-full rounded-full bg-emerald-500 transition-all duration-300" style={{ width: `${ratio}%` }} /></div>
            {behindNodes.length > 0 && <p className="text-[11px] text-muted-foreground">升级至最新版 agent 后可解锁 <code className="rounded bg-muted px-1 py-0.5 font-mono text-[10px]">reprobe</code> 立即重测与 Ed25519 签名远程自升级能力。</p>}
          </Stack>
        )}
        {(behindNodes.length > 0 || !versions.agent_latest) && (
          <>
            {cmd ? (
              <CommandPanel
                platform={plat} onPlatformChange={setPlat} platformLabel="升级脚本平台" platformOptions={PLATFORMS} hint={HINTS[plat]} command={cmd}
                actions={
                  <Cluster align="stretch">
                    <Button size="sm" variant="secondary" onClick={() => copy(cmd)}><Copy className="size-4" /> 复制命令</Button>
                    {versions.agent_latest && <Button size="sm" variant="ghost" asChild><a href={releaseHref(versions.agent_latest)} target="_blank" rel="noreferrer">发布说明</a></Button>}
                    <Button size="sm" variant="ghost" asChild><a href={`${REPO}#readme`} target="_blank" rel="noreferrer">查看升级文档</a></Button>
                  </Cluster>
                }
              />
            ) : <p className="text-xs text-muted-foreground">{refusal}</p>}
            {behindNodes.length > 0 && (
              <details className="group border-t pt-3">
                <summary className="flex cursor-pointer list-none items-center justify-between gap-3 rounded-md text-xs text-muted-foreground outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 [&::-webkit-details-marker]:hidden">
                  <span className="flex items-center gap-1.5"><ChevronRight className="size-4 transition-transform group-open:rotate-90" />待升级的节点</span>
                  {offBehind > 0 && <span className="tnum">其中 {offBehind} 台离线</span>}
                </summary>
                <Stack space={3} className="mt-3 max-h-60 overflow-auto">
                  {bucketByVer(behindNodes).map(([ver, list]) => (
                    <Stack key={ver} space={1.5}>
                      <div className="tnum text-xs text-muted-foreground">v{ver} · {list.length} 台</div>
                      <Cluster align="stretch" gap={1.5}>
                        {list.map((n) => <Badge key={n.id} variant="secondary" className={`font-normal ${n.online ? "" : "opacity-50"}`} title={n.online ? undefined : "离线"}>{n.name}</Badge>)}
                      </Cluster>
                    </Stack>
                  ))}
                </Stack>
              </details>
            )}
          </>
        )}
      </Card>
      <OptionRow title="更新提醒" hint="有新版本时在导航的「更新」旁显示小圆点。关闭只是不再显示圆点，这一页照常检查" toggle>
        <Switch checked={versions.notice} disabled={saving} onCheckedChange={setNotice} />
      </OptionRow>
    </Stack>
  )
}
