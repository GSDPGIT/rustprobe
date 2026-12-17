import { showFailure, useState } from "@/lib/editor"
import { Badge, Button, Card, Columns, Flow, Stack, stack } from "@/components/ui"
import { Upload } from "lucide-react"
import { useFileChoice, foldSection, fieldBody, SwitchRow, TextField } from "@/components/FieldKit"
import { ZoneInput } from "@/components/CompletionField"
import { browserClock, hubZoneName, utcOffset } from "@/lib/displayUnits"
import { unresolvedOf, useSettings, zonesOf } from "@/lib/siteOptions"
import { OpsPubkeyCard, ReadonlyApiKeysCard, ScriptableWidgetFold } from "@/pages/settings/IntegrationsCards"

export { Update } from "./ReleaseCenter"

const ICON_CAP = 20 * 1024
const dataUrlSize = (u: string) => Math.floor(((u.length - u.indexOf(",") - 1) * 3) / 4)

function safeIconSrc(raw: string): string {
  const s = raw.trim()
  if (!s) return "/favicon.svg?theme"
  if (/^https:\/\//i.test(s) || (s.startsWith("/") && !s.startsWith("//"))) return s
  if (/^data:image\/(?:png|webp|x-icon|vnd\.microsoft\.icon|jpeg|gif|svg\+xml)(?:;charset=utf-8)?;base64,[A-Za-z0-9+/=]+$/i.test(s)) return s
  return "/favicon.svg?theme"
}

function drawSquare(img: HTMLImageElement, px: number, bg?: string) {
  const c = document.createElement("canvas")
  c.width = c.height = px
  const g = c.getContext("2d")!
  if (bg) { g.fillStyle = bg; g.fillRect(0, 0, px, px) }
  const w = img.naturalWidth || px
  const h = img.naturalHeight || px
  const scale = px / Math.max(w, h)
  g.drawImage(img, (px - w * scale) / 2, (px - h * scale) / 2, w * scale, h * scale)
  return c
}

async function buildIconPair(file: File) {
  const blobUrl = URL.createObjectURL(file)
  try {
    const img = Object.assign(new Image(), { src: blobUrl })
    await img.decode().catch(() => { throw new Error("这张图片打不开，换一张 PNG、SVG 或 ICO 试试") })
    const favicon = file.type === "image/svg+xml" && file.size <= ICON_CAP
      ? await new Promise<string>((ok, fail) => { const r = new FileReader(); r.onload = () => ok(String(r.result)); r.onerror = () => fail(new Error("读取图片失败，请重新选择")); r.readAsDataURL(file) })
      : drawSquare(img, 64).toDataURL()
    // Reuse the same raster for JPEG quality retries instead of redrawing
    // the potentially large original image on every step.
    const touch = drawSquare(img, 180, "#fff")
    let touch_icon = touch.toDataURL()
    for (let q = 0.9; dataUrlSize(touch_icon) > ICON_CAP && q > 0.3; q -= 0.15) {
      touch_icon = touch.toDataURL("image/jpeg", q)
    }
    return { favicon, touch_icon }
  } finally { URL.revokeObjectURL(blobUrl) }
}

export function SettingsTab({ site, onSaved }: { site: string; onSaved: () => void }) {
  const { s, get: str, text, set, save, toggle } = useSettings()
  const [issuedKey, setIssuedKey] = useState("")
  const siteIcon = useFileChoice("image/png,image/x-icon,image/svg+xml,image/webp,image/jpeg,image/gif,.ico")
  if (!s) return null

  const zones = zonesOf(s)
  const hubOffset = Number(s.timezone_offset ?? 0)
  const browser = browserClock()
  const matchedZone = hubZoneName(browser.zone, zones)
  const siteBase = String(s.site_url || site || location.origin)

  async function applyIcons(pair: { favicon: string; touch_icon: string }, notice: string) {
    if (!await save(pair, notice)) return
    const icon = document.querySelector<HTMLLinkElement>('link[rel="icon"]')
    if (icon) icon.href = `/admin/favicon.svg?${Date.now()}`
  }

  const hasIcon = Boolean(s.favicon)
  const general = [
    {
      key: "site_name",
      label: "站点名称",
      placeholder: "RustProbe",
    },
    {
      key: "site_url",
      spellCheck: false,
      label: "站点主域名 (site_url)",
      hint: "例如 https://probe.example.com；用于安装脚本、Passkey / OIDC 安全源绑定与 RSS 链接",
      placeholder: "https://probe.example.com",
    },
    {
      key: "retention_days",
      label: "历史数据保留天数",
      hint: "1–365 天，超出的自动清理，累计流量不受影响",
      helpWidth: "max-w-66 min-[408px]:max-w-94",
      help: <><p>默认 <span className="whitespace-nowrap">30 天</span>，能看约一个月的历史。</p><p>最近 <span className="whitespace-nowrap">7 天</span>按分钟保存，更早的按小时保存：超过一周的图表上，两者画出来几乎一样，按小时存只占几十分之一的空间。</p><p>上限 <span className="whitespace-nowrap">365 天</span>。</p></>,
      type: "number",
      className: "tnum",
      placeholder: "30",
    },
  ]
  const proxy = {
    label: "GitHub 代理",
    hint: "留空直连，只在 hub 拉不到 GitHub Release 时填",
    helpWidth: "max-w-58 min-[376px]:max-w-86",
    help: <p>agent 有签名校验，主题包没有，只填信得过的镜像。</p>,
    ...text("github_proxy"),
    placeholder: "https://ghfast.top",
  }

  const saveGeneral = async () => {
    const saved = await save({
      site_name: str("site_name"), site_url: str("site_url").trim(), retention_days: String(s.retention_days || "30"),
      github_proxy: str("github_proxy"), timezone: str("timezone").trim(),
      origin_cdn_only: s.origin_cdn_only === "on" ? "on" : "off", public_page: s.public_page === "off" ? "off" : "on",
    })
    if (saved) onSaved()
  }

  return stack({},
    <Card variant="panel">
      <Columns>
        {general.map(({ key, ...input }) => <TextField key={key} {...input} {...text(key)} />)}
        {fieldBody({ label: "站点图标", hint: "标签页、书签和手机主屏幕上的图标，选好即生效，换主题也保留" },
          <Flow>
            {!hasIcon && <span className="text-sm text-muted-foreground">默认</span>}
            <Flow fixed gap={0} className="size-9 justify-center rounded-md border"><img src={safeIconSrc(str("favicon"))} alt="站点图标" className="size-6 object-contain" /></Flow>
            <Button size="sm" variant="outline" onClick={siteIcon.open}><Upload /> 选择图标</Button>
            {hasIcon && <Button size="sm" variant="ghost" onClick={() => void applyIcons({ favicon: "", touch_icon: "" }, "已换回主题自带的图标")}>用主题自带的</Button>}
            {siteIcon.input(file => void buildIconPair(file).then(pair => applyIcons(pair, "站点图标已更新"), error => showFailure(error)))}
          </Flow>
        )}
        {fieldBody({ label: "时区", hint: `今日流量、到期汇总和通知时间按它算，当前 ${utcOffset(hubOffset)}` },
          <>
            <ZoneInput zones={zones} empty={`跟随系统（${str("timezone_system", "名称未知")}）`} value={str("timezone")} onChange={(v) => set("timezone", v)} />
            {unresolvedOf(s).includes(str("timezone")) && <p className="text-xs text-amber-600 dark:text-amber-400">{str("timezone")} 在 hub 所在机器上找不到，现按系统时区计算；装上 tzdata 即恢复</p>}
            {hubOffset !== browser.offset && (
              <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-amber-600 dark:text-amber-400">
                <span>hub 按 {utcOffset(hubOffset)} 计日期，这台浏览器是 {utcOffset(browser.offset)}</span>
                {matchedZone && s.timezone !== matchedZone && <Button size="xs" variant="outline" onClick={() => set("timezone", matchedZone)}>改用 {matchedZone}</Button>}
              </p>
            )}
        </>
        )}
        <TextField {...proxy} />
      </Columns>
      <Stack>
        <SwitchRow label="开放公开状态页" hint="关闭后所有页面需登录" {...toggle("public_page", true)} />
        <SwitchRow
          label="信任已签名的代理客户端地址"
          hint={s.proxy_ip_secret_configured === true ? "代理签名密钥已配置" : "未配置签名密钥时始终使用连接对端地址"}
          extra={<p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"><span>当前用于登录和订阅限额的地址</span><code className="rounded-md border bg-muted/50 px-1.5 py-0.5 font-mono text-foreground select-all">{str("your_address", "未知")}</code></p>}
          helpWidth="max-w-62 min-[392px]:max-w-90 min-[440px]:max-w-104"
          help={<><p>先在 Hub 服务环境设置 RUSTPROBE_TRUSTED_PROXY_SECRET，长度至少 32 字节。代理需从可信边界取得客户端 IP，并生成该地址的 HMAC-SHA256 签名。</p><p>可用 openssl rand -hex 32 生成密钥。代理发送单值 X-RustProbe-Client-IP 和 X-RustProbe-Client-IP-Signature，签名内容为 rustprobe-client-ip-v1: 后接规范化 IP，密钥使用环境变量的原始文本。</p><p>Hub 仅接受有效签名。缺少签名、签名错误或重复头时按 TCP 连接对端限流。</p></>}
          {...toggle("origin_cdn_only", false)}
        />
      </Stack>
      <div><Button size="sm" onClick={saveGeneral}>保存站点设置</Button></div>
    </Card>,
    <OpsPubkeyCard pubkey={str("ops_pubkey")} onChangePubkey={(v) => set("ops_pubkey", v)} onSavePubkey={(hex) => save({ ops_pubkey: hex }, hex ? "零信任运维公钥已保存" : "已清除零信任运维公钥")} />,
    <ReadonlyApiKeysCard site={siteBase} onKeyIssued={setIssuedKey} />,
    foldSection({
      title: "公网 IP 黑名单自动巡检 (RBL)", summary: "由 Hub 低频自动校验各公开节点 IPv4 是否被主流反垃圾邮件与反欺诈黑名单收录",
      badge: <Badge variant={s.rbl_enable === "on" ? "secondary" : "outline"} className="font-normal">{s.rbl_enable === "on" ? "已开启" : "未开启"}</Badge>,
    }, <SwitchRow label="启用全站节点 IP 定期 RBL 信誉巡检 (rbl_enable)" hint="开启后定期对公网节点执行 DNSBL 查询，命中黑名单时在节点详情展示并触发 RBL 告警通知" checked={s.rbl_enable === "on"} onChange={(v) => { const flag = v ? "on" : "off"; set("rbl_enable", flag); void save({ rbl_enable: flag }, v ? "已开启全局 RBL 自动巡检" : "已关闭全局 RBL 自动巡检") }} />),
    <ScriptableWidgetFold key={issuedKey || "default"} site={siteBase} initialKey={issuedKey} />,
  )
}
