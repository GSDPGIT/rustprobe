import { Cluster, Split, Toolbar } from "@/components/Layout"
import { useState } from "preact/hooks"
import type { PublicPushMonitor } from "@/lib/api"
import { IconActivity, IconChevronRight } from "@/components/Glyphs"
import { cn } from "@/lib/cn"
import { useI18n } from "@/lib/i18n"

const HHMM = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
})

function formatPushClock(ts: number): string {
  if (!ts || ts <= 0) return ""
  const ms = ts < 1e12 ? ts * 1000 : ts
  return HHMM.format(ms)
}

function monitorStatus(m: PublicPushMonitor, isEn: boolean, isJa: boolean) {
  if (m.last_status === "fail" || m.last_status === "down") {
    return {
      tone: "fail" as const,
      dotClass: "bg-danger",
      badgeClass: "border-danger/35 bg-danger/[0.06] text-danger",
      statusText: m.last_status === "down"
        ? (isEn ? "Timeout" : isJa ? "タイムアウト" : "超时下线")
        : (isEn ? "Error" : isJa ? "異常" : "异常"),
    }
  }
  if (m.stale || m.last_status === "pending" || !m.last_push_at) {
    return {
      tone: "warn" as const,
      dotClass: "bg-warn",
      badgeClass: "border-warn/35 bg-warn/[0.06] text-warn",
      statusText: m.stale
        ? (isEn ? "Stale" : isJa ? "期限切れ" : "已过期")
        : (isEn ? "Pending" : isJa ? "待機中" : "等待上报"),
    }
  }
  return {
    tone: "ok" as const,
    dotClass: "bg-online dot-pulse",
    badgeClass: "border-online/30 bg-online/[0.05] text-online",
    statusText: m.last_ping_ms != null ? `${Math.round(m.last_ping_ms)} ms` : (isEn ? "OK" : isJa ? "正常" : "正常"),
  }
}

/**
 * Selects monitors visible in the top key-link strip:
 * 1. Hides card-only monitors (`group_name === "card"`), which stay on their bound node cards.
 * 2. When an `active` monitor carries the active exit tag in parentheses (e.g. `家庭→当前出口(DMIT-MALIBU)`),
 *    deduplicates the matching standby `exit:<TAG>` monitor from the top bar so the active exit appears
 *    only once in slot #1 while the remaining standby exits fill the other slots cleanly.
 */
export function selectTopStripMonitors(monitors: PublicPushMonitor[]): PublicPushMonitor[] {
  const activeMonitor = monitors.find((m) => (m.group_name || "").trim().toLowerCase() === "active")
  let activeExitKey = ""
  if (activeMonitor) {
    const match = activeMonitor.name.match(/[（(]([^()（）]+)[）)]/)
    if (match && match[1]) activeExitKey = match[1].trim().toLowerCase()
  }

  return monitors.filter((m) => {
    const grp = (m.group_name || "").trim().toLowerCase()
    if (grp === "card") return false
    if (activeExitKey && grp.startsWith("exit:")) {
      const exitKey = grp.slice(5).trim()
      if (exitKey && exitKey === activeExitKey) return false
    }
    return true
  })
}

/**
 * Global top key-link / proxy handshake status strip (Item 2).
 * Rendered in normal document flow right above `<Summary>` — NEVER fixed/floating.
 */
export function LinkHealthStrip({
  monitors,
  onOpenNode,
}: {
  monitors: PublicPushMonitor[]
  onOpenNode: (nodeId: number, tab?: "e2e") => void
}) {
  const [hoveredId, setHoveredId] = useState<number | null>(null)
  const { lang } = useI18n()
  const isEn = lang.startsWith("en")
  const isJa = lang.startsWith("ja")

  const visible = selectTopStripMonitors(monitors)
  if (visible.length === 0) return null

  return (
    <section
      aria-label={isEn ? "Key Links" : isJa ? "主要リンク" : "关键链路监控"}
      className="surface px-2.5 py-2"
    >
      <Cluster gap={0} className="gap-x-1.5 gap-y-1.5 md:flex-nowrap">
        <div className="inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap text-xs font-semibold text-foreground">
          <IconActivity className="size-3.5 text-brand" />
          <span>{isEn ? "Key Links" : isJa ? "主要リンク" : "关键链路监控"}</span>
        </div>

        <span aria-hidden="true" className="hidden h-3.5 w-px shrink-0 bg-border/70 md:block" />

        <Cluster shrinkable gap={1} className="flex-1 md:flex-nowrap">
          {visible.map((m, idx) => {
            const st = monitorStatus(m, isEn, isJa)
            const clockText = formatPushClock(m.last_push_at)
            const clickable = m.node_id !== null && m.node_id > 0

            const pillContent = (
              <>
                <span className={cn("size-2 shrink-0 rounded-full", st.dotClass)} />
                <span className="min-w-0 truncate font-medium text-foreground">{m.name}</span>
                <span className="tnum shrink-0 font-semibold">{st.statusText}</span>
                {clockText && (
                  <span className="tnum hidden shrink-0 text-[10px] text-muted-foreground sm:inline">
                    {clockText}
                    <span className="hidden xl:inline">{isEn ? "" : " 更新"}</span>
                  </span>
                )}
                {clickable && (
                  <IconChevronRight className="size-3 shrink-0 text-muted-foreground opacity-70" />
                )}
              </>
            )

            const popoverAlign =
              idx === 0
                ? "left-0"
                : idx === visible.length - 1
                  ? "right-0"
                  : "left-1/2 -translate-x-1/2"

            return (
              <div
                key={m.id}
                className="relative min-w-0 max-w-full flex-auto"
                onPointerEnter={() => setHoveredId(m.id)}
                onPointerLeave={() => setHoveredId((prev) => (prev === m.id ? null : prev))}
              >
                {clickable ? (
                  <button
                    type="button"
                    aria-label={`${m.name} ${st.statusText}`}
                    onClick={() => onOpenNode(m.node_id!, "e2e")}
                    className={cn(
                      "flex w-full min-w-0 items-center justify-center gap-1 whitespace-nowrap rounded-full border px-1.5 py-1 text-[11px] leading-none transition-all hover:ring-1 hover:ring-brand/40",
                      st.badgeClass,
                    )}
                  >
                    {pillContent}
                  </button>
                ) : (
                  <div
                    className={cn(
                      "flex w-full min-w-0 items-center justify-center gap-1 whitespace-nowrap rounded-full border px-1.5 py-1 text-[11px] leading-none",
                      st.badgeClass,
                    )}
                  >
                    {pillContent}
                  </div>
                )}

                {hoveredId === m.id && (
                  <div
                    className={cn(
                      "pointer-events-none absolute top-full z-30 mt-1.5 hidden w-64 max-w-[calc(100vw-2rem)] rounded-xl border border-border/80 bg-popover p-2.5 text-[11px] shadow-xl backdrop-blur-xs sm:block",
                      popoverAlign,
                    )}
                  >
                    <Split>
                      <span className="truncate font-semibold text-foreground">{m.name}</span>
                      <span className={cn("tnum shrink-0 font-semibold", st.tone === "ok" ? "text-online" : st.tone === "warn" ? "text-warn" : "text-danger")}>
                        {st.statusText}
                      </span>
                    </Split>
                    {clockText && (
                      <div className="tnum mt-0.5 text-[10px] text-muted-foreground">
                        {isEn ? `Updated: ${clockText}` : isJa ? `最終更新：${clockText}` : `最近上报：${clockText}`}
                      </div>
                    )}
                    {m.chain && (
                      <div className="mt-1 rounded-md bg-muted/60 px-2 py-1 text-[10.5px] leading-snug text-foreground/90">
                        {m.chain}
                      </div>
                    )}
                    {m.last_msg && (
                      <div className="mt-1 truncate text-[10.5px] text-muted-foreground">
                        {isEn ? `Reply: ${m.last_msg}` : isJa ? `応答：${m.last_msg}` : `返回：${m.last_msg}`}
                      </div>
                    )}
                    <Toolbar gap={1} className="tnum mt-1.5 border-t border-border/60 pt-1.5 text-[10px] text-muted-foreground">
                      <span>{isEn ? `Every ${m.interval_secs}s · Grace ${m.grace_secs}s` : isJa ? `間隔 ${m.interval_secs}s · 猶予 ${m.grace_secs}s` : `周期 ${m.interval_secs}s · 宽限 ${m.grace_secs}s`}</span>
                      <span>{isEn ? `Alert after ${m.alert_after}x` : isJa ? `連続 ${m.alert_after} 回失敗で通知` : `连续失败 ${m.alert_after} 次告警`}</span>
                    </Toolbar>
                  </div>
                )}
              </div>
            )
          })}
        </Cluster>
      </Cluster>
    </section>
  )
}
