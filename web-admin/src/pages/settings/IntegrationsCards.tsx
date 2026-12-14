import { useCallback, useEffect, useState } from "react"
import { Copy, Download, KeyRound, Plus, ShieldCheck, Smartphone, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, Command, ConfirmDialog, copy, TextField } from "@/components/FieldKit"
import { FlexItem, Flow, Badge, Button, Card, Stack } from "@/components/ui"
import { api, buildScriptableWidget, scriptableEndpoint, type ApiKeyItem } from "@/lib/controlClient"
import { normalizePubkeyHex } from "@/lib/ed25519"
import { downloadBlobFile } from "@/pages/shared/PagePrimitives"

const SCOPE_OPTS = [["metrics", "Prometheus", "metrics"], ["read", "舰队 OpenAPI", "read"], ["widget", "小组件", "widget"]] as const

export function OpsPubkeyCard({ pubkey, onChangePubkey, onSavePubkey }: { pubkey: string; onChangePubkey: (v: string) => void; onSavePubkey: (hex: string) => Promise<boolean> }) {
  const [saving, setSaving] = useState(false)
  async function saveKey() {
    let hex = ""
    try { hex = normalizePubkeyHex(pubkey) } catch (err) { return void toast.error((err as Error).message) }
    setSaving(true)
    try { onChangePubkey(hex); await onSavePubkey(hex) } finally { setSaving(false) }
  }
  return (
    <Card variant="panel">
      <FlexItem>
        <Flow><ShieldCheck className="size-4 text-muted-foreground" /><h3 className="text-sm font-medium">零信任安全轻运维公钥 (ops_pubkey)</h3><Badge variant={pubkey.trim() ? "secondary" : "outline"}>{pubkey.trim() ? "已配置公钥" : "未配置"}</Badge></Flow>
        <p className="mt-1 text-xs leading-relaxed text-muted-foreground">在管理员电脑的受保护目录运行 <code>rustprobe-agent ops-keygen ops-key.pem</code>，将输出的公钥填在下方。私钥文件由本机签名器使用。</p>
      </FlexItem>
      <TextField
        label="管理员 Ed25519 公钥"
        hint="64 位十六进制（或 43 位 Base64URL）。保存后，「节点 → 安装 Agent」对话框将自动附带 --admin-pubkey 参数。"
        spellCheck={false}
        className="font-mono text-xs"
        value={pubkey}
        onValue={onChangePubkey}
        placeholder="例如：8f3a19c204b1e7d0...（64 位十六进制公钥）"
      />
      <Flow wrap>
        <Button size="sm" disabled={saving} onClick={() => void saveKey()}>保存运维公钥</Button>
        {pubkey.trim() && <Button size="sm" variant="ghost" disabled={saving} onClick={() => { onChangePubkey(""); void onSavePubkey("") }}>清除公钥</Button>}
      </Flow>
    </Card>
  )
}

export function ReadonlyApiKeysCard({ site, onKeyIssued }: { site: string; onKeyIssued?: (key: string) => void }) {
  const [keys, setKeys] = useState<ApiKeyItem[] | null>(null), [label, setLabel] = useState("")
  const [scopes, setScopes] = useState({ metrics: true, read: true, widget: false }), [busy, setBusy] = useState(false)
  const [issued, setIssued] = useState<{ name: string; key: string; scopes: string } | null>(null)
  const [pendingDelete, setPendingDelete] = useState<ApiKeyItem | null>(null), [revoking, setRevoking] = useState(false)

  const refresh = useCallback(() => {
    void api<{ keys?: ApiKeyItem[] } | ApiKeyItem[]>("/api-keys").then((r) => setKeys(Array.isArray(r) ? r : (r.keys ?? []))).catch(() => setKeys((p) => p ?? []))
  }, [])
  useEffect(() => { refresh() }, [refresh])

  async function issueKey(ev: React.FormEvent) {
    ev.preventDefault()
    if (!label.trim()) return void toast.error("请填写密钥用途名称，例如 Grafana")
    const picked = (["metrics", "read", "widget"] as const).filter((k) => scopes[k]).join(",")
    if (!picked) return void toast.error("请至少勾选一项访问权限")
    setBusy(true)
    try {
      const created = await api<{ id: number; name: string; prefix: string; scopes: string; key: string }>("/api-keys", { method: "POST", body: JSON.stringify({ name: label.trim(), scopes: picked }) })
      setIssued({ name: created.name, key: created.key, scopes: created.scopes })
      if (created.scopes.split(",").every((s) => s === "widget")) onKeyIssued?.(created.key)
      setLabel(""); toast.success("只读 API 密钥已签发，请复制保存"); refresh()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }
  async function confirmRevoke() {
    if (!pendingDelete) return
    setRevoking(true)
    try { await api(`/api-keys/${pendingDelete.id}`, { method: "DELETE" }); toast.success(`已吊销密钥「${pendingDelete.name}」`); setPendingDelete(null); refresh() }
    catch (err) { toast.error((err as Error).message) } finally { setRevoking(false) }
  }

  const origin = site.replace(/\/$/, "")
  let scheme = "https", host = "probe.example.com"
  try { const u = new URL(origin); scheme = u.protocol === "http:" ? "http" : "https"; host = u.host || host } catch {}
  const promYaml = issued ? `scrape_configs:\n  - job_name: "rustprobe"\n    metrics_path: "/api/metrics"\n    scheme: "${scheme}"\n    authorization:\n      credentials: "${issued.key}"\n    static_configs:\n      - targets: ["${host}"]` : ""
  const fleetCurl = issued ? `curl -fsSL -H "Authorization: Bearer ${issued.key}" ${origin}/api/v1/fleet` : ""

  return (
    <Card variant="panel">
      <div>
        <Flow>
          <KeyRound className="size-4 text-muted-foreground" /><h3 className="text-sm font-medium">Prometheus 指标与只读 OpenAPI 密钥</h3>
          {keys && keys.length > 0 && <Badge variant="secondary" className="tnum font-normal">{keys.length} 个有效密钥</Badge>}
        </Flow>
        <p className="mt-1 text-xs leading-relaxed text-muted-foreground">签发受限只读令牌 <code>rustprobe_...</code>，供 Prometheus / VictoriaMetrics 抓取 <code>/api/metrics</code> 或供 Homepage / 外部面板读取 <code>/api/v1/fleet</code>。</p>
      </div>

      <form onSubmit={(ev) => void issueKey(ev)} className="flex flex-wrap items-end gap-3 rounded-xl border bg-muted/20 p-3.5">
        <TextField
          label="密钥备注名称"
          fieldClassName="min-w-44 flex-1"
          maxLength={40}
          className="bg-background"
          value={label}
          onValue={setLabel}
          placeholder="例如：Prometheus / Grafana"
        />
        <Flow gap={3} className="pb-2 text-xs">
          {SCOPE_OPTS.map(([key, title, code]) => (
            <label key={key} className="inline-flex cursor-pointer items-center gap-1.5">
              <input type="checkbox" checked={scopes[key]} onChange={(e) => setScopes((p) => ({ ...p, [key]: e.target.checked }))} className="accent-primary" />
              <span>{title} (<code>{code}</code>)</span>
            </label>
          ))}
        </Flow>
        <Button type="submit" size="sm" className="h-9" disabled={busy}><Plus className="size-4" /> {busy ? "签发中…" : "生成密钥"}</Button>
      </form>

      {issued && (
        <Stack space={3} className="rounded-xl border border-emerald-500/35 bg-emerald-500/5 p-4 text-xs">
          <Flow wrap split>
            <span className="font-medium text-emerald-700 dark:text-emerald-300">新密钥「{issued.name}」已生成（仅显示此一次，数据库仅存哈希）：</span>
            <Button size="xs" variant="outline" onClick={() => copy(issued.key, "已复制 API 密钥")}><Copy className="size-3" /> 复制令牌</Button>
          </Flow>
          <Command className="bg-background font-mono">{issued.key}</Command>
          {issued.scopes.includes("metrics") && (
            <Stack space={1}>
              <Flow split gap={0} className="text-muted-foreground"><span>prometheus.yml 抓取配置示例：</span><button type="button" onClick={() => copy(promYaml, "已复制 prometheus.yml 配置片段")} className="text-foreground hover:underline">复制配置</button></Flow>
              <Command className="bg-background">{promYaml}</Command>
            </Stack>
          )}
          {issued.scopes.includes("read") && (
            <Stack space={1}>
              <Flow split gap={0} className="text-muted-foreground"><span>只读舰队 JSON OpenAPI 调用示例：</span><button type="button" onClick={() => copy(fleetCurl, "已复制 curl 示例命令")} className="text-foreground hover:underline">复制命令</button></Flow>
              <Command className="bg-background">{fleetCurl}</Command>
            </Stack>
          )}
        </Stack>
      )}

      {keys && keys.length > 0 && (
        <div className="divide-y rounded-xl border bg-muted/15 px-3.5">
          {keys.map((item) => (
            <Flow split key={item.id} gap={3} className="py-2.5 text-xs">
              <Stack space={0.5} className="min-w-0">
                <Flow wrap>
                  <span className="text-sm font-medium">{item.name}</span>
                  <code className="tnum rounded bg-muted px-1.5 py-0.5 font-mono text-[11px]">{item.prefix}…</code>
                  {item.scopes.split(",").filter(Boolean).map((sc) => <Badge key={sc} variant="outline" className="px-1.5 py-0 text-[10px] font-normal">{sc}</Badge>)}
                </Flow>
                <div className="tnum text-muted-foreground">创建于 {new Date(item.created_at * 1000).toLocaleString("zh-CN")} · {item.last_used_at ? `最近调用 ${new Date(item.last_used_at * 1000).toLocaleString("zh-CN")}` : "尚未调用"}</div>
              </Stack>
              <Button size="icon" variant="ghost" title="吊销此密钥" aria-label="吊销此密钥" onClick={() => setPendingDelete(item)}><Trash2 className="size-4 text-destructive" /></Button>
            </Flow>
          ))}
        </div>
      )}
      {pendingDelete && <ConfirmDialog title={`吊销 API 密钥「${pendingDelete.name}」？`} description="吊销后使用该密钥抓取 /api/metrics 或 /api/v1/fleet 的外部服务将立即收到 401 拒绝。" confirmLabel="确认吊销" busy={revoking} onClose={() => setPendingDelete(null)} onConfirm={() => void confirmRevoke()} />}
    </Card>
  )
}

export function ScriptableWidgetFold({ site, initialKey }: { site: string; initialKey: string }) {
  const origin = site.replace(/\/$/, ""), [token, setToken] = useState(initialKey)
  const script = buildScriptableWidget(origin, token), templateUrl = scriptableEndpoint(origin)
  return (
    <AdvancedFold title="iOS 桌面小组件 (Scriptable 脚本一键复制)" summary="在 iPhone / iPad 的 Scriptable App 中粘贴此脚本，即可将舰队在线率与实时负载添加到桌面小组件" badge={<Badge variant="outline" className="font-normal">iOS / iPadOS</Badge>}>
      <Stack space={3}>
        <TextField
          label="填入小组件密钥 (rustprobe_...)"
          hint="在上方签发仅勾选 widget 的令牌。脚本会在本机嵌入站点地址和密钥。"
          fieldClassName="min-w-56"
          spellCheck={false}
          className="font-mono text-xs"
          value={token}
          onValue={setToken}
          placeholder="rustprobe_..."
        />
        <Flow wrap split>
          <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><Smartphone className="size-3.5 shrink-0" /><span>打开 iOS Scriptable → 右上角 <code>+</code> → 粘贴以下完整代码 → 桌面长按添加 Scriptable 小组件。</span></span>
          <Flow wrap gap={1.5}>
            <Button size="xs" onClick={() => copy(script, "已复制完整 iOS Scriptable 小组件脚本")}><Copy className="size-3" /> 一键复制脚本</Button>
            <Button size="xs" variant="outline" onClick={() => downloadBlobFile("rustprobe-scriptable.js", script, "application/javascript;charset=utf-8")}><Download className="size-3" /> 下载 .js</Button>
            <Button size="xs" variant="ghost" onClick={() => copy(templateUrl, "已复制 /api/v1/scriptable.js 直链")}>复制无密钥模板链接</Button>
          </Flow>
        </Flow>
        <Command className="max-h-60">{script}</Command>
      </Stack>
    </AdvancedFold>
  )
}
