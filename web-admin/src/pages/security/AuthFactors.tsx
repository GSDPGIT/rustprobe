import { useCallback, useEffect, useMemo, useState } from "react"
import { Copy, Fingerprint, KeyRound, Plus, ShieldCheck, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, copy, Field, TextField } from "@/components/common"
import {
  Badge,
  Button,
  Card,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Modal,
  Row,
  Stack,
} from "@/components/ui"
import { api, type PasskeyItem } from "@/lib/api"
import { encodeQr, qrSvgPath } from "@/lib/qr"
import { defaultPasskeyName, passkeySupported, registerDevicePasskey } from "@/lib/webauthn"

export interface SessionRecord { id: string; current: boolean; created_at: number }

export function useSessions() {
  const [items, setItems] = useState<SessionRecord[] | null>(null)
  const refresh = useCallback(() => api<SessionRecord[] | { sessions?: SessionRecord[] }>("/sessions")
    .then((res) => setItems(Array.isArray(res) ? res : Array.isArray(res?.sessions) ? res.sessions : []))
    .catch((err: Error) => { toast.error(err.message); setItems((prev) => prev ?? []) }), [])
  useEffect(() => { void refresh() }, [refresh])
  return { rows: items, load: refresh }
}

export function SessionsCard({ rows, reload }: { rows: SessionRecord[]; reload: () => void }) {
  const [revokingId, setRevokingId] = useState("")
  async function revoke(id: string) {
    setRevokingId(id)
    try { await api(`/sessions/${id}`, { method: "DELETE" }); toast.success("已删除会话"); reload() }
    catch (err) { toast.error((err as Error).message) } finally { setRevokingId("") }
  }
  return (
    <Card variant="panel">
      <div><h3 className="text-sm font-medium">登录会话</h3><p className="mt-1 text-xs text-muted-foreground">每次登录一条，14 天后过期。删除后该设备下一次请求就被登出。</p></div>
      <div className="divide-y">
        {rows.map((sess) => (
          <Row key={sess.id} split gap={3} className="py-2.5 first:pt-0 last:pb-0">
            <Row className="min-w-0 text-sm">
              <span className="tnum">{new Date(sess.created_at * 1000).toLocaleString("zh-CN")}</span>
              {sess.current && <Badge variant="secondary">当前设备</Badge>}
            </Row>
            {!sess.current && <Button size="icon" variant="ghost" title="删除会话" aria-label="删除会话" disabled={Boolean(revokingId)} onClick={() => revoke(sess.id)}><Trash2 /></Button>}
          </Row>
        ))}
      </div>
    </Card>
  )
}

function QrMatrix({ payload }: { payload: string }) {
  const path = useMemo(() => { try { return qrSvgPath(encodeQr(payload), 2) } catch { return null } }, [payload])
  if (!path) return null
  return (
    <div className="inline-flex shrink-0 rounded-xl border bg-white p-2.5 shadow-xs">
      <svg viewBox={`0 0 ${path.size} ${path.size}`} className="size-40 text-black" shapeRendering="crispEdges" role="img" aria-label="两步验证扫码二维码">
        <rect width={path.size} height={path.size} fill="#ffffff" /><path d={path.d} fill="#000000" />
      </svg>
    </div>
  )
}

export function PasskeysCard({ onChanged }: { onChanged: () => void }) {
  const [keys, setKeys] = useState<PasskeyItem[]>([]), [label, setLabel] = useState(defaultPasskeyName)
  const [registering, setRegistering] = useState(false), [toRemove, setToRemove] = useState<PasskeyItem | null>(null), [deleteBusy, setDeleteBusy] = useState(false)
  const refresh = useCallback(() => { api<{ passkeys: PasskeyItem[] }>("/auth/passkeys").then((r) => setKeys(Array.isArray(r.passkeys) ? r.passkeys : [])).catch(() => {}) }, [])
  useEffect(() => { refresh() }, [refresh])

  async function bindDevice(e: React.FormEvent) {
    e.preventDefault(); setRegistering(true)
    try { await registerDevicePasskey(label); toast.success("Passkey 已绑定，下次可直接面容或指纹登录"); refresh(); onChanged() }
    catch (err) { toast.error((err as Error).message) } finally { setRegistering(false) }
  }
  async function removeKey() {
    if (!toRemove) return
    setDeleteBusy(true)
    try { await api(`/auth/passkeys/${toRemove.id}`, { method: "DELETE" }); toast.success(`已移除通行密钥「${toRemove.name}」`); setToRemove(null); refresh(); onChanged() }
    catch (err) { toast.error((err as Error).message) } finally { setDeleteBusy(false) }
  }

  return (
    <Card variant="panel">
      <div>
        <Row><h3 className="text-sm font-medium">Passkey 通行密钥（WebAuthn）</h3><Badge variant={keys.length > 0 ? "secondary" : "outline"}>{keys.length > 0 ? `已绑定 ${keys.length} 把` : "未绑定"}</Badge></Row>
        <p className="mt-1 text-xs leading-relaxed text-muted-foreground">使用系统内置的 Windows Hello、Touch ID、Face ID、iCloud 钥匙串或硬件安全密钥无密码防钓鱼登录。</p>
      </div>
      {keys.length > 0 && (
        <div className="divide-y rounded-lg border bg-muted/20 px-3.5">
          {keys.map((item) => (
            <Row key={item.id} split gap={3} className="py-2.5 text-sm">
              <Stack space={0.5} className="min-w-0">
                <Row className="font-medium"><Fingerprint className="size-4 shrink-0 text-muted-foreground" /><span className="truncate">{item.name}</span></Row>
                <div className="tnum text-xs text-muted-foreground">创建于 {new Date(item.created_at * 1000).toLocaleString("zh-CN")} · {item.last_used ? `最近使用 ${new Date(item.last_used * 1000).toLocaleString("zh-CN")}` : "尚未使用"}</div>
              </Stack>
              <Button size="icon" variant="ghost" title="删除此 Passkey" aria-label="删除此 Passkey" onClick={() => setToRemove(item)}><Trash2 className="text-destructive" /></Button>
            </Row>
          ))}
        </div>
      )}
      {passkeySupported() ? (
        <form onSubmit={bindDevice} className="flex flex-wrap items-end gap-2">
          <TextField
            label="密钥备注名称"
            fieldClassName="min-w-48 flex-1"
            maxLength={48}
            value={label}
            onValue={setLabel}
            placeholder="例如 MacBook Touch ID"
          />
          <Button type="submit" size="sm" className="h-9" disabled={registering}><Plus className="size-4" />{registering ? "等待系统验证…" : "添加此设备的 Passkey"}</Button>
        </form>
      ) : <p className="text-xs text-muted-foreground">当前环境不支持 WebAuthn，请通过 HTTPS 域名或 localhost 访问后台以绑定 Passkey。</p>}
      {toRemove && <ConfirmDialog title={`移除 Passkey「${toRemove.name}」？`} description="移除后该通行密钥将无法用于登录后台，你仍可使用其它登录方式。" confirmLabel="移除密钥" busy={deleteBusy} onClose={() => setToRemove(null)} onConfirm={removeKey} />}
    </Card>
  )
}

export function TotpCard({ enabled, onChanged }: { enabled: boolean; onChanged: () => void }) {
  const [enroll, setEnroll] = useState<{ secret: string; otpauth_url: string } | null>(null), [otp, setOtp] = useState("")
  const [busy, setBusy] = useState(false), [backupCodes, setBackupCodes] = useState<string[] | null>(null), [confirmTurnOff, setConfirmTurnOff] = useState(false)

  async function beginEnroll() {
    setBusy(true)
    try { setEnroll(await api<{ secret: string; otpauth_url: string }>("/auth/totp/setup", { method: "POST", body: "{}" })); setOtp("") }
    catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }
  async function verifyEnroll(e: React.FormEvent) {
    e.preventDefault()
    if (!enroll) return
    const digits = otp.trim().replace(/\s+/g, "")
    if (!/^\d{6}$/.test(digits)) return void toast.error("请输入验证器 App 生成的 6 位数字验证码")
    setBusy(true)
    try {
      const res = await api<{ recovery_codes: string[] }>("/auth/totp/enable", { method: "POST", body: JSON.stringify({ secret: enroll.secret, code: digits }) })
      setEnroll(null); setOtp(""); setBackupCodes(res.recovery_codes ?? []); toast.success("两步验证 (TOTP 2FA) 已启用"); onChanged()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }
  async function turnOffTotp() {
    setBusy(true)
    try { await api("/auth/totp/disable", { method: "POST", body: "{}" }); setConfirmTurnOff(false); toast.success("两步验证已关闭"); onChanged() }
    catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <Card variant="panel">
      <Row wrap split align="start" gap={3}>
        <div>
          <Row><h3 className="text-sm font-medium">两步验证（TOTP 2FA）</h3><Badge variant={enabled ? "default" : "outline"}>{enabled ? "已开启" : "未开启"}</Badge></Row>
          <p className="mt-1 text-xs leading-relaxed text-muted-foreground">开启后，使用应急密码登录后台时需额外校验 6 位动态口令（兼容 Google / Microsoft Authenticator、1Password、iCloud 密码等）或一次性恢复码。</p>
        </div>
        {enabled ? <Button size="sm" variant="outline" disabled={busy} onClick={() => setConfirmTurnOff(true)}>关闭两步验证</Button>
          : !enroll && <Button size="sm" disabled={busy} onClick={beginEnroll}><ShieldCheck className="size-4" /> 开启两步验证</Button>}
      </Row>
      {!enabled && enroll && (
        <Stack className="rounded-xl border bg-muted/25 p-4">
          <div className="flex flex-col items-start gap-4 sm:flex-row">
            <QrMatrix payload={enroll.otpauth_url} />
            <Stack space={3} className="min-w-0 flex-1">
              <Stack space={1}>
                <div className="text-xs font-medium">1. 使用身份验证器 App 扫描左侧二维码，或手动输入密钥：</div>
                <Row wrap>
                  <code className="tnum rounded-md border bg-background px-2.5 py-1 font-mono text-xs select-all">{enroll.secret}</code>
                  <Button size="xs" variant="outline" type="button" onClick={() => copy(enroll.secret, "已复制 Base32 密钥")}><Copy className="size-3" /> 复制密钥</Button>
                  <Button size="xs" variant="ghost" type="button" onClick={() => copy(enroll.otpauth_url, "已复制 otpauth:// 链接")}>复制 URI</Button>
                </Row>
              </Stack>
              <form onSubmit={verifyEnroll} className="space-y-2.5 pt-1">
                <Field label="2. 输入 App 显示的 6 位动态验证码完成绑定">
                  <Row wrap>
                    <Input inputMode="numeric" autoComplete="one-time-code" maxLength={6} placeholder="123456" className="tnum w-36 bg-background tracking-widest" value={otp} onChange={(e) => setOtp(e.target.value.replace(/\D/g, ""))} />
                    <Button type="submit" size="sm" disabled={busy || otp.length !== 6}>{busy ? "验证中…" : "验证并启用"}</Button>
                    <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => setEnroll(null)}>取消</Button>
                  </Row>
                </Field>
              </form>
            </Stack>
          </div>
        </Stack>
      )}
      {confirmTurnOff && <ConfirmDialog title="关闭两步验证（TOTP 2FA）？" description="关闭后使用应急密码登录不再要求输入 6 位动态验证码，原先生成的恢复码也一并失效。" confirmLabel="确认关闭" busy={busy} onClose={() => setConfirmTurnOff(false)} onConfirm={turnOffTotp} />}
      {backupCodes && (
        <Modal onClose={() => setBackupCodes(null)} className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2"><KeyRound className="size-4 text-primary" /> 请妥善保存一次性恢复码</DialogTitle>
            <DialogDescription className="leading-relaxed">当手机丢失或无法获取动态验证码时，每个恢复码可使用一次登录后台。关闭此窗口后将不再明文显示！</DialogDescription>
          </DialogHeader>
          <div className="grid grid-cols-2 gap-2 rounded-xl border bg-muted/40 p-3.5">{backupCodes.map((code) => <code key={code} className="tnum rounded bg-background px-2.5 py-1.5 text-center font-mono text-xs font-medium select-all">{code}</code>)}</div>
          <DialogFooter className="flex-row justify-between border-t pt-4 sm:justify-between">
            <Button type="button" variant="outline" onClick={() => copy(backupCodes.join("\n"), "已复制全部 8 个恢复码")}><Copy className="size-4" /> 一键复制全部</Button>
            <Button type="button" onClick={() => setBackupCodes(null)}>我已安全保存</Button>
          </DialogFooter>
        </Modal>
      )}
    </Card>
  )
}
