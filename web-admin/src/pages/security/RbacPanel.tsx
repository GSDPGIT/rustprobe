import { useCallback, useEffect, useState } from "react"
import { Pencil, Plus, Trash2, Users } from "lucide-react"
import { toast } from "sonner"
import { AdvancedFold, ConfirmDialog, Field, Segments, TextField } from "@/components/common"
import { Badge, Button, Columns, Input, Row, Stack } from "@/components/ui"
import { createUser, deleteUser, groupsOf, listUsers, normalizeGroupsCsv, updateUser, useStaticNodes, type PanelUser, type UserRole } from "@/lib/api"
import { DialogFormShell } from "@/pages/fleet/fleetUi"

const ROLES: readonly { key: UserRole; label: string; desc: string; cls: string }[] = [
  { key: "admin", label: "Admin", desc: "全权管理员：拥有面板完整管理、安全设置与节点增删权限", cls: "border-violet-500/35 bg-violet-500/10 text-violet-700 dark:text-violet-300" },
  { key: "operator", label: "Operator", desc: "运维协同：可查看授权分组节点与拨测，设置维护静默窗口", cls: "border-sky-500/35 bg-sky-500/10 text-sky-700 dark:text-sky-300" },
  { key: "viewer", label: "Viewer", desc: "只读巡检：仅可只读浏览授权分组下的节点实时监控与服务探测状态", cls: "border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" },
]

function UserEditorDialog({ initial, knownGroups, onClose, onSaved }: { initial: Partial<PanelUser>; knownGroups: string[]; onClose: () => void; onSaved: () => void }) {
  const editing = typeof initial.id === "number"
  const [username, setUsername] = useState(initial.username ?? ""), [password, setPassword] = useState("")
  const [role, setRole] = useState<UserRole>(initial.role ?? "viewer"), [groupText, setGroupText] = useState(() => normalizeGroupsCsv(initial.allowed_groups)), [busy, setBusy] = useState(false)
  const picked = normalizeGroupsCsv(groupText).split(",").filter(Boolean)
  const roleInfo = ROLES.find((r) => r.key === role) ?? ROLES[2]

  const toggleGroup = (g: string) => { const s = new Set(picked); if (s.has(g)) s.delete(g); else s.add(g); setGroupText([...s].join(", ")) }

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    const clean = username.trim()
    if (!clean) return void toast.error("请填写子账号用户名")
    if (clean.toLowerCase() === "admin") return void toast.error("admin 为主控保留标识，请使用其它子账号用户名")
    if (!editing && password.length < 10) return void toast.error("子账号初始密码至少需要 10 位")
    if (editing && password !== "" && password.length < 10) return void toast.error("新密码至少需要 10 位（留空则保持不变）")
    const allowed_groups = role === "admin" ? "" : normalizeGroupsCsv(groupText)
    setBusy(true)
    try {
      if (editing) { await updateUser(initial.id!, { username: clean, role, allowed_groups, ...(password ? { password } : {}) }); toast.success(`子账号「${clean}」已更新`) }
      else { await createUser({ username: clean, password, role, allowed_groups }); toast.success(`子账号「${clean}」已创建`) }
      onClose(); onSaved()
    } catch (err) { toast.error((err as Error).message) } finally { setBusy(false) }
  }

  return (
    <DialogFormShell title={editing ? `编辑子账号「${initial.username}」` : "创建 RBAC 子账号"} description="子账号通过登录页「切换子账号登录」输入用户名与密码进入后台，自动按角色与授权分组隔离视野。"
      maxWidth="sm:max-w-lg" noValidate preventAutoFocus onClose={onClose} onSubmit={submit} submitLabel={busy ? "保存中…" : editing ? "保存修改" : "创建账号"} submitDisabled={busy}>
      <Columns>
        <TextField
          label="用户名"
          autoFocus={!editing}
          maxLength={32}
          spellCheck={false}
          value={username}
          onValue={setUsername}
          placeholder="例如：ops-asia"
        />
        <TextField
          label={editing ? "重置密码（可选）" : "初始密码"}
          hint={editing ? "留空保持原密码不变；修改时至少 10 位" : "至少 10 位"}
          type="password"
          autoComplete="new-password"
          value={password}
          onValue={setPassword}
          placeholder={editing ? "••••••••••" : "至少 10 位密码"}
        />
      </Columns>
      <Field label="角色权限 (Role)" hint={roleInfo.desc}><Segments label="子账号角色" value={role} onPick={setRole} options={ROLES.map((r) => ({ key: r.key, label: r.label }))} /></Field>
      {role !== "admin" && (
        <Field label="允许访问的节点分组 (allowed_groups)" hint="逗号分隔多个分组名；留空表示允许查看全部分组（含未分组节点）">
          <Input value={groupText} onChange={(e) => setGroupText(e.target.value)} placeholder="例如：香港主力, 亚太专线（留空为全部分组）" />
          {knownGroups.length > 0 && (
            <Row wrap gap={1.5} className="pt-1">
              <span className="text-[11px] text-muted-foreground">点选现有分组：</span>
              {knownGroups.map((g) => (
                <button key={g} type="button" onClick={() => toggleGroup(g)}
                  className={`rounded-full border px-2 py-0.5 text-[11px] transition-colors ${picked.includes(g) ? "border-primary bg-primary text-primary-foreground font-medium" : "border-border bg-muted/40 text-muted-foreground hover:text-foreground"}`}>{g}</button>
              ))}
            </Row>
          )}
        </Field>
      )}
    </DialogFormShell>
  )
}

export function RbacUsersFold() {
  const { nodes } = useStaticNodes(), knownGroups = groupsOf(nodes)
  const [accounts, setAccounts] = useState<PanelUser[]>([]), [draft, setDraft] = useState<Partial<PanelUser> | null>(null)
  const [toDelete, setToDelete] = useState<PanelUser | null>(null), [deleteBusy, setDeleteBusy] = useState(false)
  const refresh = useCallback(() => { listUsers().then(setAccounts).catch(() => {}) }, [])
  useEffect(() => { refresh() }, [refresh])

  async function confirmDelete() {
    if (!toDelete) return
    setDeleteBusy(true)
    try { await deleteUser(toDelete.id); toast.success(`已删除子账号「${toDelete.username}」`); setToDelete(null); refresh() }
    catch (err) { toast.error((err as Error).message) } finally { setDeleteBusy(false) }
  }

  return (
    <AdvancedFold title="多用户分权与分组隔离 (RBAC)" summary="为团队运维或外部客户签发 Admin / Operator / Viewer 子账号，按节点分组隔离可见范围" onOpen={refresh}
      badge={<Badge variant={accounts.length > 0 ? "secondary" : "outline"} className="tnum font-normal">{accounts.length > 0 ? `${accounts.length} 个子账号` : "仅主控"}</Badge>}>
      <Row wrap split>
        <p className="flex items-center gap-1.5 text-xs text-muted-foreground"><Users className="size-3.5 shrink-0" /><span>Operator 可执行计划维护静默，Admin 可执行签名轻运维，Viewer 可查看授权分组节点。</span></p>
        <Button size="sm" onClick={() => setDraft({ role: "viewer", allowed_groups: "" })}><Plus className="size-4" /> 添加子账号</Button>
      </Row>
      {accounts.length > 0 ? (
        <div className="divide-y rounded-xl border bg-muted/15 px-3.5">
          {accounts.map((acct) => {
            const meta = ROLES.find((r) => r.key === acct.role) ?? ROLES[2], grps = normalizeGroupsCsv(acct.allowed_groups).split(",").filter(Boolean)
            return (
              <Row key={acct.id} wrap split gap={3} className="py-2.5 text-xs">
                <Stack space={1} className="min-w-0">
                  <Row wrap>
                    <span className="text-sm font-medium">{acct.username}</span>
                    <Badge variant="outline" className={`px-1.5 py-0 text-[10px] font-normal ${meta.cls}`}>{meta.label}</Badge>
                    {acct.role === "admin" || !grps.length ? <Badge variant="secondary" className="px-1.5 py-0 text-[10px] font-normal">全部分组</Badge> : grps.map((g) => <Badge key={g} variant="outline" className="px-1.5 py-0 text-[10px] font-normal">分组: {g}</Badge>)}
                  </Row>
                  <div className="tnum text-muted-foreground">创建于 {new Date(acct.created_at * 1000).toLocaleString("zh-CN")} · {acct.last_login_at ? `最近登录 ${new Date(acct.last_login_at * 1000).toLocaleString("zh-CN")}` : "尚未登录"}</div>
                </Stack>
                <Row gap={1}>
                  <Button size="icon" variant="ghost" title="编辑子账号" aria-label="编辑子账号" onClick={() => setDraft(acct)}><Pencil className="size-3.5" /></Button>
                  <Button size="icon" variant="ghost" title="删除子账号" aria-label="删除子账号" onClick={() => setToDelete(acct)}><Trash2 className="size-3.5 text-destructive" /></Button>
                </Row>
              </Row>
            )
          })}
        </div>
      ) : <div className="rounded-xl border border-dashed py-6 text-center text-xs text-muted-foreground">暂未创建子账号。单人自用无需配置，保持极简主控登录即可。</div>}
      {draft && <UserEditorDialog initial={draft} knownGroups={knownGroups} onClose={() => setDraft(null)} onSaved={refresh} />}
      {toDelete && <ConfirmDialog title={`删除子账号「${toDelete.username}」？`} description="删除后该子账号将无法再登录后台，已建立的会话也会失效。" confirmLabel="确认删除" busy={deleteBusy} onClose={() => setToDelete(null)} onConfirm={confirmDelete} />}
    </AdvancedFold>
  )
}
