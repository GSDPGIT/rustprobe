import { useCallback, useEffect, useRef, useState } from "react"
import { Download, Palette, RefreshCw, SlidersHorizontal, Trash2, Upload } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, Help } from "@/components/FieldKit"
import {
  Badge,
  Button,
  Card,
  Columns,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Input,
  Modal,
  Row,
  Stack,
} from "@/components/ui"
import { api, configFields, upload } from "@/lib/controlClient"
import { type ThemeItem, ThemeSettingsDialog } from "@/pages/themes/ThemeSettingsDialog"

export function Themes() {
  const [items, setItems] = useState<ThemeItem[] | null>(null)
  const [job, setJob] = useState("")
  const [removing, setRemoving] = useState<ThemeItem | null>(null)
  const [zoomed, setZoomed] = useState<ThemeItem | null>(null)
  const [editing, setEditing] = useState<{ theme: ThemeItem; saved: Record<string, unknown> } | null>(null)
  const [repoUrl, setRepoUrl] = useState("")
  const archiveInput = useRef<HTMLInputElement>(null)

  const loadList = useCallback(() => {
    api<{ themes: ThemeItem[] }>("/themes").then((r) => setItems(r.themes)).catch((e: Error) => { toast.error(e.message); setItems((cur) => cur ?? []) })
  }, [])
  useEffect(() => { loadList() }, [loadList])

  const withJob = async (tag: string, fn: () => Promise<void>) => {
    setJob(tag)
    try { await fn() } catch (e) { toast.error((e as Error).message) } finally { setJob("") }
  }

  const pickTheme = async (short: string) => {
    try {
      await api("/settings", { method: "PUT", body: JSON.stringify({ theme: short }) })
      setItems((cur) => cur?.map((it) => ({ ...it, selected: it.short === short })) ?? cur)
      toast.success("主题已切换")
    } catch (e) { toast.error((e as Error).message) }
  }

  const installFrom = (tag: "upload" | "github", task: () => Promise<{ theme: ThemeItem }>) =>
    void withJob(tag, async () => {
      const { theme } = await task()
      toast.success(`已安装 ${theme.name} ${theme.version}`)
      if (tag === "github") setRepoUrl("")
      loadList()
    })

  const checkUpgrade = (it: ThemeItem) =>
    void withJob(`update:${it.short}`, async () => {
      const r = await api<{ updated: boolean; version: string }>(`/themes/${it.short}/update`, { method: "POST" })
      toast.success(r.updated ? `${it.name} 已更新到 ${r.version}` : `${it.name} 已是最新版本 ${r.version}`)
      if (r.updated) loadList()
    })

  const loadSettings = async (it: ThemeItem) => {
    try { setEditing({ theme: it, saved: await api<Record<string, unknown>>(`/themes/${it.short}/config`) }) } catch (e) { toast.error((e as Error).message) }
  }

  const deleteTheme = (it: ThemeItem) =>
    void withJob("delete", async () => {
      try { await api(`/themes/${it.short}`, { method: "DELETE" }); toast.success(`已删除 ${it.name}`); loadList() } finally { setRemoving(null) }
    })

  if (!items) return null

  return (
    <Stack>
      <Card variant="panel">
        <div>
          <Row gap={1.5}>
            <h3 className="text-sm font-medium">安装主题</h3>
            <Help width="max-w-64 min-[480px]:max-w-112">
              <p>填主题的 GitHub 仓库地址，例如 <span className="whitespace-nowrap">https://github.com/GSDPGIT/rustprobe</span> 或第三方主题仓库。</p>
              <p>仓库首页、Releases 页的地址都可以，总是安装最新的 release。</p>
              <p>也可以上传 release 里的 theme.tar.gz，不要选 Source code。</p>
              <p>两种方式都是同名主题整体替换。</p>
              <p>主题的 url 指向 GitHub 仓库时，卡片上的 <RefreshCw className="inline size-3" /> 检查更新，版本没变就不下载。</p>
            </Help>
            <Button size="sm" variant="ghost" className="-my-1 -mr-2.5 ml-auto h-7" asChild>
              <a href="https://rustprobe.com/themes" target="_blank" rel="noreferrer"><Palette /> 浏览主题</a>
            </Button>
          </Row>
          <p className="mt-1 text-xs text-muted-foreground">主题代码在访客浏览器中执行，请只安装可信来源。</p>
        </div>
        <form className="flex flex-wrap gap-2" onSubmit={(e) => { e.preventDefault(); installFrom("github", () => api("/theme-install", { method: "POST", body: JSON.stringify({ url: repoUrl.trim() }) })) }}>
          <Input value={repoUrl} onChange={(e) => setRepoUrl(e.target.value)} disabled={Boolean(job)} inputMode="url" autoCapitalize="off" autoCorrect="off" spellCheck={false} placeholder="主题 GitHub 仓库地址" aria-label="主题 GitHub 仓库地址" className="h-8 flex-1 basis-60" />
          <Button size="sm" type="submit" disabled={Boolean(job) || !repoUrl.trim()}><Download /> {job === "github" ? "安装中…" : "从 GitHub 安装"}</Button>
          <Button size="sm" type="button" variant="outline" disabled={Boolean(job)} onClick={() => archiveInput.current?.click()}><Upload /> {job === "upload" ? "安装中…" : "上传主题包"}</Button>
          <input ref={archiveInput} type="file" accept=".gz,.tgz,application/gzip" className="hidden" onChange={(e) => { const f = e.target.files?.[0]; e.target.value = ""; if (f) installFrom("upload", () => upload<{ theme: ThemeItem }>("/themes", f)) }} />
        </form>
      </Card>

      <Columns gap={3} className="items-start">
        {items.map((it) => {
          const httpSrc = it.url && /^https?:\/\//i.test(it.url.trim())
          return (
            <Card key={it.short} className="gap-4 p-5 wrap-anywhere">
              {it.preview && (
                <button type="button" title="查看完整预览图" className="cursor-zoom-in" onClick={() => setZoomed(it)}>
                  <img src={`/api/themes/${it.short}/preview`} alt={`${it.name} 预览图`} className="aspect-video w-full rounded-md border object-cover object-top" />
                </button>
              )}
              <Row align="start" gap={3}>
                <div className="min-w-0 flex-1">
                  <Row align="baseline">
                    <h3 className="font-medium">{it.name}</h3>
                    {it.selected && <Badge>当前</Badge>}
                    {it.builtin && <Badge variant="secondary" className="font-normal">内置</Badge>}
                  </Row>
                  <p className="mt-1 text-sm text-muted-foreground">{it.description}</p>
                </div>
                <Row gap={1} className="shrink-0">
                  <Button size="sm" variant={it.selected ? "secondary" : "default"} disabled={it.selected} onClick={() => void pickTheme(it.short)}>{it.selected ? "使用中" : "使用"}</Button>
                  {configFields(it.config).length > 0 && <Button size="icon" variant="ghost" title="主题设置" aria-label="主题设置" onClick={() => void loadSettings(it)}><SlidersHorizontal /></Button>}
                  {!it.builtin && it.url.startsWith("https://github.com/") && (
                    <Button size="icon" variant="ghost" title="从 GitHub 更新" aria-label="从 GitHub 更新" disabled={Boolean(job)} onClick={() => checkUpgrade(it)}>
                      <RefreshCw className={job === `update:${it.short}` ? "animate-spin" : ""} />
                    </Button>
                  )}
                  {!it.builtin && <Button size="icon" variant="ghost" title="删除主题" aria-label="删除主题" disabled={Boolean(job)} onClick={() => setRemoving(it)}><Trash2 /></Button>}
                </Row>
              </Row>
              <p className="tnum text-xs text-muted-foreground">
                {it.author} · {it.version}
                {httpSrc && <>{" · "}<a className="hover:underline" href={it.url.trim()} target="_blank" rel="noreferrer">源码</a></>}
              </p>
            </Card>
          )
        })}
      </Columns>

      {zoomed && (
        <Modal onClose={() => setZoomed(null)} className="sm:max-w-4xl">
          <DialogHeader><DialogTitle>{zoomed.name} 预览图</DialogTitle><DialogDescription>{zoomed.author} · {zoomed.version}</DialogDescription></DialogHeader>
          <img src={`/api/themes/${zoomed.short}/preview`} alt={`${zoomed.name} 预览图`} className="max-h-[80vh] w-full rounded-md border object-contain" />
        </Modal>
      )}
      {editing && <ThemeSettingsDialog theme={editing.theme} saved={editing.saved} onClose={() => setEditing(null)} />}
      {removing && (
        <ConfirmDialog
          title={`删除 ${removing.name}？`}
          description={removing.short === "default" ? "装上的这份会从磁盘上删掉，公开页回到 hub 内置的那份默认主题。" : removing.selected ? "这是当前使用的主题，删除后公开页会回到内置的默认主题。" : "主题目录会从磁盘上删掉，重新上传主题包可以装回来。"}
          confirmLabel="删除" busy={Boolean(job)} onClose={() => setRemoving(null)} onConfirm={() => deleteTheme(removing)}
        />
      )}
    </Stack>
  )
}
