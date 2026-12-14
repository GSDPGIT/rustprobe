import { useState } from "react"
import { Copy, ShieldAlert } from "lucide-react"
import { copy, TextField } from "@/components/FieldKit"
import { Badge, Button, Card, Cluster, Columns, Row, Stack } from "@/components/ui"
import { useSettings } from "@/lib/siteOptions"
import { PasskeysCard, SessionsCard, TotpCard, useSessions } from "./security/AuthFactors"
import { RbacUsersFold } from "./security/RbacPanel"

const RedirectUriLine = ({ lead, url, toastText }: { lead: string; url: string; toastText: string }) => (
  <p className="mt-1 flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
    <span>{lead}</span>
    <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-foreground wrap-anywhere">{url}</code>
    <button type="button" onClick={() => copy(url, toastText)} className="inline-flex items-center gap-0.5 text-foreground hover:underline"><Copy className="size-3" /> 复制</button>
  </p>
)

export function Security({ site, totpEnabled, reloadMe }: { site: string; totpEnabled: boolean; reloadMe: () => void }) {
  const { s, set, save } = useSettings()
  const sessions = useSessions()
  const [pwd, setPwd] = useState("")
  if (!s || !sessions.rows) return null

  const get = (k: string) => String(s[k] ?? "")
  const oidcActive = get("oidc_issuer").trim() !== "" && get("oidc_client_id").trim() !== "" && (get("oidc_client_secret") !== "" || Boolean(s.oidc_client_secret_set)) && get("oidc_admin_subjects").split(",").some((x) => x.trim() !== "")

  const commitOidc = () => {
    const body: Record<string, string> = { oidc_name: get("oidc_name").trim(), oidc_issuer: get("oidc_issuer").trim(), oidc_client_id: get("oidc_client_id").trim(), oidc_admin_subjects: get("oidc_admin_subjects").trim() }
    if (typeof s.oidc_client_secret === "string" && s.oidc_client_secret !== "") body.oidc_client_secret = s.oidc_client_secret
    void save(body, "OIDC 单点登录已保存").then((ok) => ok && reloadMe())
  }
  const wipeOidc = () => void save({ oidc_name: "", oidc_issuer: "", oidc_client_id: "", oidc_client_secret: "", oidc_admin_subjects: "" }, "已清除 OIDC 配置").then((ok) => ok && reloadMe())
  const commitGithub = () => {
    const body: Record<string, string> = { github_client_id: get("github_client_id"), github_allowed_users: get("github_allowed_users") }
    if (typeof s.github_client_secret === "string" && s.github_client_secret) body.github_client_secret = s.github_client_secret
    void save(body).then((ok) => ok && reloadMe())
  }

  return (
    <Stack>
      <SessionsCard rows={sessions.rows} reload={sessions.load} />
      <PasskeysCard onChanged={reloadMe} />
      <TotpCard enabled={totpEnabled} onChanged={reloadMe} />
      <RbacUsersFold />

      <Card variant="panel">
        <div>
          <Row><h3 className="text-sm font-medium">OIDC 单点登录</h3><Badge variant={oidcActive ? "secondary" : "outline"}>{oidcActive ? "已配置" : "未配置"}</Badge></Row>
          <RedirectUriLine lead="配置支持 RS256 ID Token 的 OIDC 提供方。回调地址：" url={`${site}/api/auth/oidc/callback`} toastText="已复制 OIDC 回调地址" />
        </div>
        <Columns>
          <TextField
            label="登录按钮显示名称"
            hint="显示在登录页按钮上，如 Pocket ID、企业 SSO"
            value={get("oidc_name")}
            onValue={(value) => set("oidc_name", value)}
            placeholder="SSO"
          />
          <TextField
            label="Client ID"
            value={get("oidc_client_id")}
            onValue={(value) => set("oidc_client_id", value)}
            placeholder="rustprobe-admin"
          />
          <TextField
            label="OIDC 发行者 (Issuer)"
            hint="填入发现文档里的 issuer，Hub 会发现 HTTPS 端点并校验 RS256 ID Token"
            value={get("oidc_issuer")}
            onValue={(value) => set("oidc_issuer", value)}
            placeholder="https://idp.example.com/realms/example"
          />
          <TextField
            label="Client Secret"
            hint={s.oidc_client_secret_set ? "已设置，留空不变" : "未设置"}
            type="password"
            autoComplete="off"
            placeholder={s.oidc_client_secret_set ? "••••••••" : ""}
            value={get("oidc_client_secret")}
            onValue={(value) => set("oidc_client_secret", value)}
          />
        </Columns>
        <TextField
          label="允许登录的管理员 sub（必填）"
          hint="填写该发行者签发的稳定 sub，区分大小写，以逗号分隔。留空会关闭登录。名单中的身份拥有管理员权限。"
          value={get("oidc_admin_subjects")}
          onValue={(value) => set("oidc_admin_subjects", value)}
          placeholder="8f1c1f54-3d6d-48ac-ba1e-e6d2282285b5"
        />
        <Cluster align="stretch">
          <Button size="sm" onClick={commitOidc}>保存 OIDC 设置</Button>
          {(oidcActive || Boolean(s.oidc_client_secret_set)) && <Button size="sm" variant="ghost" onClick={wipeOidc}>清除 OIDC</Button>}
        </Cluster>
      </Card>

      <Card variant="panel">
        <div>
          <h3 className="text-sm font-medium">GitHub 单点登录</h3>
          <RedirectUriLine lead="OAuth App 回调地址" url={`${site}/api/auth/github/callback`} toastText="已复制 GitHub 回调地址" />
        </div>
        <Columns>
          <TextField label="Client ID" value={get("github_client_id")} onValue={(value) => set("github_client_id", value)} />
          <TextField
            label="Client Secret"
            hint={s.github_secret_set ? "已设置，留空不变" : "未设置"}
            type="password"
            autoComplete="off"
            placeholder={s.github_secret_set ? "••••••••" : ""}
            value={get("github_client_secret")}
            onValue={(value) => set("github_client_secret", value)}
          />
        </Columns>
        {get("github_client_id") !== "" && get("github_allowed_users").trim() === "" && (
          <p className="flex items-center gap-2 rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive"><ShieldAlert className="size-4 shrink-0" />白名单为空，GitHub 登录已关闭。填入已核验的数字账号 ID 并保存。</p>
        )}
        <TextField
          label="允许登录的 GitHub 账号 ID"
          hint="填入 id:数字账号 ID，多个用逗号分隔。已绑定的旧用户名仍可使用。留空关闭登录。"
          value={get("github_allowed_users")}
          onValue={(value) => set("github_allowed_users", value)}
          placeholder="id:12345678"
        />
        <div><Button size="sm" onClick={commitGithub}>保存 GitHub 设置</Button></div>
      </Card>

      <Card variant="panel">
        <div>
          <h3 className="text-sm font-medium">应急密码</h3>
          <p className="mt-1 text-xs text-muted-foreground">单点登录或 Passkey 不可用时的备用入口。修改后其它设备登录立即失效，当前设备不受影响。</p>
        </div>
        <TextField label="新密码" hint="至少 12 位" type="password" value={pwd} onValue={setPwd} autoComplete="new-password" />
        <div><Button size="sm" disabled={pwd.length < 12} onClick={() => void save({ admin_password: pwd }, "密码已修改").then((ok) => { if (ok) { setPwd(""); sessions.load() } })}>修改密码</Button></div>
      </Card>
    </Stack>
  )
}
