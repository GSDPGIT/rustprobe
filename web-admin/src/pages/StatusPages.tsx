import { useCallback, useEffect, useState } from "react"
import { CheckCircle2, ExternalLink, Globe, Megaphone, Pencil, Plus, Rss, Trash2 } from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog, copy, Segments } from "@/components/FieldKit"
import {
  Badge,
  Button,
  Card,
  Cluster,
  Columns,
  Row,
  Split,
  Stack,
  Toolbar,
} from "@/components/ui"
import { incidents as incidentApi, saveIncident, statusPages, type IncidentItem, type StatusPageItem, useStaticNodes } from "@/lib/controlClient"
import { useDialogSave } from "@/lib/useDialogSave"
import { formatTs, StatusTag } from "@/pages/shared/PagePrimitives"
import { extractPageNodeIds, IncidentModal, SEVERITY_INFO, STATUS_INFO, StatusPageModal, StatusSubscribersFold } from "@/pages/status/StatusDialogs"

const INIT_PAGE: Partial<StatusPageItem> = { slug: "", title: "", subtitle: "", logo_url: "", node_ids: [], show_hardware: false, show_matrix: true }
const INIT_INCIDENT: Partial<IncidentItem> = { page_slug: "", title: "", severity: "warning", status: "investigating", body: "" }

export function StatusPages({ site }: { site: string }) {
  const { nodes } = useStaticNodes()
  const [tab, setTab] = useState<"pages" | "incidents">("pages")
  const [pages, setPages] = useState<StatusPageItem[] | null>(null), [incidents, setIncidents] = useState<IncidentItem[] | null>(null)
  const [pageDraft, setPageDraft] = useState<Partial<StatusPageItem> | null>(null), [pageToDelete, setPageToDelete] = useState<StatusPageItem | null>(null)
  const [incidentDraft, setIncidentDraft] = useState<Partial<IncidentItem> | null>(null), [incidentToDelete, setIncidentToDelete] = useState<IncidentItem | null>(null)
  const [busy, save] = useDialogSave()

  const refresh = useCallback(() => {
    statusPages.list().then(setPages)
      .catch((e: Error) => { toast.error(e.message); setPages((p) => p ?? []) })
    incidentApi.list().then(setIncidents)
      .catch((e: Error) => { toast.error(e.message); setIncidents((p) => p ?? []) })
  }, [])
  useEffect(() => { refresh() }, [refresh])

  const runAction = (fn: () => Promise<void>, okMsg: string) => save(async () => {
    await fn()
    toast.success(okMsg)
    refresh()
  })

  const origin = site.replace(/\/$/, ""), ongoingCount = (incidents ?? []).filter((i) => i.status !== "resolved").length
  return (
    <Stack>
      <Toolbar>
        <Segments label="状态页与公告切换" value={tab} onPick={setTab} options={[
          { key: "pages", label: <>分身状态页 {pages && <span className="tnum ml-0.5 text-xs opacity-70">{pages.length}</span>}</> },
          { key: "incidents", label: <>故障与维护时间轴 {ongoingCount > 0 && <span className="tnum ml-1 rounded-full bg-near/20 px-1.5 py-0 text-[11px] text-near">{ongoingCount} 进行中</span>}</> },
        ]} />
        {tab === "pages" ? <Button onClick={() => setPageDraft(INIT_PAGE)}><Plus /> 新建分身状态页</Button>
          : <Button onClick={() => setIncidentDraft(INIT_INCIDENT)}><Megaphone /> 发布故障 / 维护公告</Button>}
      </Toolbar>

      {tab === "pages" && (
        <Columns gap={3}>
          {(pages ?? []).map((item) => {
            const feedUrl = `${origin}/api/status-pages/${item.slug}/rss.xml`
            return (
              <Card key={item.id} className="justify-between gap-4 p-5">
                <Stack space={2}>
                  <Split align="start">
                    <Stack space={1} className="min-w-0">
                      <Cluster><Globe className="size-4 shrink-0 text-muted-foreground" /><h3 className="truncate font-medium">{item.title}</h3></Cluster>
                      <Cluster>
                        <code className="block truncate font-mono text-xs text-muted-foreground">/s/{item.slug}</code>
                        {item.custom_domain && <Badge variant="outline" className="font-mono text-[10px] font-normal">CNAME: {item.custom_domain}</Badge>}
                      </Cluster>
                    </Stack>
                    <Badge variant={item.show_hardware ? "outline" : "secondary"} className="shrink-0 font-normal">{item.show_hardware ? "含硬件详情" : "纯客户脱敏视图"}</Badge>
                  </Split>
                  {item.subtitle && <p className="text-xs leading-relaxed text-muted-foreground">{item.subtitle}</p>}
                  <Cluster className="tnum pt-1 text-xs text-muted-foreground">
                    <span>绑定 {extractPageNodeIds(item).length} 台节点</span><span>·</span><span>{item.show_matrix ? "显示延迟矩阵" : "隐藏延迟矩阵"}</span>
                  </Cluster>
                </Stack>
                <Toolbar className="border-t pt-3">
                  <Row gap={1.5}>
                    <Button size="xs" variant="outline" asChild><a href={`/s/${item.slug}`} target="_blank" rel="noreferrer"><ExternalLink className="size-3" /> 打开状态页</a></Button>
                    <Button size="xs" variant="ghost" title={feedUrl} onClick={() => copy(feedUrl, `已复制 /s/${item.slug} 的 RSS 订阅链接`)}><Rss className="size-3" /> 复制 RSS</Button>
                  </Row>
                  <Row gap={1}>
                    <Button size="icon" variant="ghost" title="编辑状态页" onClick={() => setPageDraft(item)}><Pencil className="size-3.5" /></Button>
                    <Button size="icon" variant="ghost" title="删除状态页" onClick={() => setPageToDelete(item)}><Trash2 className="size-3.5 text-destructive" /></Button>
                  </Row>
                </Toolbar>
              </Card>
            )
          })}
          {pages && !pages.length && <Card className="col-span-full border-dashed py-12 text-center text-sm text-muted-foreground">还没有创建分身状态页。点击右上角「新建分身状态页」可生成 <code>/s/&lt;slug&gt;</code> 专属客户脱敏面板与 RSS 源。</Card>}
        </Columns>
      )}

      {tab === "incidents" && (
        <Stack space={3}>
          {(incidents ?? []).map((item) => {
            const sev = SEVERITY_INFO[item.severity] ?? SEVERITY_INFO.info
            const st = STATUS_INFO[item.status] ?? ((item.status as string) === "maintenance" ? STATUS_INFO.scheduled : STATUS_INFO.investigating)
            return (
              <Card key={item.id} className="gap-3 p-5">
                <Toolbar align="start" gap={3}>
                  <Stack space={1} className="min-w-0 flex-1">
                    <Cluster>
                      <StatusTag tone={st.tone}>{st.label}</StatusTag><StatusTag tone={sev.tone}>{sev.label}</StatusTag>
                      <Badge variant="secondary" className="font-mono font-normal">{item.page_slug ? `/s/${item.page_slug}` : "全局所有状态页"}</Badge>
                      <h3 className="font-medium">{item.title}</h3>
                    </Cluster>
                    <div className="tnum text-xs text-muted-foreground">发布于 {formatTs(item.created_at)}{item.updated_at && item.updated_at !== item.created_at ? ` · 更新于 ${formatTs(item.updated_at)}` : ""}</div>
                  </Stack>
                  <Row gap={1} className="shrink-0">
                    {item.status !== "resolved" && (
                      <Button size="xs" variant="outline" disabled={busy} onClick={() => void runAction(() => saveIncident(item, { ...item, status: "resolved" }), `已将「${item.title}」标记为已恢复`)}>
                        <CheckCircle2 className="size-3.5 text-emerald-600 dark:text-emerald-400" /> 标记已恢复
                      </Button>
                    )}
                    <Button size="icon" variant="ghost" title="编辑时间轴" onClick={() => setIncidentDraft(item)}><Pencil className="size-3.5" /></Button>
                    <Button size="icon" variant="ghost" title="删除公告" onClick={() => setIncidentToDelete(item)}><Trash2 className="size-3.5 text-destructive" /></Button>
                  </Row>
                </Toolbar>
                {item.body && <pre className="rounded-lg border bg-muted/25 px-3.5 py-2.5 font-sans text-xs leading-relaxed whitespace-pre-wrap text-foreground/90">{item.body}</pre>}
              </Card>
            )
          })}
          {incidents && !incidents.length && <Card className="border-dashed py-12 text-center text-sm text-muted-foreground">暂无故障或计划维护公告记录。发生上游割接或故障时可在此发布实时进展时间轴。</Card>}
        </Stack>
      )}

      <StatusSubscribersFold />
      {pageDraft && <StatusPageModal initial={pageDraft} nodes={nodes} onClose={() => setPageDraft(null)} onSaved={refresh} />}
      {pageToDelete && <ConfirmDialog title={`删除分身状态页「${pageToDelete.title}」？`} description={`删除后公开路径 /s/${pageToDelete.slug} 与对应的 RSS 订阅源将立即失效（不影响节点本身）。`} confirmLabel="删除状态页" busy={busy} onClose={() => setPageToDelete(null)} onConfirm={() => void runAction(async () => { await statusPages.remove(pageToDelete.id); setPageToDelete(null) }, `已删除状态页 /s/${pageToDelete.slug}`)} />}
      {incidentDraft && <IncidentModal initial={incidentDraft} pages={pages ?? []} onClose={() => setIncidentDraft(null)} onSaved={refresh} />}
      {incidentToDelete && <ConfirmDialog title={`删除公告「${incidentToDelete.title}」？`} description="该条故障/维护时间轴记录将从状态页与 RSS 中永久移除。" confirmLabel="确认删除" busy={busy} onClose={() => setIncidentToDelete(null)} onConfirm={() => void runAction(async () => { await incidentApi.remove(incidentToDelete.id); setIncidentToDelete(null) }, "已删除公告记录")} />}
    </Stack>
  )
}
