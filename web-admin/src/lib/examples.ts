import type * as Contract from "./types.ts"

const scriptLines = (...lines: string[]) => lines.join("\n")

export function pushCheckCurl(site: string, check: Pick<Contract.PushCheck, "token" | "push_url" | "url">): string {
  const origin = site.replace(/\/$/, "")
  const raw =
    check.push_url?.trim() ||
    check.url?.trim() ||
    `${origin}/api/push/${check.token?.trim() || "<TOKEN>"}`
  const resolved = raw.startsWith("/") ? `${origin}${raw}` : raw
  return `curl -fsS "${resolved.includes("?") ? resolved : `${resolved}?status=ok`}"`
}

const shSingleQuote = (s: string) => `'${s.replace(/'/g, "'\\''")}'`

export function pushCheckE2EScript(origin: string, token: string, targetUrl = "https://www.google.com/generate_204"): string {
  const base = origin.replace(/\/$/, "")
  const raw = token.trim()
  const endpoint = /^https?:\/\//.test(raw)
    ? raw.split("?")[0]
    : raw.startsWith("/")
      ? `${base}${raw.split("?")[0]}`
      : `${base}/api/push/${raw || "<TOKEN>"}`
  const target = targetUrl.trim() || "https://www.google.com/generate_204"
  return scriptLines(
    "#!/usr/bin/env bash",
    "# RustProbe 家庭→中转→落地 HTTP/TLS/Reality 端到端探测脚本（建议每 60s 执行）",
    `TARGET=${shSingleQuote(target)}`,
    `PUSH_URL=${shSingleQuote(endpoint)}`,
    '# 如需经本地代理 / Reality / Clash 出站，取消下行注释：',
    '# PROXY="socks5h://127.0.0.1:10808"',
    'CURL_ARGS=(-o /dev/null -sS --max-time 8 -w "%{http_code} %{time_total}")',
    '[ -n "${PROXY:-}" ] && CURL_ARGS+=(-x "$PROXY")',
    "",
    'OUT=$(LC_ALL=C curl "${CURL_ARGS[@]}" "$TARGET" 2>/dev/null)',
    "RC=$?",
    'CODE=$(printf "%s" "$OUT" | awk \'{print $1}\')',
    'MS=$(LC_ALL=C printf "%s" "$OUT" | awk \'{printf "%.0f", ($2 + 0) * 1000}\')',
    "",
    'if [ "$RC" -eq 0 ] && [ -n "$CODE" ] && [ "$CODE" -ge 200 ] && [ "$CODE" -lt 400 ]; then',
    '  curl -fsS --max-time 6 "${PUSH_URL}?status=ok&ping=${MS}" >/dev/null',
    "else",
    '  MSG=$([ "$RC" -ne 0 ] && echo "curl_err_${RC}" || echo "http_${CODE:-0}")',
    '  curl -fsS --max-time 6 "${PUSH_URL}?status=fail&ping=${MS:-0}&msg=${MSG}" >/dev/null',
    "fi",
    "",
    "# 1) crontab 每 60s 调度: * * * * * /usr/local/bin/rustprobe-e2e-probe.sh >/dev/null 2>&1",
    "# 2) 或使用 systemd timer (OnUnitActiveSec=60s) 定时触发上述脚本",
  )
}

export const scriptableEndpoint = (site: string) => `${site.replace(/\/$/, "")}/api/v1/scriptable.js`

export function buildScriptableWidget(site: string, apiKey = "rustprobe_YOUR_WIDGET_KEY", siteTitle = "RustProbe"): string {
  const origin = site.replace(/\/$/, "")
  const token = apiKey.trim() || "rustprobe_YOUR_WIDGET_KEY"
  const title = siteTitle.trim() || "RustProbe"
  return scriptLines(
    "// RustProbe iOS Scriptable 桌面小组件",
    `const HUB_URL = ${JSON.stringify(origin)};`,
    `const API_KEY = ${JSON.stringify(token)};`,
    `const SITE_TITLE = ${JSON.stringify(title)};`,
    "",
    "const req = new Request(`${HUB_URL}/api/v1/widget`);",
    "req.headers = { Authorization: `Bearer ${API_KEY}` };",
    "req.timeoutInterval = 8;",
    "const data = await req.loadJSON();",
    "const nodes = Array.isArray(data.nodes) ? data.nodes : [];",
    "const online = typeof data.summary?.online === 'number' ? data.summary.online : nodes.filter((n) => n.online).length;",
    "const total = typeof data.summary?.total === 'number' ? data.summary.total : nodes.length;",
    "",
    "const w = new ListWidget();",
    "w.backgroundColor = new Color('#0f172a');",
    "w.setPadding(12, 14, 12, 14);",
    "",
    "const head = w.addText(`${data.site_name || SITE_TITLE} · ${online}/${total} 在线`);",
    "head.font = Font.boldSystemFont(13);",
    "head.textColor = new Color('#f8fafc');",
    "w.addSpacer(6);",
    "",
    "for (const n of nodes.slice(0, 4)) {",
    "  const row = w.addStack();",
    "  row.layoutHorizontally();",
    "  const dot = row.addText(n.online ? '● ' : '○ ');",
    "  dot.font = Font.systemFont(11);",
    "  dot.textColor = new Color(n.online ? '#10b981' : '#ef4444');",
    "  const name = row.addText(n.name);",
    "  name.font = Font.mediumSystemFont(11);",
    "  name.textColor = new Color('#e2e8f0');",
    "  name.lineLimit = 1;",
    "  row.addSpacer();",
    "  const cpu = n.metrics && typeof n.metrics.cpu === 'number' ? `${Math.round(n.metrics.cpu)}%` : '--';",
    "  const stat = row.addText(cpu);",
    "  stat.font = Font.monospacedSystemFont(11, 'regular');",
    "  stat.textColor = new Color('#94a3b8');",
    "  w.addSpacer(3);",
    "}",
    "",
    "if (config.runsInWidget) Script.setWidget(w);",
    "else await w.presentMedium();",
    "Script.complete();",
  )
}
