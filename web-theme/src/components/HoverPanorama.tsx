import { Cluster, Columns, Row, Split, Stack, Tiles, Toolbar } from "@/components/Layout"
import type { ComponentChildren } from "preact"
import { useEffect, useState } from "preact/hooks"
import { fetchNodeHistory, peekNodeHistory, type HistoryResponse, type Node } from "@/lib/fleetClient"
import type { HoverPanoramaConfig, TargetCurrency } from "@/lib/appearanceSchema"
import type { HoverPopoverLayout } from "@/lib/hoverIntent"
import { carrierName, CountryFlag, IpNativeBadge, ipNativeStatus, isCrossRegionUnlock, RemarkPills, routePillClass, StatusBadge, unlockShortLabel } from "@/components/NodeSignals"
import { LatencyChart, ResourceCharts } from "@/components/TelemetryPlots"
import { IconArrowDown, IconArrowUp, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import {
  baseOf, bytes, cpuName, cycle, distroShort, expiresIn, FOREVER, isInMaintenance,
  money, monthlyCost, monthUsage, osName, pair, percent, rate, remainingValue, shortMoney, splitRemarks, trafficResetCountdown,
} from "@/lib/readings"

const WINDOWS = [{ hours: 1, label: "1小时" }, { hours: 6, label: "6小时" }, { hours: 24, label: "1天" }, { hours: 168, label: "7天" }] as const

type SummaryProps = {
  label: string
  children: ComponentChildren
  hint?: ComponentChildren
  highlight?: boolean
  traffic?: boolean
  arrows?: boolean
}

function Summary({ label, children, hint, highlight, traffic, arrows }: SummaryProps) {
  const muted = "text-[10px] text-muted-foreground"
  const inline = arrows && "flex items-center gap-1"
  return (
    <div className="rounded-md bg-muted/45 px-2.5 py-1.5">
      <div className={muted}>{label}</div>
      <div className={cn(traffic && "mt-0.5", inline, "font-semibold", highlight ? "text-online" : "text-foreground")}>
        {children}
      </div>
      {hint && <div className={cn(inline, muted)}>{hint}</div>}
    </div>
  )
}

function TrafficSummary({ label, rx, tx, base }: { label: string; rx: number; tx: number; base: 1000 | 1024 }) {
  const format = (value: number) => bytes(value, undefined, base)
  return (
    <Summary traffic label={label} hint={`↓${format(rx)} · ↑${format(tx)}`}>
      {format(rx + tx)}
    </Summary>
  )
}

const Block = ({ title, badge, extra, children, className }: { title: string; badge?: string | null; extra?: ComponentChildren; children: ComponentChildren; className?: string }) => (
  <div className={cn("rounded-lg border border-border/70 bg-card/70 p-3", className)}>
    <Toolbar className="mb-2">
      <Cluster gap={1.5}>
        <span className="text-[11px] font-semibold tracking-tight text-foreground">{title}</span>{extra}
      </Cluster>
      {badge && <span className="tnum text-[10px] text-muted-foreground">{badge}</span>}
    </Toolbar>
    {children}
  </div>
)

function collectAlerts(node: Node): { tone: "danger" | "warn"; title: string; detail: string }[] {
  const out: { tone: "danger" | "warn"; title: string; detail: string }[] = []
  const m = node.online ? node.metrics : null
  if (!node.online) out.push({ tone: isInMaintenance(node) ? "warn" : "danger", title: isInMaintenance(node) ? "节点维护中" : "节点离线", detail: isInMaintenance(node) ? "处于计划维护静音窗口" : "心跳超时，暂未收到实时上报" })
  if (node.net_diag === "ip_blocked") out.push({ tone: "danger", title: "跨境 IP 疑似被墙", detail: "ICMP/TCP 跨境不可达，节点本身仍在线" })
  else if (node.net_diag === "port_blocked") out.push({ tone: "warn", title: "服务端口阻断", detail: "ICMP 可达但目标服务端口不可连接" })
  if (node.rbl_hits?.length) out.push({ tone: "danger", title: `DNSBL 黑名单命中 ×${node.rbl_hits.length}`, detail: node.rbl_hits.join(", ") })
  if (!m) return out
  if ((m.oom_kills ?? 0) > 0) out.push({ tone: "danger", title: `OOM Kill ×${m.oom_kills}`, detail: "内核曾触发内存溢出强制终止进程" })
  const downSvcs = (m.services ?? []).filter((s) => !s.ok)
  if (downSvcs.length) out.push({ tone: "danger", title: `${downSvcs.length} 项守护服务异常`, detail: downSvcs.map((s) => `${s.name}(${s.detail || "down"})`).join(" · ") })
  if (m.cpu >= 85) out.push({ tone: m.cpu >= 95 ? "danger" : "warn", title: `CPU 高负载 ${m.cpu.toFixed(1)}%`, detail: `Load ${(m.load ?? []).map((v) => v.toFixed(2)).join(" ")}` })
  const memPct = percent(m.mem_used, m.mem_total), diskPct = percent(m.disk_used, m.disk_total)
  if (memPct >= 85) out.push({ tone: memPct >= 95 ? "danger" : "warn", title: `内存占用偏高 ${memPct.toFixed(1)}%`, detail: pair(m.mem_used, m.mem_total) })
  if (diskPct >= 85) out.push({ tone: diskPct >= 95 ? "danger" : "warn", title: `磁盘空间偏紧 ${diskPct.toFixed(1)}%`, detail: pair(m.disk_used, m.disk_total) })
  if (m.temp && m.temp >= 75) out.push({ tone: m.temp >= 85 ? "danger" : "warn", title: `CPU 温度偏高 ${Math.round(m.temp)}°C`, detail: "请注意散热与功耗" })
  const badZfs = (m.zfs ?? []).filter((z) => (z.health ?? "").toUpperCase() !== "ONLINE")
  if (badZfs.length) out.push({ tone: "danger", title: "ZFS 存储池降级", detail: badZfs.map((z) => `${z.name}:${z.health}`).join(" · ") })
  if (m.ups?.status && /OB|LB/i.test(m.ups.status)) out.push({ tone: "warn", title: "UPS 正在电池供电", detail: `${m.ups.status}${m.ups.charge_pct != null ? ` (${Math.round(m.ups.charge_pct)}%)` : ""}` })
  return out
}

export function HoverPanorama({ node, layout, hoverConfig, targetCurrency, popoverRef, onEnter, onLeave, onClose, onOpenDetail }: {
  node: Node; layout: HoverPopoverLayout; hoverConfig: HoverPanoramaConfig; targetCurrency: TargetCurrency
  popoverRef?: { current: HTMLDivElement | null }; onEnter: () => void; onLeave: (relatedTarget: EventTarget | null) => void
  onClose: () => void; onOpenDetail: (id: number) => void
}) {
  const needsHistory = hoverConfig.hover_show_latency || hoverConfig.hover_show_resources
  const historySeries: "all" | "metrics" | "ping" = hoverConfig.hover_show_latency && hoverConfig.hover_show_resources ? "all" : hoverConfig.hover_show_latency ? "ping" : "metrics"
  const [hours, setHours] = useState(24)
  const key = `${node.id}:${hours}:${historySeries}`
  const cachedData = needsHistory ? peekNodeHistory(node.id, hours, historySeries, 480) : null
  const [state, setState] = useState<{ key: string; data: HistoryResponse | null; err: string }>(() => ({ key: cachedData ? key : "", data: cachedData, err: "" }))

  useEffect(() => {
    if (!needsHistory) return
    const warm = peekNodeHistory(node.id, hours, historySeries, 480)
    if (warm) { setState({ key, data: warm, err: "" }); return }
    let active = true
    fetchNodeHistory(node.id, hours, historySeries, 480)
      .then((res) => { if (active) setState({ key, data: res, err: "" }) })
      .catch((e: Error) => { if (active) setState({ key, data: null, err: e.message }) })
    return () => { active = false }
  }, [node.id, hours, historySeries, key, needsHistory])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose() }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [onClose])

  const resolvedData = state.key === key ? state.data : cachedData
  const resolvedErr = state.key === key ? state.err : ""
  const loading = needsHistory && resolvedData === null && !resolvedErr && state.key !== key
  const m = node.online ? node.metrics : null, base = baseOf(node), routes = m?.routes ?? [], unlocks = m?.unlocks ?? []
  const alerts = hoverConfig.hover_show_alerts ? collectAlerts(node) : []
  const mUsed = monthUsage(node), resetDays = trafficResetCountdown(node.traffic_reset_day)
  const remVal = remainingValue(node, targetCurrency), moCost = monthlyCost(node, targetCurrency), expDays = expiresIn(node)
  const remarkTags = splitRemarks(node.public_remark || node.remark)

  return (
    <div ref={popoverRef} role="dialog" aria-label={`${node.name} 全景视图`}
      onMouseEnter={(e) => { e.stopPropagation(); onEnter() }} onMouseLeave={(e) => { e.stopPropagation(); onLeave(e.relatedTarget) }}
      className="fixed z-[45] overflow-visible"
      style={{ left: `${layout.left}px`, width: `${layout.width}px`, top: layout.top !== undefined ? `${layout.top}px` : undefined, bottom: layout.bottom !== undefined ? `${layout.bottom}px` : undefined }}>
      {layout.bridgeWidth > 0 && (
        <div aria-hidden="true" className="absolute" style={{
          left: `${layout.bridgeLeft}px`, width: `${layout.bridgeWidth}px`, height: `${layout.bridgeHeight}px`,
          top: layout.placement === "below" ? `${-layout.bridgeHeight}px` : undefined, bottom: layout.placement === "above" ? `${-layout.bridgeHeight}px` : undefined,
        }} />
      )}
      <div className="surface flex flex-col overflow-hidden shadow-2xl ring-1 ring-border/80" style={{ maxHeight: `${layout.maxHeight}px`, backgroundColor: "var(--popover)", backgroundImage: "none" }}>
        <Toolbar className="border-b border-border/75 px-4 py-2.5">
          <Row shrinkable>
            <CountryFlag code={node.country} />
            <span className="truncate text-sm font-semibold text-foreground">{node.name}</span>
            <StatusBadge node={node} />
            <span className="hidden truncate text-[11px] text-muted-foreground md:inline">
              {[distroShort(node.os), node.cpu_name ? `${cpuName(node.cpu_name)} ×${node.cpu_cores}核` : `${node.cpu_cores}核`].filter(Boolean).join(" · ")}
            </span>
          </Row>
          <Row>
            {needsHistory && (
              <div className="inline-flex rounded-lg bg-muted/70 p-0.5 text-[11px]">
                {WINDOWS.map((r) => (
                  <button key={r.hours} type="button" onClick={() => setHours(r.hours)}
                    className={cn("rounded-md px-2 py-0.5 font-medium transition-colors", hours === r.hours ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{r.label}</button>
                ))}
              </div>
            )}
            <button type="button" onClick={() => { onClose(); onOpenDetail(node.id) }} className="rounded-lg bg-primary px-2.5 py-1 text-xs font-medium text-primary-foreground shadow-2xs transition-opacity hover:opacity-90">完整详情 →</button>
            <button type="button" aria-label="关闭浮窗" onClick={onClose} className="inline-flex size-7 items-center justify-center rounded-lg border bg-card text-muted-foreground hover:text-foreground"><IconX className="size-3.5" /></button>
          </Row>
        </Toolbar>

        <Stack space={3} className="overflow-y-auto p-3.5">
          {(hoverConfig.hover_show_routes || hoverConfig.hover_show_unlocks) && (
            <div className={cn("grid gap-2.5", hoverConfig.hover_show_routes && hoverConfig.hover_show_unlocks && "md:grid-cols-2")}>
              {hoverConfig.hover_show_routes && (
                <Block title="三网回程路由" badge={routes.length ? `${routes.length} 条线路` : null}>
                  {routes.length ? (
                    <Columns columns={3} gap={1.5}>
                      {routes.map((r, i) => (
                        <div key={`${r.carrier}-${i}`} className="flex flex-col gap-0.5 rounded-md border border-border/60 bg-background/50 px-2.5 py-1.5">
                          <Split gap={1}>
                            <span className="text-[10.5px] font-semibold text-foreground">{carrierName(r.carrier)}</span>
                            <span className={cn("rounded px-1.5 py-px text-[10px] font-semibold ring-1 ring-inset", routePillClass(r.line))}>{r.line}</span>
                          </Split>
                          <Split gap={1} className="tnum text-[10px] text-muted-foreground">
                            <span className="truncate" title={r.detail}>{r.detail || "直连回程"}</span>
                            {r.rtt_ms != null && Number.isFinite(r.rtt_ms) && <span className="shrink-0 font-medium text-foreground/85">{Math.round(r.rtt_ms)}ms</span>}
                          </Split>
                        </div>
                      ))}
                    </Columns>
                  ) : <p className="text-[11px] text-muted-foreground">暂无回程路由数据</p>}
                </Block>
              )}
              {hoverConfig.hover_show_unlocks && (
                <Block title="流媒体 / AI 解锁" extra={<IpNativeBadge node={node} compact />}
                  badge={unlocks.length ? `${unlocks.filter((u) => u.status === "ok" || u.status === "org").length}/${unlocks.length} 可用` : null}>
                  {unlocks.length ? (
                    <Cluster align="stretch" gap={1.5}>
                      {unlocks.map((u, i) => {
                        const isOk = u.status === "ok", isOrg = u.status === "org", cross = isCrossRegionUnlock(node, u), isNative = ipNativeStatus(node)?.kind === "native"
                        const tip = isOk ? (cross ? "跨区 / DNS 解锁" : isNative ? "原生全量解锁" : "全量解锁") : isOrg ? "仅自制剧解锁" : "未解锁"
                        const cls = isOk ? (cross ? "bg-brand/12 text-brand ring-brand/28" : "bg-online/12 text-online ring-online/28") : isOrg ? "bg-warn/12 text-warn ring-warn/28" : "bg-muted/70 text-muted-foreground line-through opacity-75 ring-border"
                        return (
                          <span key={`${u.service}-${i}`} title={`${u.service}${u.region ? ` (${u.region})` : ""}: ${tip}`} className={cn("inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[10.5px] font-medium ring-1 ring-inset", cls)}>
                            <span>{unlockShortLabel(u)}</span>{isOrg && <span className="text-[9px] opacity-85">自制</span>}
                          </span>
                        )
                      })}
                    </Cluster>
                  ) : <p className="text-[11px] text-muted-foreground">暂无流媒体 / AI 解锁数据</p>}
                </Block>
              )}
            </div>
          )}

          {needsHistory && (loading ? (
            <div className="grid gap-3 md:grid-cols-2">
              {hoverConfig.hover_show_resources && [0, 1, 2, 3].map((i) => <div key={i} className="h-36 animate-pulse rounded-lg border border-border/60 bg-muted/40" />)}
              {hoverConfig.hover_show_latency && <div className="h-52 animate-pulse rounded-lg border border-border/60 bg-muted/40 md:col-span-2" />}
            </div>
          ) : resolvedErr ? (
            <div className="rounded-lg border border-danger/25 bg-danger/5 py-6 text-center text-xs text-danger">读取历史监控数据失败：{resolvedErr}</div>
          ) : resolvedData ? (
            <>
              {hoverConfig.hover_show_resources && (resolvedData.metrics.length > 0
                ? <ResourceCharts points={resolvedData.metrics} hours={hours} memTotal={node.mem_total} diskTotal={node.disk_total} compact />
                : <Block title="系统资源历史"><p className="text-[11px] text-muted-foreground">暂无该时间段的历史资源监控数据</p></Block>)}
              {hoverConfig.hover_show_latency && <LatencyChart ping={resolvedData.ping} probes={resolvedData.probes} loss={resolvedData.loss} probeMeta={resolvedData.probe_meta} hours={hours} compact embedded />}
            </>
          ) : null)}

          {hoverConfig.hover_show_hardware && (
            <Block title="硬件与系统规格" badge={node.agent_version ? `Agent v${node.agent_version}` : null}>
              <Tiles className="tnum text-[11px] sm:grid-cols-4">
                {[
                  { k: "处理器", v: node.cpu_name ? cpuName(node.cpu_name) : "—", sub: `${node.cpu_cores} 核 · ${node.arch || "—"}`, tip: node.cpu_name },
                  { k: "内存 / Swap", v: bytes(node.mem_total), sub: `Swap ${bytes(node.swap_total)}` },
                  { k: "磁盘与虚拟化", v: bytes(node.disk_total), sub: node.virt || "Baremetal", upper: true },
                  { k: "操作系统 / 内核", v: node.os ? osName(node.os) : "—", sub: node.kernel || "—", tip: node.os, subTip: node.kernel },
                ].map((item) => (
                  <div key={item.k} className="rounded-md bg-muted/45 px-2.5 py-1.5">
                    <div className="text-[10px] text-muted-foreground">{item.k}</div>
                    <div className="truncate font-medium text-foreground" title={item.tip}>{item.v}</div>
                    <div className={cn("truncate text-[10px] text-muted-foreground", item.upper && "uppercase")} title={item.subTip}>{item.sub}</div>
                  </div>
                ))}
              </Tiles>
              {m?.gpus && m.gpus.length > 0 && (
                <Cluster align="stretch" gap={1.5} className="mt-2 text-[10.5px]">
                  {m.gpus.map((g, i) => <span key={i} className="tnum rounded bg-brand/10 px-2 py-0.5 font-medium text-brand">GPU: {g.name} · {Math.round(g.util ?? 0)}%{g.temp != null && Number.isFinite(g.temp) ? ` · ${Math.round(g.temp)}°C` : ""}</span>)}
                </Cluster>
              )}
            </Block>
          )}

          {hoverConfig.hover_show_traffic && (
            <Block title="实时速率与流量汇总" badge={resetDays !== null ? (resetDays === 0 ? "今日重置" : `${resetDays} 天后重置`) : null}>
              <Tiles className="tnum text-[11px] sm:grid-cols-4">
                <Summary traffic arrows label="实时带宽" hint={
                  <><IconArrowUp className="size-3 text-brand" />{m ? rate(m.net_tx) : "—"}</>
                }>
                  <IconArrowDown className="size-3 text-online" />{m ? rate(m.net_rx) : "—"}
                </Summary>
                <TrafficSummary label="今日流量" rx={node.day_rx} tx={node.day_tx} base={base} />
                <Summary traffic label="当月用量" hint={node.traffic_limit > 0
                  ? `${percent(mUsed, node.traffic_limit).toFixed(1)}% 限额`
                  : "不限月流量"
                }>
                  {node.traffic_limit > 0 ? pair(mUsed, node.traffic_limit, base) : bytes(mUsed, undefined, base)}
                </Summary>
                <TrafficSummary label="累计总流量" rx={node.total_rx} tx={node.total_tx} base={base} />
              </Tiles>
            </Block>
          )}

          {hoverConfig.hover_show_containers && (
            <Block title="Docker 容器与进程概览" badge={m ? `TCP ${m.tcp ?? 0} · UDP ${m.udp ?? 0} · 进程 ${m.procs ?? 0}` : "节点离线"}>
              {m?.containers && m.containers.length > 0 ? (
                <Columns gap={1.5}>
                  {m.containers.slice(0, 8).map((c, idx) => (
                    <Split key={`${c.name}-${idx}`} className="tnum rounded-md border border-border/60 bg-background/50 px-2.5 py-1 text-[11px]">
                      <span className="inline-flex min-w-0 items-center gap-1.5">
                        <span className={cn("size-1.5 shrink-0 rounded-full", c.state === "running" ? "bg-online" : "bg-danger")} />
                        <span className="truncate font-medium text-foreground">{c.name}</span>
                      </span>
                      <span className="shrink-0 text-[10px] text-muted-foreground">{(c.cpu ?? 0).toFixed(1)}% · {bytes(c.mem ?? 0)}</span>
                    </Split>
                  ))}
                  {m.containers.length > 8 && <div className="col-span-full text-[10px] text-muted-foreground">另有 {m.containers.length - 8} 个容器，点击「完整详情」查看全部</div>}
                </Columns>
              ) : <p className="text-[11px] text-muted-foreground">{m ? "当前节点未上报运行中的 Docker 容器" : "节点离线，暂无容器与进程快照"}</p>}
            </Block>
          )}

          {hoverConfig.hover_show_alerts && (
            <Block title="健康告警明细" badge={alerts.length ? `${alerts.length} 项告警` : "健康"}>
              {alerts.length ? (
                <Stack space={1.5}>
                  {alerts.map((a, idx) => (
                    <div key={idx} className={cn("flex items-center justify-between gap-2 rounded-md border px-2.5 py-1.5 text-[11px]", a.tone === "danger" ? "border-danger/30 bg-danger/8 text-danger" : "border-warn/30 bg-warn/8 text-warn")}>
                      <span className="font-semibold">{a.title}</span><span className="truncate text-[10px] opacity-90">{a.detail}</span>
                    </div>
                  ))}
                </Stack>
              ) : <div className="inline-flex items-center gap-1.5 rounded-md bg-online/10 px-2.5 py-1 text-[11px] font-medium text-online"><span className="size-1.5 rounded-full bg-online" />全部健康指标正常 · 无活跃告警</div>}
            </Block>
          )}

          {hoverConfig.hover_show_billing && (
            <Block title="资产与账单估值" badge={targetCurrency}>
              <Tiles className="tnum text-[11px] sm:grid-cols-4">
                <Summary label="续费价格">
                  {node.price > 0 ? `${money(node.price, node.currency)} / ${cycle(node.billing_cycle)}` : "免费"}
                </Summary>
                <Summary label="折算月均 / 年费" hint={moCost > 0 && `年 ${shortMoney(moCost * 12, targetCurrency)}`}>
                  {moCost > 0 ? `${shortMoney(moCost, targetCurrency)}/月` : "—"}
                </Summary>
                <Summary label="剩余价值" highlight>
                  {remVal !== null && remVal > 0 ? shortMoney(remVal, targetCurrency) : "—"}
                </Summary>
                <Summary label="到期状态" hint={node.expires_at}>
                  {expDays === null ? FOREVER : expDays < 0 ? `已过期 ${-expDays} 天` : expDays === 0 ? "今日到期" : `剩 ${expDays} 天`}
                </Summary>
              </Tiles>
            </Block>
          )}

          {hoverConfig.hover_show_tags && (
            <Block title="节点标签与备注">
              <Cluster className="text-[11px]">
                <span className="rounded bg-muted px-2 py-0.5 text-muted-foreground">分组：{node.group || "未分组"}</span>
                {node.country && <span className="rounded bg-muted px-2 py-0.5 text-muted-foreground">地区：{node.country}</span>}
                {remarkTags.length > 0 ? <RemarkPills node={node} /> : <span className="text-muted-foreground">暂无自定义备注标签</span>}
              </Cluster>
            </Block>
          )}
        </Stack>
      </div>
    </div>
  )
}
