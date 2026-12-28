import { savedNotice, useCollection, useDialogSave, useRowEditor, useState } from "@/lib/editor"
import { Badge, Button, Card, Columns, Flow, Stack, panelCard, stack } from "@/components/ui"
import { CheckCircle2, ExternalLink, Globe, Megaphone, Plus, Rss } from "lucide-react"
import { ConfirmDialog, copy, Segments } from "@/components/FieldKit"
import { incidents as incidentApi, saveIncident, statusPages, type IncidentItem, type StatusPageItem, useStaticNodes } from "@/lib/controlClient"
import { formatTs, StatusTag, RowActions } from "@/pages/shared/PagePrimitives"
import { extractPageNodeIds, IncidentModal, SEVERITY_INFO, STATUS_INFO, StatusPageModal, StatusSubscribersFold } from "@/pages/status/StatusDialogs"

export default function StatusPages({ site }: { site: string }) {
  const { nodes } = useStaticNodes()
  const [tab, setTab] = useState<"pages" | "incidents">("pages")
  const { rows: pages, error: pageError, refresh: reloadPages } = useCollection(statusPages.list, true)
  const { rows: incidents, error: incidentError, refresh: reloadIncidents } = useCollection(incidentApi.list, true)
  const failed = pageError || (tab === "incidents" && incidentError)
  const loading = pages === null || (tab === "incidents" && incidents === null)
  const refresh = () => { void reloadPages(); void reloadIncidents() }
  const [pageDraft, setPageDraft] = useRowEditor<StatusPageItem>(refresh), [pageToDelete, setPageToDelete] = useState<StatusPageItem | null>(null)
  const [incidentDraft, setIncidentDraft] = useRowEditor<IncidentItem>(refresh), [incidentToDelete, setIncidentToDelete] = useState<IncidentItem | null>(null)
  const [busy, save] = useDialogSave()

  const runAction = (fn: () => Promise<void>, okMsg: string) => save(async () => {
    await fn()
    savedNotice(okMsg, refresh)
  })

  const origin = site.replace(/\/$/, ""), ongoingCount = (incidents ?? []).filter((i) => i.status !== "resolved" && !i.page_slug.startsWith("archived:")).length
  return stack({},
    <Flow wrap split>
      <Segments label="状态页与公告切换" value={tab} onPick={setTab} options={[
        { key: "pages", label: <>分身状态页 {pages && !pageError && <span className="tnum ml-0.5 text-xs opacity-70">{pages.length}</span>}</> },
        { key: "incidents", label: <>故障与维护时间轴 {!incidentError && ongoingCount > 0 && <span className="tnum ml-1 rounded-full bg-near/20 px-1.5 py-0 text-[11px] text-near">{ongoingCount} 进行中</span>}</> },
      ]} />
      {tab === "pages" ? <Button disabled={!!failed || loading} onClick={() => setPageDraft({})}><Plus /> 新建分身状态页</Button>
        : <Button disabled={!!failed || loading} onClick={() => setIncidentDraft({})}><Megaphone /> 发布故障 / 维护公告</Button>}
    </Flow>,
    failed ? <Flow wrap split>
      <span role="alert">{pageError ? "状态页读取失败，暂时无法核对展示范围。" : "公告列表读取失败。"}请重新读取后再操作。</span>
      <Button size="xs" variant="outline" onClick={refresh}>重新读取</Button>
    </Flow> : loading && <span role="status">正在读取{tab === "pages" ? "状态页" : "状态页和公告"}…</span>,
    tab === "pages" && (
      <Columns gap={3}>
        {(pages ?? []).map((item) => {
          const feedUrl = `${origin}/api/status-pages/${item.slug}/rss.xml`
          return panelCard({ key: item.id, className: "justify-between gap-4 p-5" },
            <Stack space={2}>
              <Flow split align="start">
                <Stack space={1} className="min-w-0">
                  <Flow wrap><Globe className="size-4 shrink-0 text-muted-foreground" /><h3 className="truncate font-medium">{item.title}</h3></Flow>
                  <Flow wrap>
                    <code className="block truncate font-mono text-xs text-muted-foreground">/s/{item.slug}</code>
                    {item.custom_domain && <Badge variant="outline" className="font-mono text-[10px] font-normal">CNAME: {item.custom_domain}</Badge>}
                  </Flow>
                </Stack>
                <Badge variant={item.show_hardware ? "outline" : "secondary"} className="shrink-0 font-normal">{item.show_hardware ? "含硬件详情" : "纯客户脱敏视图"}</Badge>
              </Flow>
              {item.subtitle && <p className="text-xs leading-relaxed text-muted-foreground">{item.subtitle}</p>}
              <Flow wrap className="tnum pt-1 text-xs text-muted-foreground">
                <span>绑定 {extractPageNodeIds(item).length} 台节点</span><span>·</span><span>{item.show_matrix ? "显示延迟矩阵" : "隐藏延迟矩阵"}</span>
              </Flow>
            </Stack>,
            <Flow wrap split className="border-t pt-3">
              <Flow gap={1.5}>
                <Button size="xs" variant="outline" asChild><a href={`/s/${item.slug}`} target="_blank" rel="noreferrer"><ExternalLink className="size-3" /> 打开状态页</a></Button>
                <Button size="xs" variant="ghost" title={feedUrl} onClick={() => copy(feedUrl, `已复制 /s/${item.slug} 的 RSS 订阅链接`)}><Rss className="size-3" /> 复制 RSS</Button>
              </Flow>
              <Flow gap={1}>
                {!pageError && <RowActions edit={["编辑状态页", () => setPageDraft(item)]} remove={["删除状态页", () => setPageToDelete(item)]} />}
              </Flow>
            </Flow>,
          )
        })}
        {!pageError && pages && !pages.length && <Card className="col-span-full border-dashed py-12 text-center text-sm text-muted-foreground">还没有创建分身状态页。点击右上角「新建分身状态页」可生成 <code>/s/&lt;slug&gt;</code> 专属客户脱敏面板与 RSS 源。</Card>}
      </Columns>
    ),
    tab === "incidents" && (
      <Stack space={3}>
        {(incidents ?? []).map((item) => {
          const archived = item.page_slug.startsWith("archived:")
          const owner = pages?.find(page => page.slug === item.page_slug)
          const sev = SEVERITY_INFO[item.severity] ?? SEVERITY_INFO.info
          const st = STATUS_INFO[item.status] ?? ((item.status as string) === "maintenance" ? STATUS_INFO.scheduled : STATUS_INFO.investigating)
          return panelCard({ key: item.id, className: "gap-3 p-5" },
            <Flow wrap split align="start" gap={3}>
              <Stack space={1} className="min-w-0 flex-1">
                <Flow wrap>
                  <StatusTag tone={st.tone}>{st.label}</StatusTag><StatusTag tone={sev.tone}>{sev.label}</StatusTag>
                  <Badge variant="secondary" className="font-mono font-normal">{archived ? `已归档 · 原 /s/${item.page_slug.slice(9)}` : item.page_slug ? `/s/${item.page_slug}` : "全局所有状态页"}</Badge>
                  <h3 className="font-medium">{item.title}</h3>
                </Flow>
                <div className="tnum text-xs text-muted-foreground">发布于 {formatTs(item.created_at)}{item.updated_at && item.updated_at !== item.created_at ? ` · 更新于 ${formatTs(item.updated_at)}` : ""}</div>
              </Stack>
              <Flow fixed gap={1}>
                {!failed && !loading && !archived && item.status !== "resolved" && (
                  <Button size="xs" variant="outline" disabled={busy || (!!item.page_slug && !owner)} onClick={() => void runAction(() => saveIncident(item, { ...item, page_id: owner?.id, status: "resolved" }), `已将「${item.title}」标记为已恢复`)}>
                    <CheckCircle2 className="size-3.5 text-emerald-600 dark:text-emerald-400" /> 标记已恢复
                  </Button>
                )}
                {!failed && !loading && <RowActions edit={["编辑时间轴", () => setIncidentDraft(item)]} remove={["删除公告", () => setIncidentToDelete(item)]} />}
              </Flow>
            </Flow>,
            item.body && <pre className="rounded-lg border bg-muted/25 px-3.5 py-2.5 font-sans text-xs leading-relaxed whitespace-pre-wrap text-foreground/90">{item.body}</pre>,
          )
        })}
        {!failed && !loading && incidents && !incidents.length && <Card className="border-dashed py-12 text-center text-sm text-muted-foreground">暂无故障或计划维护公告记录。发生上游割接或故障时可在此发布实时进展时间轴。</Card>}
      </Stack>
    ),
    <StatusSubscribersFold />,
    pageDraft && <StatusPageModal {...pageDraft} nodes={nodes} />,
    pageToDelete && <ConfirmDialog title={`删除分身状态页「${pageToDelete.title}」？`} description={`公开路径 /s/${pageToDelete.slug} 与订阅将失效。该页专属公告会归档，重新使用同一路径也不会自动公开。节点不受影响。`} confirmLabel="删除状态页" busy={busy} onClose={() => setPageToDelete(null)} onConfirm={() => void runAction(async () => { await statusPages.remove(pageToDelete); setPageToDelete(null) }, `已删除状态页 /s/${pageToDelete.slug}`)} />,
    incidentDraft && <IncidentModal {...incidentDraft} pages={pages ?? []} />,
    incidentToDelete && <ConfirmDialog title={`删除公告「${incidentToDelete.title}」？`} description="该条故障/维护时间轴记录将从状态页与 RSS 中永久移除。" confirmLabel="确认删除" busy={busy} onClose={() => setIncidentToDelete(null)} onConfirm={() => void runAction(async () => { await incidentApi.remove(incidentToDelete); setIncidentToDelete(null) }, "已删除公告记录")} />,
  )
}
