import { Flow, Stack } from "@/components/ui/layout"
import { Button, Card, Input, Label, Separator } from "@/components/ui"
import { useEffect, useRef, useState } from "react"
import { Fingerprint, KeyRound, ShieldCheck, UserRound } from "lucide-react"
import type { Me } from "@/ControlRoom"
import { ApiError, login } from "@/lib/controlClient"
import { loginWithPasskey } from "@/lib/webauthn"

const COOKIE_KEY = "rustprobe_login_error"
const GH_MARK = "M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"

function popAuthError(): string {
  const hit = document.cookie.split("; ").find((c) => c.startsWith(`${COOKIE_KEY}=`))
  if (!hit) return ""
  document.cookie = `${COOKIE_KEY}=; Path=/admin; Max-Age=0${location.protocol === "https:" ? "; Secure" : ""}`
  try { return decodeURIComponent(hit.slice(COOKIE_KEY.length + 1)) } catch { return "" }
}

let bootError = popAuthError()

export const AccountView = ({ muted, children }: React.PropsWithChildren<{ muted?: boolean }>) => (
  <div className={`grid min-h-svh place-items-center p-6${muted ? " text-sm text-muted-foreground" : ""}`}>{children}</div>
)

export function Login({ me, onDone }: { me: Me; onDone: () => void }) {
  const ghOn = Boolean(me.github_enabled ?? me.github)
  const oidcOn = Boolean(me.oidc_enabled)
  const pkOn = Boolean(me.passkey_enabled)
  const ssoOn = pkOn || oidcOn || ghOn

  const [subMode, setSubMode] = useState(false)
  const [user, setUser] = useState("")
  const [pass, setPass] = useState("")
  const [totpAsked, setTotpAsked] = useState(false)
  const [totp, setTotp] = useState("")
  const [totpNote, setTotpNote] = useState("")
  const [err, setErr] = useState(bootError)
  const [busy, setBusy] = useState(false)
  const [pkLoading, setPkLoading] = useState(false)
  const totpInput = useRef<HTMLInputElement>(null)
  const showTotp = totpAsked || (Boolean(me.totp_enabled) && !subMode)

  useEffect(() => { bootError = "" }, [])

  const runPasskey = async () => {
    setPkLoading(true); setErr("")
    try { await loginWithPasskey(); onDone() } catch (e) { setErr((e as Error).message) } finally { setPkLoading(false) }
  }

  const submit = async (ev: React.FormEvent) => {
    ev.preventDefault(); setBusy(true); setErr("")
    try {
      await login(pass, subMode ? user : undefined, showTotp ? totp : undefined)
      onDone()
    } catch (e) {
      if (e instanceof ApiError && (e.status === 428 || e.data?.totp_required === true)) {
        setTotpAsked(true)
        setTotpNote(e.message || "密码验证通过，请输入 6 位动态口令或一次性恢复码")
        setTimeout(() => totpInput.current?.focus(), 20)
      } else setErr((e as Error).message)
    } finally { setBusy(false) }
  }

  const linkCls = "text-xs text-muted-foreground transition-colors hover:text-foreground hover:underline"

  return (
    <AccountView>
      <Card className="w-full max-w-sm gap-5 p-6">
        <Stack space={1}>
          <h1 className="text-lg font-semibold">登录后台</h1>
          {me.site_name && <p className="text-xs text-muted-foreground">{me.site_name}</p>}
        </Stack>
        {err && <p role="alert" className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">{err}</p>}
        {ssoOn && (
          <>
            <Stack space={2.5}>
              {pkOn && <Button type="button" className="w-full" disabled={pkLoading || busy} onClick={runPasskey}><Fingerprint className="size-4" />{pkLoading ? "正在验证 Passkey…" : "🔑 使用 Passkey 面容 / 指纹登录"}</Button>}
              {oidcOn && <Button asChild variant={pkOn ? "outline" : "default"} className="w-full"><a href="/api/auth/oidc"><ShieldCheck className="size-4" /> 使用 {me.oidc_name?.trim() || "SSO"} 单点登录</a></Button>}
              {ghOn && <Button asChild variant="outline" className="w-full"><a href="/api/auth/github"><svg viewBox="0 0 16 16" fill="currentColor" aria-hidden className="size-4"><path d={GH_MARK} /></svg>使用 GitHub 登录</a></Button>}
            </Stack>
            <div className="relative"><Separator /><span className="absolute inset-0 -top-2 mx-auto w-fit bg-card px-2 text-xs text-muted-foreground">或使用应急密码</span></div>
          </>
        )}
        <form onSubmit={submit} className="space-y-3">
          {subMode && (
            <Stack space={1.5} className="animate-in fade-in slide-in-from-top-1 duration-150">
              <Flow split gap={0}>
                <Label htmlFor="username" className="flex items-center gap-1 text-xs"><UserRound className="size-3 text-muted-foreground" /> 用户名</Label>
                <button type="button" onClick={() => { setSubMode(false); setUser(""); setErr("") }} className={linkCls}>返回主控密码登录</button>
              </Flow>
              <Input id="username" type="text" autoComplete="username" spellCheck={false} autoFocus placeholder="输入子账号用户名" value={user} onChange={(e) => setUser(e.target.value)} />
            </Stack>
          )}
          <Stack space={1.5}>
            <Flow split gap={0}>
              <Label htmlFor="password" className="text-xs">{subMode ? "登录密码" : "应急密码"}</Label>
              {!subMode && <button type="button" onClick={() => { setSubMode(true); setTotpAsked(false); setErr("") }} className={linkCls}>切换子账号登录</button>}
            </Flow>
            <Input id="password" type="password" value={pass} onChange={(e) => setPass(e.target.value)} autoComplete="current-password" autoFocus={!ssoOn && !subMode} />
          </Stack>
          {showTotp && (
            <Stack space={1.5} className="animate-in fade-in slide-in-from-top-1 duration-150">
              <Label htmlFor="totp-code" className="flex items-center gap-1 text-xs"><KeyRound className="size-3 text-muted-foreground" /> 两步验证口令 / 恢复码</Label>
              <Input ref={totpInput} id="totp-code" type="text" inputMode="text" autoComplete="one-time-code" spellCheck={false} maxLength={16} placeholder="6 位数字动态码 或 XXXX-XXXX 恢复码" className="tnum tracking-wider" value={totp} onChange={(e) => setTotp(e.target.value)} />
              {totpNote && <p className="text-xs text-muted-foreground">{totpNote}</p>}
            </Stack>
          )}
          <Button type="submit" variant={pkOn ? "secondary" : "default"} className="w-full" disabled={busy || pkLoading || !pass || (subMode && !user.trim()) || (totpAsked && !totp.trim())}>
            {busy ? "验证中…" : showTotp ? "验证并登录" : "登录"}
          </Button>
        </form>
      </Card>
    </AccountView>
  )
}
