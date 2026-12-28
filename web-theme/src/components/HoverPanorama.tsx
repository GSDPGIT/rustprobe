import { useTimeRange } from "@/components/TimeRange"
import { useEscape, useSeries } from "@/lib/lifetime"
import { Box, Inline, Tracks, Action, Flow, Columns, Stack, Tiles, type ComponentChildren, inlineRow } from "@/components/Layout"
import { fetchNodeHistory, peekNodeHistory, type Node } from "@/lib/fleetClient"
import { hoverHistory, type HoverPanoramaConfig, type TargetCurrency } from "@/lib/appearanceSchema"
import type { HoverPopoverLayout } from "@/lib/hoverIntent"
import { carrierName, nodeHeading, IpNativeBadge, ipNativeStatus, isCrossRegionUnlock, RemarkPills, routePillClass, StatusBadge, unlockShortLabel } from "@/components/NodeSignals"
import { LatencyChart, ResourceCharts } from "@/components/TelemetryPlots"
import { IconArrowDown, IconArrowUp, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { poolState, upsTone } from "@/lib/hardware"
import { liveMetrics, baseOf, bytes, cpuName, cycle, distroShort, FOREVER, isInMaintenance, money, billingSnapshot, monthUsage, osName, pair, percent, rate, shortMoney, splitRemarks, trafficResetCountdown } from "@/lib/readings"

type Reading = { label: string; value: ComponentChildren; hint?: ComponentChildren; mode?: "traffic" | "rate" | "credit"; hardware?: { tip?: string; subTip?: string; upper?: boolean } }

const caption = "text-[10px] text-muted-foreground"
function summary({ label, value, hint, mode, hardware }: Reading) {
  const inline = mode === "rate" && "flex items-center gap-1"
  const emphasis = mode === "credit" ? "text-online" : "text-foreground"
  const main = hardware ? "truncate font-medium text-foreground"
    : cn((mode === "traffic" || mode === "rate") && "mt-0.5", inline, "font-semibold", emphasis)
  const sub = hardware ? cn("truncate", caption, hardware.upper && "uppercase") : cn(inline, caption)
  return <Box key={label} className="rounded-md bg-muted/45 px-2.5 py-1.5">
    <div className={caption}>{label}</div>
    <div className={main} title={hardware?.tip}>{value}</div>
    {hint && <div className={sub} title={hardware?.subTip}>{hint}</div>}
  </Box>
}

const summaryGrid = (rows: Reading[]) =>
  <Tiles className="tnum text-[11px] sm:grid-cols-4">{rows.map(summary)}</Tiles>

const Block = ({ title, badge, extra, children: body, className }: { title: string; badge?: string | null; extra?: ComponentChildren; children: ComponentChildren; className?: string }) => (
  <Box className={cn("rounded-lg border border-border/70 bg-card/70 p-3", className)}>
    <Flow wrap split className="mb-2">
      <Flow wrap gap={1.5}>
        <span className="text-[11px] font-semibold tracking-tight text-foreground">{title}</span>{extra}
      </Flow>
      {badge && <span className="tnum text-[10px] text-muted-foreground">{badge}</span>}
    </Flow>
    {body}
  </Box>
)

type Alert = { tone: "danger" | "warn"; title: string; detail: string }
function collectAlerts(node: Node, m: ReturnType<typeof liveMetrics>) {
  const items: Alert[] = []
  if (!node.online) items.push(isInMaintenance(node)
    ? { tone: "warn", title: "节点维护中", detail: "处于计划维护静音窗口" }
    : { tone: "danger", title: "节点离线", detail: "心跳超时，暂未收到实时上报" })
  if (node.net_diag === "ip_blocked") items.push({ tone: "danger", title: "跨境 IP 疑似被墙", detail: "ICMP/TCP 跨境不可达，节点本身仍在线" })
  else if (node.net_diag === "port_blocked") items.push({ tone: "warn", title: "服务端口阻断", detail: "ICMP 可达但目标服务端口不可连接" })
  if (node.rbl_hits?.length) items.push({ tone: "danger", title: `DNSBL 黑名单命中 ×${node.rbl_hits.length}`, detail: node.rbl_hits.join(", ") })
  if (!m) return items
  if ((m.oom_kills ?? 0) > 0) items.push({ tone: "danger", title: `OOM Kill ×${m.oom_kills}`, detail: "内核曾触发内存溢出强制终止进程" })
  const downSvcs = (m.services ?? []).filter((s) => !s.ok)
  if (downSvcs.length) items.push({ tone: "danger", title: `${downSvcs.length} 项守护服务异常`, detail: downSvcs.map((s) => `${s.name}(${s.detail || "down"})`).join(" · ") })
  if (m.cpu >= 85) items.push({ tone: m.cpu >= 95 ? "danger" : "warn", title: `CPU 高负载 ${m.cpu.toFixed(1)}%`, detail: `Load ${(m.load ?? []).map((v) => v.toFixed(2)).join(" ")}` })
  const memPct = percent(m.mem_used, m.mem_total), diskPct = percent(m.disk_used, m.disk_total)
  if (memPct >= 85) items.push({ tone: memPct >= 95 ? "danger" : "warn", title: `内存占用偏高 ${memPct.toFixed(1)}%`, detail: pair(m.mem_used, m.mem_total) })
  if (diskPct >= 85) items.push({ tone: diskPct >= 95 ? "danger" : "warn", title: `磁盘空间偏紧 ${diskPct.toFixed(1)}%`, detail: pair(m.disk_used, m.disk_total) })
  if (m.temp && m.temp >= 75) items.push({ tone: m.temp >= 85 ? "danger" : "warn", title: `CPU 温度偏高 ${Math.round(m.temp)}°C`, detail: "请注意散热与功耗" })
  const badZfs = (m.zfs ?? []).map(z => ({ name: z.name, ...poolState(z) })).filter(z => z.tone === "warn" || z.tone === "danger")
  if (badZfs.length) items.push({ tone: badZfs.some(z => z.tone === "danger") ? "danger" : "warn", title: "ZFS 存储池异常", detail: badZfs.map(z => `${z.name}: ${z.label}`).join(" · ") })
  if (m.ups?.status) {
    const tone = upsTone(m.ups.status)
    if (tone === "warn" || tone === "danger") items.push({ tone, title: tone === "warn" ? "UPS 正在电池供电" : "UPS 电量低", detail: `${m.ups.status}${m.ups.charge_pct != null ? ` (${Math.round(m.ups.charge_pct)}%)` : ""}` })
  }
  return items
}

export default function HoverPanorama({ node, layout, hoverConfig, targetCurrency, popoverRef, onEnter, onLeave, onClose, onOpenDetail }: {
  node: Node; layout: HoverPopoverLayout; hoverConfig: HoverPanoramaConfig; targetCurrency: TargetCurrency
  popoverRef?: { current: HTMLDivElement | null }; onEnter: () => void; onLeave: (relatedTarget: EventTarget | null) => void
  onClose: () => void; onOpenDetail: (id: number) => void
}) {
  const { needsHistory, series: historySeries } = hoverHistory(hoverConfig)
  const { hours, picker: timeChoices } = useTimeRange()
  const key = `${node.id}:${hours}:${historySeries}`
  const { data: resolvedData, err: resolvedErr, loading } = useSeries(
    key, () => fetchNodeHistory(node.id, hours, historySeries, 480), needsHistory,
    () => peekNodeHistory(node.id, hours, historySeries, 480),
  )
  useEscape(onClose)
  const m = liveMetrics(node), base = baseOf(node), routes = m?.routes ?? [], unlocks = m?.unlocks ?? []
  const volume = (n: number) => bytes(n, undefined, base)
  const traffic = (label: string, rx: number, tx: number): Reading => ({
    label, mode: "traffic", value: volume(rx + tx), hint: `↓${volume(rx)} · ↑${volume(tx)}`,
  })
  const alerts = hoverConfig.hover_show_alerts ? collectAlerts(node, m) : []
  const mUsed = monthUsage(node), resetDays = trafficResetCountdown(node.traffic_reset_day)
  const { days: expDays, monthly: moCost, remaining: remVal } = billingSnapshot(node, targetCurrency)
  const remarkTags = splitRemarks(node.public_remark || node.remark)

  const dialog = (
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
      <Flow column align="stretch" gap={0} className="surface overflow-hidden shadow-2xl ring-1 ring-border/80" style={{ maxHeight: `${layout.maxHeight}px`, backgroundColor: "var(--popover)", backgroundImage: "none" }}>
        <Flow wrap split className="border-b border-border/75 px-4 py-2.5">
          <Flow shrinkable>
            {nodeHeading(node, "truncate text-sm font-semibold text-foreground")}<StatusBadge node={node} />
            <span className="hidden truncate text-[11px] text-muted-foreground md:inline">{[distroShort(node.os), node.cpu_name ? `${cpuName(node.cpu_name)} ×${node.cpu_cores}核` : `${node.cpu_cores}核`].filter(Boolean).join(" · ")}</span>
          </Flow>
          <Flow>
            {needsHistory && (
              <Flow inline align="stretch" gap={0} className="rounded-lg bg-muted/70 p-0.5 text-[11px]">
                {timeChoices("compact")}
              </Flow>
            )}
            <Action onClick={() => { onClose(); onOpenDetail(node.id) }} className="rounded-lg bg-primary px-2.5 py-1 text-xs font-medium text-primary-foreground shadow-2xs transition-opacity hover:opacity-90">完整详情 →</Action>
            <Action layout="iconSm" aria-label="关闭浮窗" onClick={onClose} className="rounded-lg border bg-card text-muted-foreground hover:text-foreground"><IconX className="size-3.5" /></Action>
          </Flow>
        </Flow>

        <Stack space={3} className="overflow-y-auto p-3.5">
          {(hoverConfig.hover_show_routes || hoverConfig.hover_show_unlocks) && (
            <Tracks gap={2.5} className={cn(hoverConfig.hover_show_routes && hoverConfig.hover_show_unlocks && "md:grid-cols-2")}>
              {hoverConfig.hover_show_routes && (
                <Block title="三网回程路由" badge={routes.length ? `${routes.length} 条线路` : null}>
                  {routes.length ? (
                    <Columns columns={3} gap={1.5}>
                      {routes.map((r, i) => (
                        <Flow column align="stretch" gap={0.5} key={`${r.carrier}-${i}`} className="rounded-md border border-border/60 bg-background/50 px-2.5 py-1.5">
                          <Flow split gap={1}>
                            <span className="text-[10.5px] font-semibold text-foreground">{carrierName(r.carrier)}</span>
                            <span className={cn("rounded px-1.5 py-px text-[10px] font-semibold ring-1 ring-inset", routePillClass(r.line))}>{r.line}</span>
                          </Flow>
                          <Flow split gap={1} className="tnum text-[10px] text-muted-foreground">
                            <span className="truncate" title={r.detail}>{r.detail || "直连回程"}</span>
                            {r.rtt_ms != null && Number.isFinite(r.rtt_ms) && <span className="shrink-0 font-medium text-foreground/85">{Math.round(r.rtt_ms)}ms</span>}
                          </Flow>
                        </Flow>
                      ))}
                    </Columns>
                  ) : <p className="text-[11px] text-muted-foreground">暂无回程路由数据</p>}
                </Block>
              )}
              {hoverConfig.hover_show_unlocks && (
                <Block title="流媒体 / AI 解锁" extra={<IpNativeBadge node={node} compact />}
                  badge={unlocks.length ? `${unlocks.filter((u) => u.status === "ok" || u.status === "org").length}/${unlocks.length} 可用` : null}>
                  {unlocks.length ? (
                    <Flow wrap align="stretch" gap={1.5}>
                      {unlocks.map((u, i) => {
                        const isOk = u.status === "ok", isOrg = u.status === "org", cross = isCrossRegionUnlock(node, u), isNative = ipNativeStatus(node)?.kind === "native"
                        const tip = isOk ? (cross ? "跨区 / DNS 解锁" : isNative ? "原生全量解锁" : "全量解锁") : isOrg ? "仅自制剧解锁" : "未解锁"
                        const cls = isOk ? (cross ? "bg-brand/12 text-brand ring-brand/28" : "bg-online/12 text-online ring-online/28") : isOrg ? "bg-warn/12 text-warn ring-warn/28" : "bg-muted/70 text-muted-foreground line-through opacity-75 ring-border"
                        return inlineRow({
                          key: `${u.service}-${i}`,
                          title: `${u.service}${u.region ? ` (${u.region})` : ""}: ${tip}`,
                          className: cn("rounded-md px-2 py-0.5 text-[10.5px] font-medium ring-1 ring-inset", cls),
                        },
                          <span>{unlockShortLabel(u)}</span>,
                          isOrg && <span className="text-[9px] opacity-85">自制</span>,
                        )
                      })}
                    </Flow>
                  ) : <p className="text-[11px] text-muted-foreground">暂无流媒体 / AI 解锁数据</p>}
                </Block>
              )}
            </Tracks>
          )}

          {needsHistory && (loading ? (
            <Tracks gap={3} className="md:grid-cols-2">
              {hoverConfig.hover_show_resources && [0, 1, 2, 3].map((i) => <div key={i} className="h-36 animate-pulse rounded-lg border border-border/60 bg-muted/40" />)}
              {hoverConfig.hover_show_latency && <div className="h-52 animate-pulse rounded-lg border border-border/60 bg-muted/40 md:col-span-2" />}
            </Tracks>
          ) : resolvedErr ? (
            <div className="rounded-lg border border-danger/25 bg-danger/5 py-6 text-center text-xs text-danger">读取历史监控数据失败：{resolvedErr}</div>
          ) : resolvedData ? (
            <>
              {resolvedData.unavailable && <p className="text-xs text-danger">
                {resolvedData.unavailable === "metrics" ? "系统资源采样无效" : "探测采样无效"}，请重新打开或进入详情重试。
              </p>}
              {hoverConfig.hover_show_resources && resolvedData.unavailable !== "metrics" && (resolvedData.metrics.length > 0
                ? <ResourceCharts points={resolvedData.metrics} hours={hours} memTotal={node.mem_total} diskTotal={node.disk_total} compact />
                : <Block title="系统资源历史"><p className="text-[11px] text-muted-foreground">暂无该时间段的历史资源监控数据</p></Block>)}
              {hoverConfig.hover_show_latency && resolvedData.unavailable !== "ping" && <LatencyChart ping={resolvedData.ping} probes={resolvedData.probes} loss={resolvedData.loss} unavailableProbes={resolvedData.unavailableProbes} probeMeta={resolvedData.probe_meta} hours={hours} compact embedded />}
            </>
          ) : null)}

          {hoverConfig.hover_show_hardware && (
            <Block title="硬件与系统规格" badge={node.agent_version ? `Agent v${node.agent_version}` : null}>
              {summaryGrid([
                { label: "处理器", value: node.cpu_name ? cpuName(node.cpu_name) : "—",
                  hint: `${node.cpu_cores} 核 · ${node.arch || "—"}`, hardware: { tip: node.cpu_name } },
                { label: "内存 / Swap", value: bytes(node.mem_total), hint: `Swap ${bytes(node.swap_total)}`, hardware: {} },
                { label: "磁盘与虚拟化", value: bytes(node.disk_total), hint: node.virt || "Baremetal", hardware: { upper: true } },
                { label: "操作系统 / 内核", value: node.os ? osName(node.os) : "—", hint: node.kernel || "—",
                  hardware: { tip: node.os, subTip: node.kernel } },
              ])}
              {m?.gpus && m.gpus.length > 0 && (
                <Flow wrap align="stretch" gap={1.5} className="mt-2 text-[10.5px]">
                  {m.gpus.map((g, i) => <span key={i} className="tnum rounded bg-brand/10 px-2 py-0.5 font-medium text-brand">GPU: {g.name} · {Math.round(g.util ?? 0)}%{g.temp != null && Number.isFinite(g.temp) ? ` · ${Math.round(g.temp)}°C` : ""}</span>)}
                </Flow>
              )}
            </Block>
          )}

          {hoverConfig.hover_show_traffic && (
            <Block title="实时速率与流量汇总" badge={resetDays !== null ? (resetDays === 0 ? "今日重置" : `${resetDays} 天后重置`) : null}>
              {summaryGrid([
                { label: "实时带宽", mode: "rate",
                  value: <><IconArrowDown className="size-3 text-online" />{m ? rate(m.net_rx) : "—"}</>,
                  hint: <><IconArrowUp className="size-3 text-brand" />{m ? rate(m.net_tx) : "—"}</> },
                traffic("今日流量", node.day_rx, node.day_tx),
                { label: "当月用量", mode: "traffic",
                  value: node.traffic_limit > 0 ? pair(mUsed, node.traffic_limit, base) : volume(mUsed),
                  hint: node.traffic_limit > 0 ? `${percent(mUsed, node.traffic_limit).toFixed(1)}% 限额` : "不限月流量" },
                traffic("累计总流量", node.total_rx, node.total_tx),
              ])}
            </Block>
          )}

          {hoverConfig.hover_show_containers && (
            <Block title="Docker 容器与进程概览" badge={m ? `TCP ${m.tcp ?? 0} · UDP ${m.udp ?? 0} · 进程 ${m.procs ?? 0}` : "节点离线"}>
              {m?.containers && m.containers.length > 0 ? (
                <Columns gap={1.5}>
                  {m.containers.slice(0, 8).map((c, idx) => (
                    <Flow split key={`${c.name}-${idx}`} className="tnum rounded-md border border-border/60 bg-background/50 px-2.5 py-1 text-[11px]">
                      <Inline shrinkable gap={1.5}>
                        <span className={cn("size-1.5 shrink-0 rounded-full", c.state === "running" ? "bg-online" : "bg-danger")} />
                        <span className="truncate font-medium text-foreground">{c.name}</span>
                      </Inline>
                      <span className="shrink-0 text-[10px] text-muted-foreground">{(c.cpu ?? 0).toFixed(1)}% · {bytes(c.mem ?? 0)}</span>
                    </Flow>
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
                    <Flow key={idx} split className={cn("rounded-md border px-2.5 py-1.5 text-[11px]", a.tone === "danger" ? "border-danger/30 bg-danger/8 text-danger" : "border-warn/30 bg-warn/8 text-warn")}>
                      <span className="font-semibold">{a.title}</span><span className="truncate text-[10px] opacity-90">{a.detail}</span>
                    </Flow>
                  ))}
                </Stack>
              ) : <Flow inline gap={1.5} className="rounded-md bg-online/10 px-2.5 py-1 text-[11px] font-medium text-online"><span className="size-1.5 rounded-full bg-online" />全部健康指标正常 · 无活跃告警</Flow>}
            </Block>
          )}

          {hoverConfig.hover_show_billing && (
            <Block title="资产与账单估值" badge={targetCurrency}>
              {summaryGrid([
                { label: "续费价格", value: node.price > 0 ? `${money(node.price, node.currency)} / ${cycle(node.billing_cycle)}` : "免费" },
                { label: "折算月均 / 年费", value: moCost > 0 ? `${shortMoney(moCost, targetCurrency)}/月` : "—",
                  hint: moCost > 0 && `年 ${shortMoney(moCost * 12, targetCurrency)}` },
                { label: "剩余价值", mode: "credit", value: remVal !== null && remVal > 0 ? shortMoney(remVal, targetCurrency) : "—" },
                { label: "到期状态", hint: node.expires_at,
                  value: expDays === null ? FOREVER : expDays < 0 ? `已过期 ${-expDays} 天` : expDays === 0 ? "今日到期" : `剩 ${expDays} 天` },
              ])}
            </Block>
          )}

          {hoverConfig.hover_show_tags && (
            <Block title="节点标签与备注">
              <Flow wrap className="text-[11px]">
                <span className="rounded bg-muted px-2 py-0.5 text-muted-foreground">分组：{node.group || "未分组"}</span>
                {node.country && <span className="rounded bg-muted px-2 py-0.5 text-muted-foreground">地区：{node.country}</span>}
                {remarkTags.length > 0 ? <RemarkPills node={node} /> : <span className="text-muted-foreground">暂无自定义备注标签</span>}
              </Flow>
            </Block>
          )}
        </Stack>
      </Flow></div>
  )
  return dialog
}
