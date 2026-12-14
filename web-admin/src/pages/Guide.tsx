import { AlertTriangle, ArrowLeft, ArrowRight, BookOpen, Check, ChevronRight, Compass, Copy, ExternalLink, Info, Lightbulb, Search, X } from "lucide-react"
import { useEffect, useMemo, useState } from "react"
import { toast } from "sonner"
import {
  Badge,
  Button,
  Card,
  Cluster,
  Columns,
  Input,
  Row,
  Split,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Toolbar,
} from "@/components/ui"
import type { UserRole } from "@/lib/controlClient"
import { filterGuideSections, GITHUB_GUIDE_BASE, GUIDE_GROUPS, GUIDE_SECTIONS, type GuideAction, type GuideBlock, renderGuideCode } from "@/lib/guideData"

const HOT_TERMS = ["国旗", "三网回程", "流媒体", "卡片监控", "traceroute", "push:", "DDNS", "SLA"]
const CALLOUT_THEME = {
  warning: { box: "border-amber-500/40 bg-amber-500/8 text-amber-950 dark:text-amber-100", ico: "text-amber-600 dark:text-amber-400", Icon: AlertTriangle },
  tip: { box: "border-emerald-500/40 bg-emerald-500/8 text-emerald-950 dark:text-emerald-100", ico: "text-emerald-600 dark:text-emerald-400", Icon: Lightbulb },
  info: { box: "border-sky-500/40 bg-sky-500/8 text-sky-950 dark:text-sky-100", ico: "text-sky-600 dark:text-sky-400", Icon: Info },
} as const

const hashSectionId = () => {
  const raw = location.hash.replace(/^#/, "").trim()
  return GUIDE_SECTIONS.some((s) => s.id === raw) ? raw : GUIDE_SECTIONS[0].id
}

function CodeBlock({ title, lang, code, site }: { title?: string; lang?: string; code: string; site: string }) {
  const [copied, setCopied] = useState(false)
  const rendered = useMemo(() => renderGuideCode(code, site), [code, site])
  const copy = async () => {
    try { await navigator.clipboard.writeText(rendered); setCopied(true); toast.success("已复制到剪贴板"); setTimeout(() => setCopied(false), 1800) }
    catch { toast.error("复制失败，请手动选中复制") }
  }
  return (
    <div className="overflow-hidden rounded-lg border bg-muted/40">
      <Split className="border-b bg-muted/60 px-3 py-1.5 text-xs">
        <span className="font-medium text-foreground/85">{title || lang || "命令"}</span>
        <Button variant="ghost" size="sm" className="h-6 gap-1 px-2 text-xs" onClick={copy}>
          {copied ? <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" /> : <Copy className="size-3.5" />}{copied ? "已复制" : "复制"}
        </Button>
      </Split>
      <pre className="overflow-x-auto p-3 font-mono text-xs leading-relaxed text-foreground"><code>{rendered}</code></pre>
    </div>
  )
}

function CalloutBlock({ tone, title, text }: { tone: "tip" | "warning" | "info"; title: string; text: string }) {
  const { box, ico, Icon } = CALLOUT_THEME[tone]
  return (
    <div className={`flex gap-3 rounded-lg border border-l-4 px-3.5 py-3 text-sm ${box}`}>
      <Icon className={`mt-0.5 size-4 shrink-0 ${ico}`} />
      <Stack space={1} className="min-w-0"><div className="font-medium leading-snug">{title}</div><p className="text-xs leading-relaxed opacity-90">{text}</p></Stack>
    </div>
  )
}

export function Guide({ site, role, go }: { site: string; role: UserRole; go: (to: string) => void }) {
  const isAdmin = role === "admin"
  const [query, setQuery] = useState(""), [activeId, setActiveId] = useState<string>(hashSectionId)
  useEffect(() => {
    const sync = () => setActiveId(hashSectionId())
    addEventListener("hashchange", sync)
    return () => removeEventListener("hashchange", sync)
  }, [])

  const filtered = useMemo(() => filterGuideSections(query), [query])
  const section = useMemo(() => filtered.find((s) => s.id === activeId) ?? filtered[0] ?? GUIDE_SECTIONS[0], [filtered, activeId])
  const idxAll = GUIDE_SECTIONS.findIndex((s) => s.id === section.id)
  const prevSec = idxAll > 0 ? GUIDE_SECTIONS[idxAll - 1] : null
  const nextSec = idxAll >= 0 && idxAll < GUIDE_SECTIONS.length - 1 ? GUIDE_SECTIONS[idxAll + 1] : null

  const openSec = (id: string) => { setActiveId(id); history.replaceState({}, "", `/admin/guide#${id}`); window.scrollTo({ top: 0, behavior: "smooth" }) }
  const runAction = (a: GuideAction) => a.path.startsWith("/admin/guide#") ? (setQuery(""), openSec(a.path.slice("/admin/guide#".length))) : go(a.path)

  const renderBlock = (b: GuideBlock, idx: number) => {
    if (b.type === "heading") return <Stack key={idx} space={1} className="pt-2"><h3 className="text-base font-semibold tracking-tight">{b.title}</h3>{b.subtitle && <p className="text-xs text-muted-foreground">{b.subtitle}</p>}</Stack>
    if (b.type === "paragraph") return <p key={idx} className="text-sm leading-relaxed text-foreground/90">{b.text}</p>
    if (b.type === "callout") return <CalloutBlock key={idx} tone={b.tone} title={b.title} text={b.text} />
    if (b.type === "code") return <CodeBlock key={idx} title={b.title} lang={b.lang} code={b.code} site={site} />
    if (b.type === "table") return (
      <div key={idx} className="overflow-x-auto rounded-lg border">
        <Table>
          <TableHeader><TableRow>{b.headers.map((h) => <TableHead key={h} className="whitespace-nowrap text-xs">{h}</TableHead>)}</TableRow></TableHeader>
          <TableBody>{b.rows.map((row, r) => <TableRow key={r}>{row.map((c, j) => <TableCell key={j} className={`text-xs leading-relaxed ${j === 0 ? "font-medium text-foreground" : "text-muted-foreground"}`}>{c}</TableCell>)}</TableRow>)}</TableBody>
        </Table>
      </div>
    )
    if (b.type === "steps") return (
      <Stack key={idx} space={2.5}>
        {b.items.map((item, s) => (
          <div key={s} className="flex gap-3 rounded-lg border bg-card/60 p-3.5">
            <span className="mt-0.5 flex size-5 shrink-0 items-center justify-center rounded-full bg-primary/12 text-[11px] font-semibold text-primary">{s + 1}</span>
            <Stack space={1.5} className="min-w-0 flex-1">
              <div className="text-sm font-medium leading-snug">{item.title}</div>
              <p className="text-xs leading-relaxed text-muted-foreground">{item.detail}</p>
              {item.action && (!item.action.adminOnly || isAdmin) && (
                <div className="pt-0.5"><Button variant="outline" size="sm" className="h-7 gap-1 px-2.5 text-xs" onClick={() => runAction(item.action!)}>{item.action.label}<ChevronRight className="size-3.5" /></Button></div>
              )}
            </Stack>
          </div>
        ))}
      </Stack>
    )
    return (
      <div key={idx} className="grid gap-2.5">
        {b.items.map((item, i) => (
          <div key={i} className="flex flex-col justify-between gap-2.5 rounded-lg border bg-card/70 p-3.5 transition-colors hover:bg-muted/30 sm:flex-row sm:items-center">
            <Stack space={1} className="min-w-0">
              <Cluster><span className="text-sm font-medium">{item.feature}</span>{item.adminOnly && !isAdmin && <Badge variant="outline" className="text-[10px] font-normal">需管理员权限</Badge>}</Cluster>
              <div className="text-xs text-muted-foreground"><span className="font-medium text-foreground/80">入口：</span>{item.location}</div>
              <div className="text-xs text-muted-foreground"><span className="font-medium text-foreground/80">要点：</span>{item.keySetting}</div>
            </Stack>
            {(!item.adminOnly || isAdmin) && <Button variant="secondary" size="sm" className="h-8 shrink-0 gap-1 self-start sm:self-center" onClick={() => go(item.path)}>直达设置<ArrowRight className="size-3.5" /></Button>}
          </div>
        ))}
      </div>
    )
  }

  return (
    <Stack space={5}>
      <Toolbar gap={3}>
        <Stack space={1}>
          <Row><BookOpen className="size-5 text-primary" /><h1 className="text-xl font-semibold tracking-tight">使用指南与功能地图</h1><Badge variant="secondary" className="font-normal">离线内置 · 与 GitHub 同步</Badge></Row>
          <p className="text-sm text-muted-foreground">按场景分章整理的完整中文操作手册，支持关键词秒搜、一键复制命令与直达对应后台配置页。</p>
        </Stack>
        <Button variant="outline" size="sm" asChild><a href={`${GITHUB_GUIDE_BASE}/${section.githubFile}`} target="_blank" rel="noreferrer"><ExternalLink className="size-3.5" />在 GitHub 查看本章</a></Button>
      </Toolbar>

      <div className="flex flex-col gap-5 lg:flex-row lg:items-start">
        <aside className="space-y-3 lg:sticky lg:top-20 lg:w-64 lg:shrink-0">
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="搜功能：回程、解锁、卡片…" className="h-9 pr-8 pl-8 text-sm" aria-label="搜索使用指南" />
            {query && <button type="button" onClick={() => setQuery("")} className="absolute top-1/2 right-2 -translate-y-1/2 rounded p-0.5 text-muted-foreground hover:text-foreground" aria-label="清空搜索"><X className="size-3.5" /></button>}
          </div>
          <Cluster align="stretch" gap={1.5}>
            {HOT_TERMS.map((kw) => (
              <button key={kw} type="button" onClick={() => setQuery(query === kw ? "" : kw)}
                className={`rounded-full border px-2 py-0.5 text-[11px] transition-colors ${query === kw ? "border-primary bg-primary/10 font-medium text-primary" : "bg-background text-muted-foreground hover:bg-muted hover:text-foreground"}`}>{kw}</button>
            ))}
          </Cluster>
          <Card className="gap-0 py-3">
            <Stack className="px-2.5">
              {!filtered.length ? (
                <Stack space={2} className="px-2 py-4 text-center text-xs text-muted-foreground"><p>未找到包含「{query}」的章节</p><Button variant="ghost" size="sm" className="h-7 text-xs" onClick={() => setQuery("")}>重置搜索</Button></Stack>
              ) : GUIDE_GROUPS.map((group) => {
                const items = filtered.filter((s) => s.group === group)
                if (!items.length) return null
                return (
                  <Stack key={group} space={1}>
                    <div className="px-2 text-[11px] font-semibold tracking-wider text-muted-foreground uppercase">{group}</div>
                    <Stack space={0.5}>
                      {items.map((sec) => {
                        const cur = sec.id === section.id
                        return (
                          <button key={sec.id} type="button" onClick={() => openSec(sec.id)}
                            className={`flex w-full items-center justify-between gap-2 rounded-md border-l-2 px-2.5 py-1.5 text-left text-xs transition-colors ${cur ? "border-primary bg-primary/8 font-medium text-foreground" : "border-transparent text-muted-foreground hover:bg-muted hover:text-foreground"}`}>
                            <span className="truncate">{sec.shortTitle}</span>{cur && <ChevronRight className="size-3.5 shrink-0 text-primary" />}
                          </button>
                        )
                      })}
                    </Stack>
                  </Stack>
                )
              })}
            </Stack>
          </Card>
        </aside>

        <Stack className="min-w-0 flex-1">
          <Card className="gap-0 py-0">
            <Stack space={3} className="border-b px-6 py-5">
              <Cluster>
                <Badge variant="outline" className="font-normal">{section.group}</Badge>
                {section.entryBreadcrumbs?.map((crumb) => <span key={crumb} className="inline-flex items-center gap-1 rounded-md bg-muted px-2 py-0.5 text-[11px] text-muted-foreground"><Compass className="size-3 text-primary" />{crumb}</span>)}
              </Cluster>
              <Stack space={1}><h2 className="text-lg font-semibold leading-tight tracking-tight">{section.title}</h2><p className="text-sm leading-relaxed text-muted-foreground">{section.summary}</p></Stack>
              {section.primaryActions && section.primaryActions.length > 0 && (
                <Cluster align="stretch" className="pt-1">
                  {section.primaryActions.filter((a) => !a.adminOnly || isAdmin).map((a) => <Button key={a.path} size="sm" className="h-8 gap-1.5" onClick={() => runAction(a)}>{a.label}<ArrowRight className="size-3.5" /></Button>)}
                </Cluster>
              )}
            </Stack>
            <Stack className="px-6 py-5">{section.blocks.map(renderBlock)}</Stack>
          </Card>

          <Columns gap={3}>
            {prevSec ? (
              <button type="button" onClick={() => openSec(prevSec.id)} className="flex items-center gap-3 rounded-lg border bg-card px-4 py-3 text-left transition-colors hover:bg-muted/50">
                <ArrowLeft className="size-4 shrink-0 text-muted-foreground" />
                <div className="min-w-0"><div className="text-[11px] text-muted-foreground">上一章</div><div className="truncate text-sm font-medium">{prevSec.shortTitle}</div></div>
              </button>
            ) : <div />}
            {nextSec && (
              <button type="button" onClick={() => openSec(nextSec.id)} className="flex items-center justify-end gap-3 rounded-lg border bg-card px-4 py-3 text-right transition-colors hover:bg-muted/50">
                <div className="min-w-0"><div className="text-[11px] text-muted-foreground">下一章</div><div className="truncate text-sm font-medium">{nextSec.shortTitle}</div></div>
                <ArrowRight className="size-4 shrink-0 text-muted-foreground" />
              </button>
            )}
          </Columns>
        </Stack>
      </div>
    </Stack>
  )
}
