import { Cluster, Columns, Row, Split, Stack, Tiles, Toolbar } from "@/components/Layout"
import type { ComponentChildren } from "preact"
import type { Node } from "@/lib/fleetClient"
import { carrierName, hasDnsCrossRegionUnlock, IpNativeBadge, ipNativeStatus, isCrossRegionUnlock, routePillClass, TempBadge } from "@/components/NodeSignals"
import { IconAlert, IconContainer, IconGpu, IconHardDrive, IconRoute, IconServer, IconShield, IconSparkles } from "@/components/Glyphs"
import { Meter, slaBarTone } from "@/components/UsageGauge"
import { cn } from "@/lib/classNames"
import { bytes, pair, percent, powerHoursText, uptime } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

export const hasHomelabTelemetry = (node: Node): boolean => {
  const m = node.online ? node.metrics : null
  return Boolean(m && (m.pve || m.ups || (m.zfs && m.zfs.length > 0)))
}

export const hasNetSecurityTelemetry = (node: Node): boolean => {
  const m = node.online ? node.metrics : null
  return Boolean((node.net_diag && node.net_diag !== "ok") || (node.rbl_hits && node.rbl_hits.length > 0) || (m?.ssh_failed && m.ssh_failed > 0))
}

const SectionFrame = ({ icon, title, meta, children }: { icon: ComponentChildren; title: ComponentChildren; meta?: ComponentChildren; children: ComponentChildren }) => (
  <Stack space={3} className="surface p-4">
    <Toolbar className="text-xs">
      <span className="inline-flex items-center gap-1.5 font-semibold text-foreground">{icon}{title}</span>
      {meta}
    </Toolbar>
    {children}
  </Stack>
)

function smartTone(raw: string) {
  const key = (raw || "ok").toLowerCase()
  if (["crit", "critical", "failed"].includes(key)) return { text: "CRIT 严重", cls: "bg-danger/15 text-danger ring-danger/30" }
  if (["warn", "warning"].includes(key)) return { text: "WARN 预警", cls: "bg-warn/16 text-warn ring-warn/35" }
  return { text: "OK 健康", cls: "bg-online/12 text-online ring-online/25" }
}

export function DetailedUptimeStrip({ bars, sla, online }: { bars?: number[] | null; sla?: number | null; online: boolean }) {
  const { t } = useI18n()
  const days = bars?.length === 30 ? bars : Array.from({ length: 30 }, (_, i) => (i === 29 ? (online ? 100 : 0) : 255))
  const now = Date.now()
  const tone = sla == null ? "text-muted-foreground" : sla >= 99 ? "text-online" : sla >= 95 ? "text-warn" : "text-danger"
  return (
    <div className="surface p-4">
      <Split className="mb-2.5">
        <Row>
          <span className="text-xs font-medium text-foreground">{t("sla30dTitle")}</span>
          <span className="text-[11px] text-muted-foreground">30d SLA</span>
        </Row>
        <span className={cn("tnum text-sm font-semibold", tone)}>{sla != null ? `${sla.toFixed(2)}%` : "统计中"}</span>
      </Split>
      <div className="grid grid-cols-30 gap-1">
        {days.map((val, idx) => {
          const day = new Date(now - (29 - idx) * 86_400_000).toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" })
          return <div key={idx} title={val === 255 ? `${day} · 未建档` : `${day} · 在线率 ${val}%`} className={cn("group relative h-7 rounded-[3px] transition-transform hover:scale-y-115", slaBarTone(val))} />
        })}
      </div>
      <Split align="stretch" gap={0} className="mt-1.5 text-[11px] text-muted-foreground"><span>29 天前</span><span>今日</span></Split>
    </div>
  )
}

export function HomelabAndSecurityGrid({ node }: { node: Node }) {
  const { t } = useI18n()
  const m = node.online ? node.metrics : null
  const showHomelab = hasHomelabTelemetry(node), showNetSec = hasNetSecurityTelemetry(node)
  if (!showHomelab && !showNetSec) return null

  const diagStates = [
    ["true_down", t("trueDown"), "Agent 失联且全网不可达"],
    ["port_blocked", t("portBlocked"), "ICMP 通但业务 TCP 阻断"],
    ["ip_blocked", t("ipBlocked"), "Agent 在线但跨境全阻断"],
  ] as const

  return (
    <div className={cn("grid gap-3.5", showHomelab && showNetSec ? "lg:grid-cols-2" : "grid-cols-1")}>
      {showHomelab && m && (
        <SectionFrame icon={<IconServer className="size-4 text-brand" />} title={t("homelabTitle")}
          meta={<span className="text-[11px] text-muted-foreground">{[m.pve && "Proxmox VE", m.ups && "NUT/APC UPS", m.zfs?.length && "ZFS Pool"].filter(Boolean).join(" · ")}</span>}>
          <Columns gap={3}>
            {m.pve && (
              <Stack space={2.5} className="rounded-xl border border-border/70 bg-muted/25 p-3 text-xs">
                <Split>
                  <span className="font-semibold text-foreground">Proxmox VE 虚拟化实例</span>
                  <span className="tnum rounded bg-brand/12 px-1.5 py-0.5 text-[10px] font-semibold text-brand">{m.pve.lxc_running + m.pve.qemu_running} / {m.pve.lxc_total + m.pve.qemu_total} 运行</span>
                </Split>
                <Tiles gap={3}>
                  <Meter label="LXC 容器" pct={m.pve.lxc_total > 0 ? percent(m.pve.lxc_running, m.pve.lxc_total) : 0} foot={`${m.pve.lxc_running} / ${m.pve.lxc_total}`} />
                  <Meter label="QEMU 虚拟机" pct={m.pve.qemu_total > 0 ? percent(m.pve.qemu_running, m.pve.qemu_total) : 0} foot={`${m.pve.qemu_running} / ${m.pve.qemu_total}`} />
                </Tiles>
              </Stack>
            )}
            {m.ups && (() => {
              const st = m.ups.status.toUpperCase()
              const upsCls = st.includes("LB") ? "bg-danger/15 text-danger ring-danger/30" : st.includes("OB") ? "bg-warn/16 text-warn ring-warn/32" : "bg-online/12 text-online ring-online/25"
              const foot = [m.ups.runtime_secs != null && `续航 ${uptime(m.ups.runtime_secs)}`, m.ups.load_pct != null && `负载 ${Math.round(m.ups.load_pct)}%`, m.ups.power_w != null && `${Math.round(m.ups.power_w)}W`].filter(Boolean).join(" · ")
              return (
                <Stack space={2.5} className="rounded-xl border border-border/70 bg-muted/25 p-3 text-xs">
                  <Split>
                    <span className="font-semibold text-foreground">UPS 不间断电源</span>
                    <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", upsCls)}>{st.includes("OB") ? t("upsOnBattery") : `⚡ ${m.ups.status}`}</span>
                  </Split>
                  <Meter label="电池电量" pct={m.ups.charge_pct ?? 100} foot={foot || "市电稳压保护中"} />
                </Stack>
              )
            })()}
          </Columns>
          {m.zfs && m.zfs.length > 0 && (
            <Columns gap={2.5}>
              {m.zfs.map((pool) => {
                const state = (pool.health || "ONLINE").toUpperCase()
                const cls = state === "ONLINE" ? "bg-online/12 text-online ring-online/25" : state === "DEGRADED" ? "bg-warn/16 text-warn ring-warn/32" : "bg-danger/15 text-danger ring-danger/30"
                return (
                  <Stack key={pool.name} space={2} className="rounded-xl border border-border/70 bg-muted/25 p-3 text-xs">
                    <Split>
                      <span className="font-mono font-semibold text-foreground">zpool · {pool.name}</span>
                      <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", cls)}>{state}</span>
                    </Split>
                    <Meter label="阵列已分配容量" pct={percent(pool.alloc, pool.size)} foot={pair(pool.alloc, pool.size)} />
                  </Stack>
                )
              })}
            </Columns>
          )}
        </SectionFrame>
      )}

      {showNetSec && (
        <SectionFrame icon={<IconShield className="size-4 text-warn" />} title={t("netSecTitle")}
          meta={<span className="text-[11px] text-muted-foreground">跨境可达性 / RBL 信誉 / SSH 审计</span>}>
          {node.net_diag && node.net_diag !== "ok" && (
            <Stack space={2} className="rounded-xl border border-border/70 bg-muted/25 p-3 text-xs">
              <Split>
                <span className="font-semibold text-foreground">跨境连通性三态诊断</span>
                <IconAlert className="size-3.5 text-warn" />
              </Split>
              <Tiles columns={3}>
                {diagStates.map(([key, label, desc]) => {
                  const active = node.net_diag === key
                  const boxCls = active ? (key === "port_blocked" ? "border-warn/45 bg-warn/12 text-warn" : "border-danger/45 bg-danger/12 text-danger") : "border-border/60 bg-background/40 text-muted-foreground opacity-55"
                  return (
                    <div key={key} className={cn("rounded-lg border p-2 transition-colors", boxCls)}>
                      <div className="font-semibold">{label}</div>
                      <div className="mt-0.5 text-[10px] leading-snug opacity-85">{desc}</div>
                    </div>
                  )
                })}
              </Tiles>
            </Stack>
          )}
          {node.rbl_hits && node.rbl_hits.length > 0 && (
            <Stack space={2} className="rounded-xl border border-danger/30 bg-danger/[0.04] p-3 text-xs">
              <Split>
                <span className="font-semibold text-foreground">IP 国际信誉黑名单 (RBL/DNSBL)</span>
                <span className="tnum rounded bg-danger/15 px-1.5 py-0.5 text-[10px] font-semibold text-danger">命中 {node.rbl_hits.length} 项</span>
              </Split>
              <Cluster align="stretch" gap={1.5}>
                {node.rbl_hits.map((zone) => <span key={zone} className="rounded-md bg-danger/14 px-2 py-0.5 font-mono text-[11px] font-medium text-danger ring-1 ring-inset ring-danger/28">{zone}</span>)}
              </Cluster>
            </Stack>
          )}
          {m?.ssh_failed !== undefined && m.ssh_failed > 0 && (
            <Split gap={3} className="rounded-xl border border-border/70 bg-muted/25 px-3.5 py-3 text-xs">
              <Row>
                <IconShield className="size-4 text-online" />
                <div>
                  <div className="font-semibold text-foreground">{t("sshBlockedLabel")}</div>
                  <div className="text-[10.5px] text-muted-foreground">/var/log/btmp · auth.log 实时安全审计</div>
                </div>
              </Row>
              <span className="tnum rounded-lg bg-warn/15 px-2.5 py-1 text-sm font-bold text-warn ring-1 ring-inset ring-warn/30">{m.ssh_failed.toLocaleString("en-US")} 次</span>
            </Split>
          )}
        </SectionFrame>
      )}
    </div>
  )
}

export function RouteUnlockGrid({ node }: { node: Node }) {
  const m = node.online ? node.metrics : null, routes = m?.routes ?? [], unlocks = m?.unlocks ?? []
  if (!routes.length && !unlocks.length) return null
  const ipNative = ipNativeStatus(node), hasCross = hasDnsCrossRegionUnlock(node, unlocks)
  const okCount = unlocks.filter((u) => u.status === "ok" || u.status === "org").length

  return (
    <div className={cn("grid gap-3.5", routes.length > 0 && unlocks.length > 0 ? "lg:grid-cols-2" : "grid-cols-1")}>
      {routes.length > 0 && (
        <SectionFrame icon={<IconRoute className="size-4 text-[oklch(0.74_0.15_80)]" />} title={`三网回程路由指纹 (${routes.length} 线路)`}
          meta={<span className="text-[11px] text-muted-foreground">回程 ASN / 下一跳指纹</span>}>
          <Columns columns={3} gap={2.5}>
            {routes.map((route, idx) => (
              <div key={`${route.carrier}-${idx}`} className="flex flex-col justify-between gap-2 rounded-xl border border-border/70 bg-muted/25 p-3">
                <Split gap={1.5}>
                  <span className="text-xs font-semibold text-foreground">{carrierName(route.carrier)} ({route.carrier})</span>
                  {route.rtt_ms != null && <span className="tnum rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium text-foreground/85">{route.rtt_ms} ms</span>}
                </Split>
                <div><span className={cn("inline-flex items-center rounded-md px-2 py-0.5 text-[11px] font-semibold ring-1 ring-inset", routePillClass(route.line))}>{route.line}</span></div>
                <div className="truncate font-mono text-[10.5px] text-muted-foreground" title={route.detail}>{route.detail || "直连路由"}</div>
              </div>
            ))}
          </Columns>
        </SectionFrame>
      )}

      {unlocks.length > 0 && (
        <Stack space={3} className="surface p-4">
          <Toolbar className="text-xs">
            <Cluster>
              <span className="inline-flex items-center gap-1.5 font-semibold text-foreground"><IconSparkles className="size-4 text-online" />流媒体与 AI 解锁检测</span>
              <IpNativeBadge node={node} />
              {hasCross && <span title="部分流媒体 / AI 解锁地区与节点地区不同，通常为 DNS 解锁或跨区出口" className="inline-flex items-center rounded-full bg-brand/12 px-2 py-0.5 text-[10.5px] font-semibold text-brand ring-1 ring-inset ring-brand/28">DNS 跨区解锁</span>}
            </Cluster>
            <span className="tnum text-[11px] text-muted-foreground">已解锁 {okCount} / {unlocks.length}</span>
          </Toolbar>
          <Tiles className="sm:grid-cols-3">
            {unlocks.map((u, idx) => {
              const ok = u.status === "ok", org = u.status === "org", cross = isCrossRegionUnlock(node, u)
              const desc = ok ? (cross ? "跨区 / DNS 解锁" : ipNative?.kind === "native" ? "原生全量解锁" : "全量解锁") : org ? "仅自制剧 (Org)" : "未解锁"
              const cardCls = ok ? (cross ? "border-brand/28 bg-brand/[0.04]" : "border-online/25 bg-online/[0.04]") : org ? "border-warn/30 bg-warn/[0.04]" : "border-border/70 bg-muted/20 opacity-75"
              const tagCls = ok ? (cross ? "bg-brand/14 text-brand ring-brand/28" : "bg-online/14 text-online ring-online/28") : org ? "bg-warn/15 text-warn ring-warn/30" : "bg-danger/12 text-danger ring-danger/25"
              return (
                <div key={`${u.service}-${idx}`} className={cn("flex items-center justify-between gap-2 rounded-xl border px-3 py-2.5 text-xs", cardCls)}>
                  <div className="min-w-0">
                    <div className="truncate font-semibold text-foreground">{u.service}</div>
                    <div className="mt-0.5 text-[10px] text-muted-foreground">{desc}</div>
                  </div>
                  <span className={cn("shrink-0 rounded-md px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", tagCls)}>
                    {ok ? (u.region ? `✓ ${u.region}` : "✓ OK") : org ? (u.region || "ORG") : "✕ NO"}
                  </span>
                </div>
              )
            })}
          </Tiles>
        </Stack>
      )}
    </div>
  )
}

export function ServiceAndHardwarePanels({ node }: { node: Node }) {
  const m = node.online ? node.metrics : null
  const services = m?.services ?? [], gpus = m?.gpus ?? [], smart = m?.smart ?? [], containers = m?.containers ?? []
  const cRunning = m?.containers_running ?? containers.filter((c) => c.state === "running").length
  const cTotal = m?.containers_total ?? containers.length
  const showServices = services.length > 0 || (m?.oom_kills !== undefined && m.oom_kills >= 0)

  return (
    <>
      {showServices && (
        <SectionFrame icon={<IconShield className="size-4 text-brand" />} title="关键服务进程守护与内核 OOM 健康"
          meta={
            <Cluster className="tnum text-[11px]">
              {m?.oom_kills !== undefined && (
                <span className={cn("inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 font-medium ring-1 ring-inset", m.oom_kills > 0 ? "bg-danger/14 font-semibold text-danger ring-danger/30" : "bg-online/12 text-online ring-online/25")}>
                  {m.oom_kills > 0 ? `⚠ 累计 OOM Kill ×${m.oom_kills}` : "✓ 内核零 OOM Kill"}
                </span>
              )}
              {services.length > 0 && <span className="rounded-full bg-muted px-2.5 py-0.5 font-medium text-foreground/85">正常 {services.filter((s) => s.ok).length} / 总计 {services.length}</span>}
            </Cluster>
          }>
          {services.length > 0 && (
            <Columns gap={2} className="lg:grid-cols-3 xl:grid-cols-4">
              {services.map((svc, idx) => (
                <div key={`${svc.target}-${idx}`} className={cn("flex items-center justify-between gap-2.5 rounded-xl border px-3 py-2.5 text-xs", svc.ok ? "border-border/70 bg-muted/20" : "border-danger/35 bg-danger/[0.05]")}>
                  <div className="min-w-0">
                    <Row gap={1.5}>
                      <span className={cn("size-2 shrink-0 rounded-full", svc.ok ? "bg-online dot-pulse" : "bg-danger")} />
                      <span className="truncate font-semibold text-foreground" title={svc.name}>{svc.name}</span>
                      <span className="rounded bg-muted px-1 py-px font-mono text-[9px] uppercase text-muted-foreground">{svc.kind}</span>
                    </Row>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground" title={svc.target}>{svc.target}</div>
                  </div>
                  <span className={cn("shrink-0 rounded px-1.5 py-0.5 text-[10px] font-semibold", svc.ok ? "bg-online/12 text-online" : "bg-danger/15 text-danger")}>{svc.detail || (svc.ok ? "active" : "down")}</span>
                </div>
              ))}
            </Columns>
          )}
        </SectionFrame>
      )}

      {(gpus.length > 0 || smart.length > 0) && (
        <div className={cn("grid gap-3.5", gpus.length > 0 && smart.length > 0 ? "lg:grid-cols-2" : "grid-cols-1")}>
          {gpus.length > 0 && (
            <SectionFrame icon={<IconGpu className="size-4 text-[oklch(0.64_0.20_300)]" />} title={`GPU 算力与显存监控 (${gpus.length} 卡)`}>
              <Columns gap={3}>
                {gpus.map((gpu, idx) => (
                  <Stack key={`${gpu.name}-${idx}`} space={2.5} className="rounded-xl border border-border/70 bg-muted/25 p-3">
                    <Split>
                      <span className="truncate text-xs font-semibold text-foreground" title={gpu.name}>{gpu.name}</span>
                      <Row gap={1.5} className="tnum shrink-0 text-[10px]">
                        <TempBadge temp={gpu.temp} />
                        {gpu.power_w !== undefined && gpu.power_w > 0 && <span className="rounded bg-muted px-1.5 py-0.5 font-medium text-foreground/85">{Math.round(gpu.power_w)}W</span>}
                      </Row>
                    </Split>
                    <Tiles gap={3}>
                      <Meter label="核心利用率" pct={gpu.util} foot="Shader / Tensor" />
                      <Meter label="VRAM 显存" pct={percent(gpu.mem_used, gpu.mem_total)} foot={pair(gpu.mem_used, gpu.mem_total)} />
                    </Tiles>
                  </Stack>
                ))}
              </Columns>
            </SectionFrame>
          )}
          {smart.length > 0 && (
            <SectionFrame icon={<IconHardDrive className="size-4 text-online" />} title={`物理硬盘 S.M.A.R.T. 健康寿命 (${smart.length} 盘)`}>
              <Columns gap={3}>
                {smart.map((disk) => {
                  const badge = smartTone(disk.health), wear = disk.wear_pct ?? 0
                  return (
                    <Stack key={disk.device} space={2.5} className="rounded-xl border border-border/70 bg-muted/25 p-3">
                      <Split align="start">
                        <div className="min-w-0">
                          <div className="truncate text-xs font-semibold text-foreground" title={disk.model}>{disk.model || disk.device}</div>
                          <div className="tnum mt-0.5 text-[11px] text-muted-foreground">/dev/{disk.device} · 通电 {powerHoursText(disk.power_hours)}</div>
                        </div>
                        <Row gap={1} className="shrink-0">
                          {disk.temp !== undefined && disk.temp > 0 && <TempBadge temp={disk.temp} />}
                          <span className={cn("rounded px-1.5 py-0.5 text-[10px] font-semibold ring-1 ring-inset", badge.cls)}>{badge.text}</span>
                        </Row>
                      </Split>
                      {disk.wear_pct !== undefined && <Meter label="闪存/介质磨损度" pct={wear} foot={`已磨损 ${wear}% · 剩余寿命 ${Math.max(0, 100 - wear)}%`} />}
                    </Stack>
                  )
                })}
              </Columns>
            </SectionFrame>
          )}
        </div>
      )}

      {containers.length > 0 && (
        <SectionFrame icon={<IconContainer className="size-4 text-[oklch(0.68_0.14_205)]" />} title="Docker / Podman 容器状态矩阵"
          meta={<span className="tnum rounded-full bg-muted px-2.5 py-0.5 text-[11px] font-medium text-foreground/85">运行中 {cRunning} / 总计 {cTotal}</span>}>
          <Columns gap={2} className="lg:grid-cols-3 xl:grid-cols-4">
            {containers.map((item) => {
              const up = item.state === "running"
              return (
                <div key={item.name} className={cn("flex flex-col justify-between gap-2 rounded-xl border p-3 text-xs transition-colors", up ? "border-border/70 bg-muted/20 hover:bg-muted/35" : "border-warn/35 bg-warn/[0.04]")}>
                  <Split align="start">
                    <div className="min-w-0">
                      <Row gap={1.5}>
                        <span className={cn("size-2 shrink-0 rounded-full", up ? "bg-online dot-pulse" : "bg-warn")} />
                        <span className="truncate font-semibold text-foreground" title={item.name}>{item.name}</span>
                      </Row>
                      {item.image && <div className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground" title={item.image}>{item.image}</div>}
                    </div>
                    <span className={cn("shrink-0 rounded px-1.5 py-px text-[10px] font-medium", up ? "bg-online/12 text-online" : "bg-warn/15 text-warn")}>{item.state}</span>
                  </Split>
                  <Split gap={0} className="tnum border-t border-border/50 pt-1.5 text-[11px] text-muted-foreground">
                    <span className="truncate">{item.status || "—"}</span>
                    <span className="shrink-0 font-medium text-foreground/90">CPU {item.cpu.toFixed(1)}% · {bytes(item.mem)}</span>
                  </Split>
                </div>
              )
            })}
          </Columns>
        </SectionFrame>
      )}
    </>
  )
}
