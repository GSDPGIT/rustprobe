import { useCallback, useEffect, useRef, useState } from "react"
import { CloudUpload, Copy, Download, FileCode2, Play, Upload } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, ConfirmDialog, copy, Field, Segments, TEXTAREA, TextField } from "@/components/FieldKit"
import {
  Badge,
  Button,
  Card,
  Cluster,
  Columns,
  Row,
  Stack,
  Tiles,
  Toolbar,
} from "@/components/ui"
import { api, CHUNK, type DbInfo, exportGitops, type GitopsFormat, importGitops, triggerRemoteBackup, upload } from "@/lib/controlClient"
import { bytes } from "@/lib/displayUnits"
import { useSettings } from "@/lib/siteOptions"
import { downloadBlobFile, formatTs } from "@/pages/shared/PagePrimitives"

type Sched = "off" | "daily" | "weekly"
type Dest = "s3" | "webdav" | "telegram"
type FieldDef = { key: string; label: string; hint?: string; ph?: string; secret?: boolean; wide?: boolean }

const DEST_FIELDS: Record<Dest, readonly FieldDef[]> = {
  s3: [
    { key: "backup_s3_endpoint", label: "S3 Endpoint", hint: "支持 AWS S3、Cloudflare R2、MinIO、B2 等兼容接口", ph: "https://<account>.r2.cloudflarestorage.com" },
    { key: "backup_s3_region", label: "Region 区域", ph: "auto 或 us-east-1" },
    { key: "backup_s3_bucket", label: "Bucket 存储桶名称", ph: "rustprobe-backups" },
    { key: "backup_s3_prefix", label: "路径前缀 Prefix（可选）", ph: "prod/" },
    { key: "backup_s3_access_key", label: "Access Key ID" },
    { key: "backup_s3_secret_key", label: "Secret Access Key", secret: true },
  ],
  webdav: [
    { key: "backup_webdav_url", label: "WebDAV 目录 URL", hint: "兼容坚果云、Nextcloud、OpenList / AList 等", ph: "https://dav.example.com/remote.php/dav/files/user/backups/", wide: true },
    { key: "backup_webdav_user", label: "WebDAV 用户名" },
    { key: "backup_webdav_password", label: "WebDAV 密码 / 应用令牌", secret: true },
  ],
  telegram: [
    { key: "backup_telegram_chat_id", label: "Telegram 私密频道 / 会话 Chat ID", ph: "-1001234567890" },
    { key: "backup_telegram_token", label: "Bot Token", ph: "123456:ABC-DEF…", secret: true },
  ],
}

const PLAIN_KEYS = ["backup_s3_endpoint", "backup_s3_region", "backup_s3_bucket", "backup_s3_prefix", "backup_s3_access_key", "backup_webdav_url", "backup_webdav_user", "backup_telegram_chat_id"] as const
const SECRET_KEYS = ["backup_s3_secret_key", "backup_webdav_password", "backup_telegram_token", "backup_passphrase"] as const
const TABLE_ROWS = [["metric", "历史明细"], ["metric_hour", "历史小时汇总"], ["ping_record", "延迟记录"], ["ping_hour", "延迟小时汇总"]] as const
const SCHED_BADGE: Record<Sched, string> = { off: "手动 / 未启用", daily: "每日自动", weekly: "每周自动" }

function OffsiteBackupSection() {
  const { s, set, save, reload } = useSettings(true)
  const [busy, setBusy] = useState(false)
  const get = (k: string, d = "") => String(s?.[k] ?? d)
  const hasSec = (k: string) => Boolean(s?.[`${k}_set`])
  const secHint = (k: string) => (hasSec(k) ? "已设置，留空保持不变" : "未设置，加密存储于 Hub")
  const sched: Sched = get("backup_schedule") === "daily" ? "daily" : get("backup_schedule") === "weekly" ? "weekly" : "off"
  const dest: Dest = get("backup_target") === "webdav" ? "webdav" : get("backup_target") === "telegram" ? "telegram" : "s3"

  const lastAt = Number(s?.backup_last_at ?? 0)
  const lastOk = Number(s?.backup_last_success_at ?? 0)
  const lastMsg = get("backup_last_status")

  const saveAll = async () => {
    const raw = get("backup_hour", "3").trim()
    const hr = raw === "" ? 3 : Number(raw)
    if (!Number.isInteger(hr) || hr < 0 || hr > 23) { toast.error("自动备份整点时刻需填写 0–23 之间的整数"); return false }
    const patch: Record<string, string> = { backup_schedule: sched, backup_hour: String(hr), backup_target: dest }
    for (const k of PLAIN_KEYS) patch[k] = get(k).trim()
    for (const k of SECRET_KEYS) if (typeof s?.[k] === "string" && s[k] !== "") patch[k] = String(s[k])
    return save(patch, "加密异地灾备设置已保存")
  }

  const runNow = async () => {
    setBusy(true)
    try {
      const r = await triggerRemoteBackup()
      const info = [r.target && `目标 ${r.target.toUpperCase()}`, typeof r.bytes === "number" && `大小 ${bytes(r.bytes)}`].filter(Boolean).join(" · ")
      toast.success(info ? `异地加密备份上传完成（${info}）` : "异地加密备份上传完成")
    } catch (e) { toast.error((e as Error).message) } finally { reload(); setBusy(false) }
  }

  return (
    <AdvancedFold title="定时加密异地灾备 (S3 / Cloudflare R2 / WebDAV / Telegram)" summary="自动执行 VACUUM INTO 热快照 → Gzip 压缩 → ChaCha20-Poly1305 加密并上传至远端对象存储或私密频道" badge={<Badge variant={sched !== "off" ? "secondary" : "outline"} className="font-normal">{SCHED_BADGE[sched]}</Badge>} onOpen={reload}>
      <Columns columns={3} className="items-end">
        <Field label="自动备份计划"><Segments label="异地灾备频率" value={sched} onPick={(v) => set("backup_schedule", v)} options={[{ key: "off", label: "关闭定时" }, { key: "daily", label: "每日" }, { key: "weekly", label: "每周" }]} /></Field>
        <TextField
          label="执行整点（0–23 时）"
          type="number"
          min={0}
          max={23}
          className="tnum"
          value={get("backup_hour", "3")}
          onValue={(value) => set("backup_hour", value)}
          placeholder="3"
        />
        <Field label="异地存储目标"><Segments label="异地存储目标" value={dest} onPick={(v) => set("backup_target", v)} options={[{ key: "s3", label: "S3 / R2" }, { key: "webdav", label: "WebDAV" }, { key: "telegram", label: "Telegram" }]} /></Field>
      </Columns>
      <Columns className="rounded-xl border bg-muted/20 p-4">
        {DEST_FIELDS[dest].map((f) => (
          <TextField
            key={f.key}
            label={f.label}
            hint={f.secret ? secHint(f.key) : f.hint}
            fieldClassName={f.wide ? "sm:col-span-2" : ""}
            type={f.secret ? "password" : "text"}
            autoComplete={f.secret ? "off" : undefined}
            spellCheck={f.secret ? undefined : false}
            placeholder={f.secret && hasSec(f.key) ? "••••••••" : (f.ph ?? "")}
            value={get(f.key)}
            onValue={(value) => set(f.key, value)}
          />
        ))}
      </Columns>
      <TextField
        label="异地灾备恢复口令（至少 16 个字符）"
        hint={`${secHint("backup_passphrase")}；异地备份需要此口令。请在独立密码管理器中保管，恢复时需要此口令`}
        type="password"
        autoComplete="new-password"
        placeholder={hasSec("backup_passphrase") ? "••••••••（已启用加密口令，留空不变）" : "输入高强度备份加密口令"}
        value={get("backup_passphrase")}
        onValue={(value) => set("backup_passphrase", value)}
      />
      {(lastAt > 0 || lastMsg || lastOk > 0) && (
        <div className="tnum rounded-lg border bg-muted/25 px-3 py-2 text-xs text-muted-foreground">
          最近异地灾备状态：{lastAt > 0 && <span className="ml-1 text-foreground">{formatTs(lastAt)}</span>}{lastMsg && <span className="ml-2">· {lastMsg}</span>}
          {lastOk > 0 && <div className="mt-1">上次成功备份 {formatTs(lastOk)}</div>}
          {get("backup_last_filename") && <div className="mt-1 break-all">{get("backup_last_target").toUpperCase()} 归档 <code>{get("backup_last_filename")}</code></div>}
          {get("backup_last_sha256") && <div className="break-all">SHA-256 <code>{get("backup_last_sha256")}</code></div>}
        </div>
      )}
      <Cluster>
        <Button size="sm" onClick={saveAll}>保存灾备设置</Button>
        <Button size="sm" variant="secondary" disabled={busy} onClick={runNow}><CloudUpload className="size-4" />{busy ? "正在加密并上传…" : "立即加密上传备份"}</Button>
      </Cluster>
    </AdvancedFold>
  )
}

function GitopsSection() {
  const [fmt, setFmt] = useState<GitopsFormat>("yaml")
  const [text, setText] = useState("")
  const [expFmt, setExpFmt] = useState<GitopsFormat | "">("")
  const [busy, setBusy] = useState(false)
  const [stats, setStats] = useState<Record<string, number> | null>(null)
  const fileEl = useRef<HTMLInputElement>(null)

  const doExport = async (f: GitopsFormat, intoBox = false) => {
    setExpFmt(f)
    try {
      const body = await exportGitops(f)
      if (intoBox) { setFmt(f); setText(body); toast.success(`已加载当前站点的 ${f.toUpperCase()} 声明式配置`) }
      else { downloadBlobFile(`rustprobe-gitops.${f}`, body, f === "yaml" ? "text/yaml;charset=utf-8" : "application/json;charset=utf-8"); toast.success(`已导出 rustprobe-gitops.${f}`) }
    } catch (e) { toast.error((e as Error).message) } finally { setExpFmt("") }
  }

  const doApply = async () => {
    const clean = text.trim()
    if (!clean) return void toast.error("请粘贴或选择需要导入的 YAML / JSON 声明式配置内容")
    setBusy(true)
    try {
      const r = await importGitops(fmt, clean)
      setStats(r.applied ?? null)
      const summary = r.applied ? Object.entries(r.applied).map(([k, v]) => `${k}: ${v}`).join(", ") : ""
      toast.success(summary ? `GitOps 配置已幂等应用（${summary}）` : "GitOps 声明式配置已同步生效")
    } catch (e) { toast.error((e as Error).message) } finally { setBusy(false) }
  }

  return (
    <AdvancedFold title="声明式配置 GitOps (YAML / JSON 导入导出)" summary="将外观主题配置、拨测任务、域名巡检、心跳看门狗、分身状态页与节点分组元数据脱敏导出（零密钥），支持一键幂等同步" badge={<Badge variant="outline" className="font-mono text-[10px] font-normal">YAML / JSON</Badge>}>
      <Toolbar>
        <Cluster>
          {(["yaml", "json"] as const).map((f) => (
            <Button key={f} size="sm" variant="outline" disabled={Boolean(expFmt)} onClick={() => void doExport(f)}><Download className="size-3.5" />{expFmt === f ? "导出中…" : `下载 ${f.toUpperCase()} 配置`}</Button>
          ))}
          <Button size="sm" variant="ghost" disabled={Boolean(expFmt)} onClick={() => void doExport(fmt, true)}><FileCode2 className="size-3.5" /> 读取当前配置至编辑框</Button>
        </Cluster>
        <Row>
          <Button size="xs" variant="outline" onClick={() => fileEl.current?.click()}><Upload className="size-3" /> 从文件载入</Button>
          <input ref={fileEl} type="file" accept=".yaml,.yml,.json,text/yaml,application/json,text/plain" className="hidden" onChange={(e) => {
            const f = e.target.files?.[0]; e.target.value = ""
            if (!f) return
            f.text().then((raw) => { setFmt(f.name.toLowerCase().endsWith(".json") || raw.trimStart().startsWith("{") ? "json" : "yaml"); setText(raw); toast.success(`已载入文件 ${f.name}`) })
          }} />
        </Row>
      </Toolbar>
      <Field label="声明式配置内容（幂等 Upsert，不会清空历史监控数据）" action={
        <Row>
          <Segments label="GitOps 配置格式" value={fmt} onPick={setFmt} options={[{ key: "yaml", label: "YAML" }, { key: "json", label: "JSON" }]} />
          {text.trim() && <Button size="xs" variant="ghost" onClick={() => copy(text, "已复制配置内容")}><Copy className="size-3" /> 复制</Button>}
        </Row>
      }>
        <textarea rows={8} spellCheck={false} className={TEXTAREA} placeholder={"# 粘贴导出的 YAML 或 JSON 声明式配置，例如：\nping_tasks:\n  - name: 上海电信\n    kind: tcp\n    target: 203.0.113.1:443\n    interval: 60"} value={text} onChange={(e) => { const v = e.target.value; setText(v); if (v.trimStart().startsWith("{")) setFmt("json") }} />
      </Field>
      {stats && (
        <Cluster className="tnum rounded-lg border border-emerald-500/35 bg-emerald-500/5 px-3 py-2 text-xs text-emerald-700 dark:text-emerald-300">
          <span>上次同步结果：</span>
          {Object.entries(stats).map(([k, v]) => <Badge key={k} variant="secondary" className="font-mono text-[10px] font-normal">{k}: {v}</Badge>)}
        </Cluster>
      )}
      <div><Button size="sm" disabled={busy || !text.trim()} onClick={doApply}><Play className="size-3.5" />{busy ? "校验并同步中…" : "导入并幂等应用 (GitOps Apply)"}</Button></div>
    </AdvancedFold>
  )
}

export function Data() {
  const [info, setInfo] = useState<DbInfo | null>(null)
  const [op, setOp] = useState<"" | "vacuum" | "restore">("")
  const [confirmVac, setConfirmVac] = useState(false)
  const [pendingDb, setPendingDb] = useState<File | null>(null)
  const [sentBytes, setSentBytes] = useState(0)
  const ctrlRef = useRef<AbortController | null>(null)
  const pickRef = useRef<HTMLInputElement>(null)

  const load = useCallback(() => { api<DbInfo>("/db").then(setInfo).catch((e: Error) => toast.error(e.message)) }, [])
  useEffect(() => { load() }, [load])

  const doVacuum = async () => {
    setOp("vacuum")
    try { const r = await api<{ pruned: number; freed: number }>("/db/vacuum", { method: "POST" }); toast.success(`已清理 ${r.pruned} 行，回收 ${bytes(r.freed)}`); load() }
    catch (e) { toast.error((e as Error).message) } finally { setOp(""); setConfirmVac(false) }
  }

  const doRestore = async (f: File) => {
    setOp("restore"); setSentBytes(0); ctrlRef.current = new AbortController()
    try { await upload("/db/restore", f, setSentBytes, ctrlRef.current.signal); toast.success("已恢复，请使用备份中的账号重新登录"); setTimeout(() => location.reload(), 800) }
    catch (e) { if ((e as Error).name === "AbortError") toast.info("已取消，数据库没有改动"); else toast.error((e as Error).message); setOp("") }
    setPendingDb(null)
  }

  if (!info) return null
  const committing = op === "restore" && Boolean(pendingDb) && sentBytes + CHUNK >= (pendingDb?.size ?? 0)
  const chunks = (info.metric_chunks ?? info.rows?.metric_chunk ?? 0).toLocaleString()
  const metrics = [
    { label: "文件大小", val: bytes(info.size ?? 0) },
    { label: "预写日志", val: bytes(info.wal ?? 0) },
    { label: "可回收空间", val: bytes(info.free ?? 0), cls: "col-span-2 sm:col-span-1" },
    { label: "保留天数", val: `${info.retention ?? 30} 天` },
    { label: "历史跨度", val: info.oldest_ago != null ? `${Math.floor(info.oldest_ago / 86400)} 天` : "—" },
    ...TABLE_ROWS.map(([k, label]) => ({ label, val: (info.rows?.[k] ?? 0).toLocaleString() })),
    { label: "Gorilla 压缩块", val: chunks },
  ]

  return (
    <Stack>
      <Card variant="panel">
        <Toolbar>
          <h3 className="text-sm font-medium">数据库</h3>
          {info.tsdb_compact !== false && <Badge variant="secondary" className="tnum font-normal">Gorilla 60合1 时序压缩块：{chunks}</Badge>}
        </Toolbar>
        <Tiles gap={4} className="sm:grid-cols-5">
          {metrics.map((c) => <div key={c.label} className={c.cls}><div className="text-xs text-muted-foreground">{c.label}</div><div className="tnum mt-0.5 text-sm">{c.val}</div></div>)}
        </Tiles>
        <p className="truncate text-xs text-muted-foreground" title={info.path}><code>{info.path}</code></p>
      </Card>
      <Card variant="panel">
        <div>
          <h3 className="text-sm font-medium">回收空间</h3>
          <p className="mt-1 text-xs leading-relaxed text-muted-foreground">清掉超出保留天数的历史，再重建数据库文件把空出来的页还给磁盘（SQLite 的 VACUUM）。重建期间需要约为数据库两倍的空闲磁盘，过程中面板和上报会短暂变慢。</p>
        </div>
        <div><Button size="sm" variant="secondary" disabled={Boolean(op)} onClick={() => setConfirmVac(true)}>{op === "vacuum" ? "回收中…" : "立即回收"}</Button></div>
      </Card>
      <Card variant="panel">
        <div>
          <h3 className="text-sm font-medium">备份</h3>
          <p className="mt-1 text-xs leading-relaxed text-muted-foreground">导出的是整个数据库，含节点凭证与登录密码哈希，请当作密钥保管。恢复会用备份文件整体覆盖当前数据，当前节点、设置、历史全部作废，其它设备需要重新登录。<br />请用这里导出的文件恢复：直接复制 <code>rustprobe.db</code> 会丢掉预写日志里还没落盘的那部分。</p>
        </div>
        <Cluster align="stretch">
          <Button size="sm" asChild><a href="/api/db/backup" download><Download /> 导出备份</a></Button>
          <Button size="sm" variant="secondary" disabled={Boolean(op)} onClick={() => pickRef.current?.click()}><Upload /> 导入备份</Button>
          <input ref={pickRef} type="file" accept=".db,application/octet-stream" className="hidden" onChange={(e) => { setPendingDb(e.target.files?.[0] ?? null); e.target.value = "" }} />
        </Cluster>
      </Card>
      <OffsiteBackupSection />
      <GitopsSection />
      {confirmVac && <ConfirmDialog title="回收空间？" description="超出保留天数的历史会被删除，然后重建数据库文件。累计流量不受影响。" confirmLabel={op === "vacuum" ? "回收中…" : "开始回收"} busy={Boolean(op)} onClose={() => setConfirmVac(false)} onConfirm={doVacuum} />}
      {pendingDb && (
        <ConfirmDialog
          title="用备份覆盖当前数据？"
          description={`将用 ${pendingDb.name}（${bytes(pendingDb.size)}）整体替换当前数据库。当前的节点、设置和历史全部丢失，且无法撤销。`}
          confirmLabel={op !== "restore" ? "确认恢复" : committing ? "正在校验并恢复…" : `已上传 ${bytes(sentBytes)} / ${bytes(pendingDb.size)}`}
          busy={Boolean(op)} locked={committing} onClose={() => { ctrlRef.current?.abort(); setPendingDb(null) }} onConfirm={() => void doRestore(pendingDb)}
        />
      )}
    </Stack>
  )
}
