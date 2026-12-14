import { useState } from "react"
import { Box, CheckCircle2, Copy, Disc, Gauge, HardDrive, MemoryStick, Route, Share2, ShieldAlert, Sparkles } from "lucide-react"
import { copy, Segments } from "@/components/FieldKit"
import { Badge, Button, Cluster, Columns, Row, Split, Stack, Toolbar } from "@/components/ui"
import type { ContainerInfo, DiskMount, GpuInfo, Node, PveInfo, RouteInfo, ServiceStatus, SmartInfo, UnlockInfo, UpsInfo, ZfsPool } from "@/lib/controlClient"
import { bytes, uptime } from "@/lib/displayUnits"
import { InfoCard, levelTextClass, type PillTone, SectionHeader, StatusPill, UsageBar } from "./fleetUi"

const CARRIER_ZH: Record<string, string> = { CT: "电信", CU: "联通", CM: "移动", INTL: "国际" }
const DIAG_ZH: Record<string, string> = { ip_blocked: "出口阻断 / 疑似被墙", port_blocked: "服务端口阻断", true_down: "全网不可达 (宕机)" }
const SMART_TONES: Record<string, { tone: PillTone; label: string }> = { crit: { tone: "crit", label: "危险" }, warn: { tone: "warn", label: "预警" }, ok: { tone: "ok", label: "健康" } }

export function UptimeStrip({ sla, bars }: { sla?: number | null; bars?: number[] | null }) {
  if (sla == null && !bars?.length) return null
  return (
    <Split gap={3} className="rounded-lg border bg-muted/20 px-3 py-2">
      <div className="text-xs">
        <span className="text-muted-foreground">近 30 天可用率</span>
        {sla != null && <span className={`tnum ml-2 font-semibold ${sla < 95 ? "text-over" : sla < 99 ? "text-near" : "text-foreground"}`}>{sla.toFixed(2)}%</span>}
      </div>
      {bars && bars.length > 0 && (
        <Row gap={0.5} title="过去 30 天每日在线健康度（右端为今日）">
          {bars.map((v, i) => <span key={i} title={v === 255 ? "未建档" : `${v}%`} className={`h-4 w-1.5 rounded-[1px] ${v === 255 ? "bg-muted-foreground/20" : v >= 99 ? "bg-emerald-500" : v >= 90 ? "bg-amber-500" : "bg-rose-500"}`} />)}
        </Row>
      )}
    </Split>
  )
}

export function ServicesSection({ services }: { services?: ServiceStatus[] }) {
  if (!services?.length) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<CheckCircle2 className="size-3.5" />} title="关键服务 / 进程 / 端口守护"
        right={<span className="tnum text-xs text-muted-foreground">正常 <span className="font-medium text-foreground">{services.filter((s) => s.ok).length}</span> / {services.length}</span>} />
      <Columns gap={2}>
        {services.map((svc) => (
          <InfoCard key={svc.target} className="flex items-center justify-between gap-2 py-2">
            <div className="min-w-0">
              <Row gap={1.5}><StatusPill className="px-1 uppercase">{svc.kind}</StatusPill><code className="truncate font-mono font-medium">{svc.name}</code></Row>
              {svc.detail && <div className="truncate text-[11px] text-muted-foreground">{svc.detail}</div>}
            </div>
            <StatusPill tone={svc.ok ? "ok" : "crit"} className="shrink-0">{svc.ok ? "正常" : "异常"}</StatusPill>
          </InfoCard>
        ))}
      </Columns>
    </section>
  )
}

export function SecurityPostureSection({ netDiag, rblHits, sshFailed, sshStatus }: { netDiag?: string; rblHits?: string[]; sshFailed?: number | null; sshStatus?: "file" | "journal" | "unavailable" }) {
  const showDiag = Boolean(netDiag && netDiag !== "ok"), showRbl = Boolean(rblHits?.length), showSsh = Boolean(sshStatus) || (typeof sshFailed === "number" && sshFailed > 0)
  if (!showDiag && !showRbl && !showSsh) return null
  return (
    <section className="space-y-2">
      <SectionHeader icon={<ShieldAlert className="size-3.5" />} title="网络安全态势与审计" />
      <InfoCard className="flex flex-wrap items-center gap-2">
        {showDiag && <StatusPill tone="warn" className="text-xs">网络诊断：{DIAG_ZH[netDiag!] ?? netDiag}</StatusPill>}
        {showSsh && <Badge variant="outline" className="tnum font-normal">{sshStatus === "unavailable" ? "SSH 日志读取不可用" : `SSH 日志中观察到的失败登录：${(sshFailed ?? 0).toLocaleString()} 次`}</Badge>}
        {showRbl && rblHits!.map((hit) => <StatusPill key={hit} tone="crit" mono className="text-[11px]">RBL: {hit}</StatusPill>)}
      </InfoCard>
    </section>
  )
}

export function HomelabSection({ pve, zfs, ups }: { pve?: PveInfo | null; zfs?: ZfsPool[]; ups?: UpsInfo | null }) {
  const showPve = Boolean(pve && (pve.lxc_total > 0 || pve.qemu_total > 0)), showZfs = Boolean(zfs?.length)
  if (!showPve && !showZfs && !ups) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<MemoryStick className="size-3.5" />} title="Homelab 宿主机遥测 (PVE / ZFS / UPS)" />
      <Columns gap={2.5}>
        {showPve && pve && (
          <InfoCard className="space-y-1">
            <div className="font-medium">Proxmox VE 虚拟化</div>
            <div className="tnum text-muted-foreground">QEMU 虚拟机：<span className="font-medium text-foreground">{pve.qemu_running}</span> / {pve.qemu_total} · LXC 容器：<span className="font-medium text-foreground">{pve.lxc_running}</span> / {pve.lxc_total}</div>
          </InfoCard>
        )}
        {ups && (
          <InfoCard className="space-y-1">
            <Split><span className="font-medium">UPS 不间断电源</span><StatusPill tone={ups.status.startsWith("OL") ? "ok" : "crit"}>{ups.status}</StatusPill></Split>
            <div className="tnum text-muted-foreground">电量 {ups.charge_pct}% · 负载 {ups.load_pct}%{ups.power_w > 0 ? ` (${ups.power_w}W)` : ""}{ups.runtime_secs > 0 ? ` · 续航 ${uptime(ups.runtime_secs)}` : ""}</div>
          </InfoCard>
        )}
        {showZfs && zfs!.map((pool) => {
          const pct = pool.size > 0 ? Math.min(100, (pool.alloc / pool.size) * 100) : 0
          return (
            <InfoCard key={pool.name} className="space-y-1.5">
              <Split><code className="font-mono font-medium">ZFS: {pool.name}</code><StatusPill tone={pool.health === "ONLINE" ? "ok" : "crit"}>{pool.health}</StatusPill></Split>
              <UsageBar percent={pct} warn={80} crit={90} />
              <div className="tnum text-[11px] text-muted-foreground">{bytes(pool.alloc)} / {bytes(pool.size)} ({pct.toFixed(1)}%)</div>
            </InfoCard>
          )
        })}
      </Columns>
    </section>
  )
}

export function RoutesAndUnlocksSection({ routes, unlocks }: { routes?: RouteInfo[]; unlocks?: UnlockInfo[] }) {
  if (!routes?.length && !unlocks?.length) return null
  return (
    <section className="space-y-3">
      {routes && routes.length > 0 && (
        <Stack space={2}>
          <SectionHeader icon={<Route className="size-3.5" />} title="三网回程路由指纹" />
          <Cluster align="stretch">
            {routes.map((rt, idx) => (
              <div key={`${rt.carrier}-${idx}`} title={rt.detail} className="inline-flex items-center gap-1.5 rounded-lg border bg-muted/20 px-2.5 py-1.5 text-xs">
                <Badge variant="secondary" className="px-1.5 py-0 text-[10px] font-medium">{CARRIER_ZH[rt.carrier] ?? rt.carrier}</Badge>
                <span className="font-medium">{rt.line}</span>
                {rt.rtt_ms != null && <span className="tnum text-[11px] text-muted-foreground">{rt.rtt_ms}ms</span>}
              </div>
            ))}
          </Cluster>
        </Stack>
      )}
      {unlocks && unlocks.length > 0 && (
        <Stack space={2}>
          <SectionHeader icon={<Sparkles className="size-3.5" />} title="流媒体与 AI 解锁检测" />
          <Cluster align="stretch" gap={1.5}>
            {unlocks.map((e) => {
              const tone: PillTone = e.status === "ok" ? "ok" : e.status === "org" ? "warn" : "neutral"
              return (
                <StatusPill key={e.service} tone={tone} className={`gap-1 px-2 py-0.5 text-xs ${tone === "neutral" ? "opacity-70" : ""}`}>
                  <span>{e.service}</span><span className="tnum font-medium">{e.status === "ok" ? (e.region || "解锁") : e.status === "org" ? "自制" : "未解锁"}</span>
                </StatusPill>
              )
            })}
          </Cluster>
        </Stack>
      )}
    </section>
  )
}

export function GpuSection({ gpus }: { gpus?: GpuInfo[] }) {
  if (!gpus?.length) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<Gauge className="size-3.5" />} title={`GPU 算力与显存状态 (${gpus.length})`} />
      <Columns gap={2.5}>
        {gpus.map((gpu, idx) => {
          const vramPct = gpu.mem_total > 0 ? Math.min(100, (gpu.mem_used / gpu.mem_total) * 100) : 0
          return (
            <InfoCard key={`${gpu.name}-${idx}`} className="space-y-2">
              <Split>
                <span className="truncate font-medium" title={gpu.name}>{gpu.name}</span>
                <Row className="tnum shrink-0 text-[11px] text-muted-foreground">
                  {gpu.temp !== undefined && gpu.temp > 0 && <span className={levelTextClass(gpu.temp, 78, 88)}>{gpu.temp.toFixed(0)}°C</span>}
                  {gpu.power_w !== undefined && gpu.power_w > 0 && <span>{gpu.power_w.toFixed(0)}W</span>}
                </Row>
              </Split>
              <Stack space={1}>
                <Split align="stretch" gap={0} className="tnum text-[11px]"><span className="text-muted-foreground">核心利用率</span><span className={`font-medium ${levelTextClass(gpu.util, 85, 95)}`}>{gpu.util.toFixed(1)}%</span></Split>
                <UsageBar percent={gpu.util} warn={85} crit={95} />
              </Stack>
              {gpu.mem_total > 0 && (
                <Stack space={1}>
                  <Split align="stretch" gap={0} className="tnum text-[11px]"><span className="text-muted-foreground">显存 {bytes(gpu.mem_used)} / {bytes(gpu.mem_total)}</span><span className={`font-medium ${levelTextClass(vramPct, 85, 95)}`}>{vramPct.toFixed(1)}%</span></Split>
                  <UsageBar percent={vramPct} warn={85} crit={95} />
                </Stack>
              )}
            </InfoCard>
          )
        })}
      </Columns>
    </section>
  )
}

export function DiskList({ disks, totalUsed, totalSize }: { disks?: DiskMount[]; totalUsed: number; totalSize: number }) {
  const rows: DiskMount[] = disks?.length ? disks : totalSize > 0 ? [{ mount: "/", fs: "总磁盘", total: totalSize, used: totalUsed }] : []
  if (!rows.length) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<HardDrive className="size-3.5" />} title={`磁盘与挂载分区 (${rows.length})`} right={totalSize > 0 && <span className="tnum text-xs text-muted-foreground">总计 {bytes(totalUsed)} / {bytes(totalSize)}</span>} />
      <Columns gap={2}>
        {rows.map((disk) => {
          const pct = disk.total > 0 ? Math.min(100, (disk.used / disk.total) * 100) : 0
          return (
            <InfoCard key={`${disk.mount}-${disk.fs}`} className="py-2">
              <Split>
                <Row gap={1.5} className="min-w-0"><code className="truncate font-mono font-medium">{disk.mount}</code>{disk.fs && <StatusPill>{disk.fs}</StatusPill>}</Row>
                <span className={`tnum shrink-0 font-medium ${levelTextClass(pct, 80, 90)}`}>{pct.toFixed(1)}%</span>
              </Split>
              <div className="mt-1.5"><UsageBar percent={pct} warn={80} crit={90} /></div>
              <div className="tnum mt-1 text-[11px] text-muted-foreground">{bytes(disk.used)} / {bytes(disk.total)}</div>
            </InfoCard>
          )
        })}
      </Columns>
    </section>
  )
}

export function SmartSection({ smart }: { smart?: SmartInfo[] }) {
  if (!smart?.length) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<Disc className="size-3.5" />} title={`硬盘 S.M.A.R.T. 健康与磨损寿命 (${smart.length})`} />
      <Columns gap={2}>
        {smart.map((dev) => {
          const meta = SMART_TONES[dev.health ?? ""] ?? { tone: "neutral" as PillTone, label: "未知" }
          const remain = dev.wear_pct !== undefined ? Math.max(0, 100 - dev.wear_pct) : null
          const barColor = dev.wear_pct !== undefined ? (dev.wear_pct >= 90 ? "bg-over" : dev.wear_pct >= 75 ? "bg-near" : "bg-emerald-500") : undefined
          return (
            <InfoCard key={dev.device} className="space-y-1.5 py-2.5">
              <Split>
                <div className="min-w-0"><code className="font-mono font-medium">{dev.device}</code>{dev.model && <span className="ml-1.5 truncate text-muted-foreground">{dev.model}</span>}</div>
                <StatusPill tone={meta.tone} className="shrink-0">{meta.label}</StatusPill>
              </Split>
              <Cluster gap={0} className="tnum gap-x-3 gap-y-0.5 text-[11px] text-muted-foreground">
                {dev.temp !== undefined && dev.temp > 0 && <span className={levelTextClass(dev.temp, 55, 65)}>温度 {dev.temp.toFixed(0)}°C</span>}
                {dev.wear_pct !== undefined && <span className={levelTextClass(dev.wear_pct, 80, 92)}>已磨损 {dev.wear_pct}%（寿命 {remain}%）</span>}
                {dev.power_hours !== undefined && <span>通电 {dev.power_hours.toLocaleString()} h</span>}
              </Cluster>
              {remain !== null && <UsageBar percent={remain} barColor={barColor} />}
            </InfoCard>
          )
        })}
      </Columns>
    </section>
  )
}

export function ContainersSection({ containers, running, total }: { containers?: ContainerInfo[]; running?: number; total?: number }) {
  const rows = containers ?? [], totalCnt = total ?? rows.length, runningCnt = running ?? rows.filter((c) => c.state === "running").length
  if (!rows.length && !totalCnt) return null
  return (
    <section className="space-y-2.5">
      <SectionHeader icon={<Box className="size-3.5" />} title="Docker / Podman 容器" right={<span className="tnum text-xs text-muted-foreground">运行中 <span className="font-medium text-foreground">{runningCnt}</span> / {totalCnt}</span>} />
      {rows.length > 0 && (
        <div className="max-h-56 divide-y overflow-y-auto rounded-lg border bg-muted/20 px-3 [scrollbar-gutter:stable]">
          {rows.map((ctr) => {
            const tone: PillTone = ctr.state === "running" ? "ok" : ctr.state === "paused" ? "warn" : "crit"
            return (
              <Split key={ctr.name} className="py-2 text-xs">
                <Stack space={0.5} className="min-w-0">
                  <Row gap={1.5}><StatusPill tone={tone}>{ctr.state}</StatusPill><code className="truncate font-mono font-medium">{ctr.name}</code></Row>
                  {(ctr.image || ctr.status) && <div className="truncate text-[11px] text-muted-foreground">{[ctr.image, ctr.status].filter(Boolean).join(" · ")}</div>}
                </Stack>
                <div className="tnum shrink-0 text-right text-[11px] text-muted-foreground">{ctr.cpu !== undefined && <div>CPU {ctr.cpu.toFixed(1)}%</div>}{ctr.mem !== undefined && ctr.mem > 0 && <div>{bytes(ctr.mem)}</div>}</div>
              </Split>
            )
          })}
        </div>
      )}
    </section>
  )
}

export function NodeBadgeSection({ node, site }: { node: Node; site: string }) {
  const [scheme, setScheme] = useState<"dark" | "light">("dark")
  const svgUrl = `${site.replace(/\/$/, "")}/api/badge/node/${node.id}.svg?theme=${scheme}`
  return (
    <section className="space-y-2.5 rounded-xl border bg-muted/20 p-3.5">
      <Toolbar>
        <span className="flex items-center gap-1.5 text-xs font-medium"><Share2 className="size-3.5 text-muted-foreground" /> 单节点公开状态 SVG 徽章</span>
        {node.public && <Segments label="徽章配色" value={scheme} onPick={setScheme} options={[{ key: "dark", label: "暗色" }, { key: "light", label: "亮色" }]} />}
      </Toolbar>
      {node.public ? (
        <Stack space={2.5}>
          <div className="overflow-x-auto rounded-lg border bg-background/60 p-2.5"><img src={`/api/badge/node/${node.id}.svg?theme=${scheme}`} alt={`${node.name} 状态徽章`} className="h-5" /></div>
          <Cluster align="stretch">
            <Button size="xs" variant="outline" onClick={() => copy(`![${node.name}](${svgUrl})`, "已复制 Markdown 徽章代码")}><Copy className="size-3" /> 复制 Markdown</Button>
            <Button size="xs" variant="ghost" onClick={() => copy(svgUrl, "已复制 SVG 徽章直链")}>复制 SVG 链接</Button>
          </Cluster>
        </Stack>
      ) : <p className="text-xs text-muted-foreground">当前为私有节点（外部访问返回 404）。将节点设为「公开显示」并开放公开页后，可在此一键复制实时 SVG 状态徽章嵌入 README 或监控页。</p>}
    </section>
  )
}
