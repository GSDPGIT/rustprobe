import { type ReactNode, useCallback, useEffect, useRef, useState } from "react"
import { Copy } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, copy, Field, OptionRow, TextField } from "@/components/FieldKit"
import { nameText } from "@/components/ScopePickers"
import {
  Button,
  Columns,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Modal,
  Stack,
  Switch,
} from "@/components/ui"
import { api, badIfaceName, currentIface, type IfaceChoice, ifaceChoice, ifaceSpec, type Node } from "@/lib/controlClient"
import { type CommandPlatform, installCommand, registerCommand } from "@/lib/agentCommands"
import { type Settings, useSettings } from "@/lib/siteOptions"
import { CommandPanel } from "@/pages/shared/PagePrimitives"

const OS_MODES: { key: CommandPlatform; label: string }[] = [{ key: "unix", label: "Linux / macOS / BSD" }, { key: "windows", label: "Windows (PowerShell)" }]
const OS_NOTES: Record<CommandPlatform, string> = { unix: "以 root 执行，需 OpenSSL 3。FreeBSD 需手动提供自建 Agent。", windows: "在管理员 PowerShell 中执行，需 OpenSSL 3。" }
const PUBKEY_RE = /^([0-9a-fA-F]{64}|[A-Za-z0-9+/_-]{43}={0,2})$/

export function useRegisterWindow(enabled = true) {
  const [key, setKey] = useState("")
  const [endsAt, setEndsAt] = useState(0)
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000))
  const revRef = useRef(0)

  const setWin = useCallback((k: string, ttl: number) => {
    const t = Math.floor(Date.now() / 1000)
    setKey(k); setNowSec(t); setEndsAt(t + ttl)
  }, [])

  const sync = useCallback(() => {
    if (!enabled) return
    const rev = ++revRef.current
    api<Settings>("/settings").then((cfg) => { if (rev === revRef.current) setWin(String(cfg.register_key ?? ""), Number(cfg.register_left ?? 0)) }).catch(() => {})
  }, [enabled, setWin])

  useEffect(() => { if (enabled) sync() }, [enabled, sync])

  const active = key !== "" && endsAt > nowSec
  useEffect(() => {
    if (!active) return
    let timer: ReturnType<typeof setInterval> | null = null
    const tick = () => setNowSec(Math.floor(Date.now() / 1000))
    const stop = () => { if (timer) { clearInterval(timer); timer = null } }
    const start = () => { if (document.visibilityState === "visible" && !timer) timer = setInterval(tick, 1000) }
    const onVis = () => { if (document.visibilityState === "visible") { tick(); start() } else stop() }
    start()
    document.addEventListener("visibilitychange", onVis)
    return () => { stop(); document.removeEventListener("visibilitychange", onVis) }
  }, [active])

  return {
    key, left: key === "" ? 0 : Math.max(0, endsAt - nowSec), sync,
    async open() {
      try { const r = await api<{ register_key: string; register_left: number }>("/register-window", { method: "POST" }); revRef.current++; setWin(r.register_key, r.register_left) }
      catch (e) { toast.error((e as Error).message) }
    },
    async close() {
      try { await api("/register-window", { method: "DELETE" }); revRef.current++; setKey(""); setEndsAt(0); toast.success("注册窗口已关闭") }
      catch (e) { toast.error((e as Error).message) }
    },
  }
}

function ifaceLabel(raw: string): string {
  const c = ifaceChoice(raw)
  return [c.only && `只统计 ${c.only.replaceAll(",", "、")}`, c.skip && `不统计 ${c.skip.replaceAll(",", "、")}`].filter(Boolean).join("；") || "默认规则"
}

function useDeployFlags(baseInterval?: number | null, baseIface?: string) {
  const [ivRaw, setIvRaw] = useState<string>()
  const ivText = ivRaw ?? String(baseInterval ?? 1)
  const ivFlag = ivRaw === undefined || ivRaw === "" ? undefined : Math.min(3600, Math.max(1, Math.round(Number(ivText) || 1)))

  const [ifOn, setIfOn] = useState(Boolean(baseIface))
  const [ifVal, setIfVal] = useState<IfaceChoice>(() => ifaceChoice(baseIface ?? ""))
  const ifErr = ifOn ? badIfaceName(ifVal) : undefined
  const ifCompiled = ifaceSpec(ifVal)

  const { s } = useSettings(true)
  const defaultKey = String(s?.ops_pubkey ?? "").trim()
  const [pkOnRaw, setPkOnRaw] = useState<boolean | null>(null)
  const [pkTextRaw, setPkTextRaw] = useState<string | null>(null)
  const pkOn = pkOnRaw ?? defaultKey !== ""
  const pkText = pkTextRaw ?? defaultKey
  const pkTrim = pkText.trim()
  const pkOk = !pkOn || PUBKEY_RE.test(pkTrim)

  return {
    interval: { text: ivText, set: setIvRaw, current: baseInterval, flag: ivFlag },
    iface: { on: ifOn, setOn: setIfOn, value: ifVal, setValue: setIfVal, current: baseIface, error: ifErr, valid: !ifErr, flag: ifOn && ifCompiled !== null ? ifCompiled : undefined },
    pubkey: { on: pkOn, setOn: setPkOnRaw, value: pkText, setValue: setPkTextRaw, configured: defaultKey, valid: pkOk, flag: pkOnRaw === false ? "" : pkOn && pkOk && pkTrim ? pkTrim : undefined },
  }
}

function DeployOptionList({ opts, batch = false, extra }: { opts: ReturnType<typeof useDeployFlags>; batch?: boolean; extra?: ReactNode }) {
  const { interval, iface, pubkey } = opts
  const ifNote = iface.on ? (batch ? "每台机器都按这里的设置统计" : "覆盖这台机器原有的设置") : (batch ? "关闭时各台机器沿用原有设置，新机器按默认规则" : "关闭时沿用机器上原有的设置，转发流量的机器才需要指定")
  return (
    <section className="space-y-3">
      <h3 className="text-sm font-medium">安装选项</h3>
      {extra}
      <OptionRow title="上报间隔" hint={batch ? "1–3600 秒，默认 1 秒。这一批机器都按这个间隔上报，机器多时可以调大" : <>1–3600 秒，默认 1 秒。不改动时沿用机器上原有的间隔{interval.current && <span className="tnum mt-0.5 block">当前：{interval.current} 秒</span>}</>}>
        <span className="flex shrink-0 items-center gap-2 text-muted-foreground">
          <Input inputMode="numeric" value={interval.text} placeholder={String(interval.current ?? 1)} onChange={(e) => interval.set(e.target.value.replace(/\D/g, ""))} aria-label="上报间隔（秒）" className="tnum h-8 w-20 bg-background text-right" />秒
        </span>
      </OptionRow>
      <OptionRow
        title="指定统计的网卡"
        hint={<>{ifNote}{iface.current !== undefined && <span className="mt-0.5 block">当前：{ifaceLabel(iface.current)}</span>}</>}
        toggle
        below={iface.on && (
          <Stack space={2.5}>
            <Columns gap={3}>
              {([["only", "只统计", "如 WAN 口 eth1 或 pppoe-wan"], ["skip", "不统计", "如 LAN 口 eth0"]] as const).map(([k, lbl, ph]) => (
                <Field key={k} label={lbl}><Input value={iface.value[k]} onChange={(e) => iface.setValue({ ...iface.value, [k]: e.target.value })} placeholder={ph} spellCheck={false} aria-invalid={iface.error?.list === k} className="bg-background font-mono text-xs" /></Field>
              ))}
            </Columns>
            <p className={`text-xs leading-relaxed ${iface.error ? "text-destructive" : "text-muted-foreground"}`}>{iface.error ? `「${iface.error.name}」不是有效的网卡名：写完整的名字，多个用逗号分隔` : "写完整的网卡名，多个用逗号分隔。两项都留空即恢复默认规则。"}</p>
          </Stack>
        )}
      >
        <Switch checked={iface.on} onCheckedChange={iface.setOn} />
      </OptionRow>
      <OptionRow
        title="注入零信任运维公钥 (--admin-pubkey)"
        hint={pubkey.on ? (pubkey.configured ? "已自动带入「设置」页配置的 Ed25519 公钥，装好即可使用进程巡检与服务重启" : "填入 64 位十六进制或 Base64URL 公钥") : "手动关闭会清除 Agent 上的运维公钥；未设置时沿用原有公钥"}
        toggle
        below={pubkey.on && (
          <Stack space={1.5}>
            <Input value={pubkey.value} onChange={(e) => pubkey.setValue(e.target.value)} spellCheck={false} aria-invalid={!pubkey.valid} placeholder="64 位十六进制 Ed25519 公钥" className="bg-background font-mono text-xs" />
            {!pubkey.valid && <p className="text-xs text-destructive">请填写有效的 32 字节 Ed25519 公钥（64 位十六进制或 43 位 Base64URL）</p>}
          </Stack>
        )}
      >
        <Switch checked={pubkey.on} onCheckedChange={pubkey.setOn} />
      </OptionRow>
    </section>
  )
}

export function RegisterDialog({ site, reg, onClose }: { site: string; reg: ReturnType<typeof useRegisterWindow>; onClose: () => void }) {
  const [plat, setPlat] = useState<CommandPlatform>("unix")
  const [nodeName, setNodeName] = useState("")
  const opts = useDeployFlags()
  const cmd = reg.left > 0 && opts.iface.valid && opts.pubkey.valid ? registerCommand(site, reg.key, opts.interval.flag, opts.iface.flag, plat, opts.pubkey.flag, nodeName) : ""
  const placeholder = !opts.iface.valid ? "网卡名有误，改正后显示命令" : "管理员公钥有误，改正后显示命令"
  const remainText = `${Math.floor(reg.left / 60)}:${String(reg.left % 60).padStart(2, "0")}`

  return (
    <Modal onClose={onClose} preventAutoFocus className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl">
      <DialogHeader><DialogTitle>批量添加</DialogTitle></DialogHeader>
      <Stack space={5}>
        <p className="text-sm text-muted-foreground">开一个一小时的注册窗口。期间这条命令在任意机器上跑一次，那台机器就会自己出现在列表里，名字默认是「节点 N」（N 是节点编号）。命令里没有任何一台机器的凭证，可以同时发给多台机器。</p>
        <DeployOptionList opts={opts} batch extra={
          <TextField
            label="自定义节点名（可选）"
            hint="留空则默认命名为「节点 N」，只对新注册的节点生效；填入后会自动嵌入安装命令参数"
            maxLength={64}
            value={nodeName}
            onValue={setNodeName}
            placeholder="例如：HK-CMI-01（留空按默认编号）"
            className="bg-background"
          />
        } />
        {reg.left > 0 ? (
          <section className="space-y-2.5 border-t pt-5">
            <CommandPanel title="安装命令" platform={plat} onPlatformChange={setPlat} platformOptions={OS_MODES} hint={OS_NOTES[plat]} command={cmd} placeholder={placeholder} commandClass="max-h-40 min-h-24" />
            <p className="text-xs leading-relaxed text-muted-foreground">
              如需给单台机器单独命名，可在上方填写「自定义节点名」生成专属命令。
              <a className="ml-1 underline underline-offset-2 hover:text-foreground" href="https://github.com/GSDPGIT/rustprobe#readme" target="_blank" rel="noreferrer">查看部署文档</a>
            </p>
            <OptionRow title={<span className="tnum">窗口 {remainText} 后自动关闭</span>} hint="到点自动失效，装完了也可以现在就关">
              <Button variant="outline" size="sm" onClick={reg.close}>立即关闭</Button>
            </OptionRow>
          </section>
        ) : <Button onClick={reg.open}>开启一小时窗口</Button>}
      </Stack>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose}>关闭</Button>
        <Button onClick={() => copy(cmd)} disabled={!cmd}><Copy className="size-4" /> 复制</Button>
      </DialogFooter>
    </Modal>
  )
}

export function InstallDialog({ node, site, onClose, onRotated }: { node: Node; site: string; onClose: () => void; onRotated: () => void }) {
  const [plat, setPlat] = useState<CommandPlatform>(() => (/windows/i.test(node.os) ? "windows" : "unix"))
  const [tok, setTok] = useState("")
  const [err, setErr] = useState("")
  const [busy, setBusy] = useState(false)
  const [askRot, setAskRot] = useState(false)
  const opts = useDeployFlags(node.interval, currentIface(node))

  useEffect(() => {
    let alive = true
    api<{ token: string }>(`/nodes/${node.id}/token`).then((r) => alive && setTok((v) => v || r.token)).catch((e: Error) => alive && setErr(e.message))
    return () => { alive = false }
  }, [node.id])

  const cmd = tok && opts.iface.valid && opts.pubkey.valid ? installCommand(site, tok, opts.interval.flag, opts.iface.flag, plat, opts.pubkey.flag) : ""
  const fallback = !tok ? (err ? `读取凭证失败：${err}` : "正在读取凭证…") : !opts.iface.valid ? "网卡名有误，改正后显示命令" : "运维公钥格式有误，改正后显示命令"

  const rotate = async () => {
    setBusy(true)
    try {
      const r = await api<{ token: string }>(`/nodes/${node.id}/token`, { method: "POST" })
      setTok(r.token); setErr(""); setAskRot(false); toast.success("凭证已换发，需用新命令重装"); onRotated()
    } catch (e) {
      toast.error((e as Error).message)
      api<{ token: string }>(`/nodes/${node.id}/token`).then((r) => setTok(r.token)).catch(() => {})
    } finally { setBusy(false) }
  }

  return (
    <Modal
      onClose={onClose}
      preventAutoFocus
      className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl"
      nestedDialog={askRot && <ConfirmDialog title={`给「${node.name}」换发凭证？`} description="旧凭证立即作废，agent 掉线，必须用新命令重装。仅在凭证可能泄露时使用。" confirmLabel="换发凭证" busy={busy} onClose={() => setAskRot(false)} onConfirm={rotate} />}
    >
      <DialogHeader>
        <DialogTitle>{nameText(node.name)}</DialogTitle>
        {node.agent_version && <DialogDescription className="tnum">当前 agent v{node.agent_version}</DialogDescription>}
      </DialogHeader>
      <Stack space={5}>
        <DeployOptionList opts={opts} />
        <section className="border-t pt-5"><CommandPanel title="安装命令" platform={plat} onPlatformChange={setPlat} platformOptions={OS_MODES} hint={OS_NOTES[plat]} command={cmd} placeholder={fallback} commandClass="max-h-40 min-h-24" /></section>
        <OptionRow title="换发凭证" hint="旧凭证立即作废，agent 掉线，需用新命令重装"><Button variant="outline" size="sm" disabled={busy} onClick={() => setAskRot(true)}>换发</Button></OptionRow>
      </Stack>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose}>关闭</Button>
        <Button onClick={() => copy(cmd)} disabled={!cmd}><Copy className="size-4" /> 复制</Button>
      </DialogFooter>
    </Modal>
  )
}
