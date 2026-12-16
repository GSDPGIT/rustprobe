import { Flow, Stack } from "@/components/ui/layout"
import { Choice, SelectItem } from "@/components/ui/ChoiceMenu"
import { ActionMenu } from "@/components/ui/AnchorPanel"
import { Badge, Button, Input } from "@/components/ui"
import { memo, useId, useMemo, useState, type ReactNode } from "react"
import { Search } from "lucide-react"
import { itemDivider, PickList, PickEntry, PickerField } from "@/components/CompletionField"
import { CountryBadge, CountryFlag, matchIso, regionName } from "@/components/RegionFlag"
import { groupsOf, inGroup, selectionState, type Node, type PingTask } from "@/lib/fleetClient"

function useSearchText() {
  const [value, onChange] = useState("")
  return { query: value, setQuery: onChange, needle: value.trim().toLowerCase() }
}

export function useNodeScope(nodes: Node[], order = nodes) {
  const { query, setQuery, needle } = useSearchText()
  const [requested, setGroup] = useState("all")
  const groups = useMemo(() => groupsOf(nodes), [nodes])
  const valid = requested === "all" || (requested === "none" ? groups.length > 0 : groups.includes(requested.slice(1)))
  const group = valid ? requested : "all"
  if (!valid) setGroup(group)

  const visible = useMemo(() => {
    const rows = inGroup(order, group)
    if (!needle) return rows
    return rows.filter((n) =>
      [n.name, n.ip, n.ipv4, n.ipv6, n.ipv4_pin, n.ipv6_pin, n.country, n.group]
        .some((v) => v?.toLowerCase().includes(needle)),
    )
  }, [order, group, needle])
  return { query, setQuery, groups, group, setGroup, visible }
}

export function ScopeFields({ scope, className, beforeChange }: {
  scope: ReturnType<typeof useNodeScope>
  className: string
  beforeChange?: () => void
}) {
  const { query, setQuery, group, groups, setGroup } = scope
  const apply = (change: (next: string) => void) => (value: string) => {
    beforeChange?.()
    change(value)
  }
  const options = groups.length
    ? [["all", "全部分组"], ...groups.map(g => [`=${g}`, g]), ["none", "未分组"]]
    : []
  return (
    <>
      <SearchBox className={className} value={query} onChange={apply(setQuery)} label="搜索节点" placeholder="名称/地址/地区/分组" />
      {options.length > 0 && (
        <Choice label="按分组筛选" triggerClass="w-32" value={group} onValueChange={apply(setGroup)}>
          {options.map(([key, label]) => <SelectItem key={key} value={key}>{label}</SelectItem>)}
        </Choice>
      )}
    </>
  )
}

type SearchProps = {
  value: string; onChange: (value: string) => void
  placeholder: string; label?: string; className?: string; compact?: boolean; clear?: ReactNode
}

export const SearchBox = ({ value, onChange, className, placeholder, label, compact, clear }: SearchProps) => (
  <div className={className ? `relative ${className}` : "relative"}>
    <Search className={`pointer-events-none absolute top-1/2 ${compact ? "left-2 size-3.5" : "left-2.5 size-4"} -translate-y-1/2 text-muted-foreground`} />
    <Input className={compact ? "h-7 pl-7 text-xs" : clear ? "h-9 pr-8 pl-8 text-sm" : "pl-8"} {...{ placeholder, value }} aria-label={label}
      onChange={e => onChange(e.target.value)} onKeyDown={compact || clear ? undefined : e => e.key === "Enter" && e.preventDefault()} />
    {value && clear && <button type="button" onClick={() => onChange("")} className="absolute top-1/2 right-2 -translate-y-1/2 rounded p-0.5 text-muted-foreground hover:text-foreground" aria-label="清空搜索">{clear}</button>}
  </div>
)

type Selection<T> = {
  chosen: ReadonlySet<number>
  onPick: (items: T[], checked: boolean) => void
  disabled?: boolean
}

type MatrixLayout<T> = {
  columns: string
  caption: (row: T) => string
  render: (row: T) => ReactNode
  missing: string
  unmatched: string
}

function CheckBoxMatrix<T extends { id: number }>({ layout, rows, filtered, toolbar, chosen, disabled, onPick }:
  Selection<T> & { layout: MatrixLayout<T>; rows: T[]; filtered: T[]; toolbar: ReactNode }) {
  const [minH, setMinH] = useState(0)
  const selection = selectionState(filtered, chosen)
  const select = (on: boolean, label: string) => (
    <Button type="button" size="sm" variant="ghost" className="px-2.5"
      disabled={disabled || !filtered.length || selection === (on ? "all" : "none")}
      onClick={() => onPick(filtered, on)}>{label}</Button>
  )
  return (
    <div className="rounded-lg border">
      <Flow wrap gap={1} className="border-b p-2">
        {toolbar}
        {select(true, "全选")}
        {select(false, "全不选")}
      </Flow>
      <div ref={(el) => { if (el && !minH) setMinH(el.offsetHeight) }} style={{ minHeight: minH ? `min(${minH}px, 16rem, 40dvh)` : undefined }} className={`grid max-h-[min(16rem,40dvh)] content-start gap-0.5 overflow-y-auto p-1.5 [scrollbar-gutter:stable] ${layout.columns}`}>
        {filtered.map((it) => (
          <label key={it.id} title={layout.caption(it)} className="flex min-w-0 cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-muted">
            <input type="checkbox" checked={chosen.has(it.id)} disabled={disabled} onChange={(e) => onPick([it], e.target.checked)} className="shrink-0 accent-primary" />
            {layout.render(it)}
          </label>
        ))}
        {!filtered.length && <p className="col-span-full p-2 text-xs text-muted-foreground">{rows.length ? layout.unmatched : layout.missing}</p>}
      </div>
    </div>
  )
}

const nodeLayout: MatrixLayout<Node> = {
  columns: "grid-cols-1 min-[480px]:grid-cols-2 sm:grid-cols-3",
  caption: n => n.group ? `${n.name} · ${n.group}` : n.name,
  missing: "先添加节点",
  unmatched: "没有匹配的节点",
  render: ({ name, online, country }) => (
    <>
      <span className={`truncate ${online ? "" : "text-muted-foreground"}`}>{name}</span>
      {country && <span className="ml-auto shrink-0"><CountryBadge code={country} compact /></span>}
    </>
  ),
}

export const NodePicker = memo(function NodePicker({ nodes, ...selection }: Selection<Node> & { nodes: Node[] }) {
  const scope = useNodeScope(nodes)
  const toolbar = <ScopeFields scope={scope} className="min-w-0 flex-1 basis-40" />
  return <CheckBoxMatrix {...selection} layout={nodeLayout} rows={nodes} filtered={scope.visible} toolbar={toolbar} />
})

function IsoMenuList(p: { id?: string; ariaLabel: string; codes: string[]; selected: string; showAuto: boolean; autoOn: boolean; autoCode?: string; autoLabel: string; emptyHint: string; compact?: boolean; onSelect: (code: string) => void }) {
  const textSz = p.compact ? "text-xs" : "text-sm"
  const rowCls = `relative flex cursor-pointer items-center gap-2 rounded-sm py-1.5 pr-7 pl-2 ${textSz} hover:bg-accent`
  return (
    <PickList id={p.id} label={p.ariaLabel} compact={p.compact}>
      {p.showAuto && (
        <>
          <PickEntry small selected={p.autoOn} onClick={() => p.onSelect("")} className={rowCls}>
            {p.autoCode ? <CountryFlag code={p.autoCode} className="h-3 w-[18px] opacity-65" /> : <span className="w-[18px]" />}
            <span className="truncate text-muted-foreground">{p.autoLabel}</span>
          </PickEntry>
          {itemDivider}
        </>
      )}
      {p.codes.map((iso) => (
        <PickEntry small key={iso} selected={p.selected === iso} onClick={() => p.onSelect(iso)} className={rowCls}>
          <CountryFlag code={iso} className="h-3 w-[18px]" />
          <span className="min-w-0 flex-1 truncate">{regionName(iso)}</span>
          <span className={`tnum shrink-0 ${p.compact ? "text-[11px]" : "text-xs"} text-muted-foreground`}>{iso}</span>
        </PickEntry>
      ))}
      {!p.codes.length && <p className="px-2 py-2 text-xs text-muted-foreground">{p.emptyHint}</p>}
    </PickList>
  )
}

export function CountryPicker({ value, auto, onChange }: { value: string; auto?: string; onChange: (value: string) => void }) {
  const boxId = useId()
  const [mode, setMode] = useState<"closed" | "all" | "search" | "paused">("closed")
  const close = () => setMode("closed")
  const upper = value.trim().toUpperCase()
  const flag = upper || (auto ?? "").trim().toUpperCase()
  // Closing with the arrow retains the typed matches for blur completion.
  const filtering = mode === "search" || mode === "paused"
  const needle = filtering ? value.trim().toLowerCase() : ""
  const hits = matchIso(needle)
  const pick = (v: string) => { onChange(v); close() }

  return (
    <PickerField compact shown={mode === "all" || mode === "search"} label="国家或地区"
      open={() => setMode("all")} close={close} collapse={() => setMode(filtering ? "paused" : "closed")}
      leading={flag && <span className={`pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 ${upper ? "" : "opacity-55"}`}><CountryFlag code={flag} className="h-3 w-[18px]" /></span>}
      aria-controls={boxId} value={value} maxLength={12}
      placeholder={`自动：${auto || "无"}`} className={`${flag ? "pl-8" : ""} pr-8 uppercase placeholder:normal-case`}
      onChange={e => {
        const s = e.target.value
        onChange(/^[a-zA-Z]{0,2}$/.test(s) ? s.toUpperCase() : s)
        setMode("search")
      }}
      onClick={() => setMode(filtering ? "search" : "all")}
      onBlur={() => { if (value) onChange(/^[A-Za-z]{2}$/.test(value.trim()) ? upper : hits[0] ?? "") }}
    >
      <IsoMenuList id={boxId} ariaLabel="国家/地区" codes={hits} selected={upper} showAuto={!needle} autoOn={upper === ""} autoCode={auto} autoLabel={`自动识别（${auto || "无"}）`} emptyHint="未找到匹配的地区，可直接输入两字母代码" onSelect={pick} />
    </PickerField>
  )
}

type FlagChoice = { code: string; pinned: boolean; auto?: string; onPick: (nextPin: string) => void }

function QuickFlagPicker({ code, pinned, auto, onPick }: FlagChoice) {
  const title = code
    ? `${regionName(code)}（${pinned ? "手动指定国旗" : "按 IP 自动识别"}）· 点击修改国旗`
    : "未识别地区 · 点击手动指定国旗"
  const badge = code
    ? <CountryBadge code={code} pinned={pinned} />
    : <span className="rounded border border-dashed border-muted-foreground/40 px-1 text-[10px] font-normal text-muted-foreground">设国旗</span>

  return (
    <ActionMenu onSelect={onPick} align="start" className="w-60 p-2" trigger={{
      type: "button",
      title,
      "aria-label": "点击修改节点国旗",
      className: "inline-flex cursor-pointer items-center rounded px-1 py-0.5 align-middle transition-colors hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary/40 focus-visible:outline-none",
      children: badge,
    }}>
      {(pick) => <FlagSearch code={code} pinned={pinned} auto={auto} onPick={pick} />}
    </ActionMenu>
  )
}

function FlagSearch({ code, pinned, auto, onPick }: FlagChoice) {
  const { query, setQuery, needle } = useSearchText()
  const selected = pinned ? code.trim().toUpperCase() : ""
  return (
    <Stack space={2}>
      <div className="text-xs font-medium">修改节点国旗 / 国家地区</div>
      <SearchBox compact value={query} onChange={setQuery} placeholder="搜中文名或代码，如 香港 / JP" />
      <IsoMenuList ariaLabel="选择国旗" codes={matchIso(needle)} selected={selected} showAuto={!needle} autoOn={!pinned} autoCode={auto} autoLabel={`按 IP 自动识别（${auto ? regionName(auto) : "无"}）`} emptyHint="未找到匹配的地区" compact onSelect={onPick} />
    </Stack>
  )
}

const taskLayout: MatrixLayout<PingTask> = {
  columns: "grid-cols-1",
  missing: "还没有服务监控，先点「添加监控」",
  unmatched: "没有匹配的监控",
  caption: task => `${task.name} · ${(task.kind ?? "tcp").toUpperCase()} · ${task.target}`,
  render: ({ name, target, kind, interval }) => (
    <>
      <Badge variant="outline" className="px-1.5 py-0 text-[10px] font-medium uppercase">{kind === "http" ? "HTTP" : kind === "icmp" ? "ICMP" : "TCP"}</Badge>
      <span className="min-w-0 flex-1 truncate">{name}</span>
      <span className="tnum max-w-[42%] shrink-0 truncate text-xs text-muted-foreground">{target}</span>
      <span className="tnum w-12 shrink-0 text-right text-xs text-muted-foreground">{interval}s</span>
    </>
  ),
}

export function ProbePicker({ tasks, ...selection }: Selection<PingTask> & { tasks: PingTask[] }) {
  const { query, setQuery, needle } = useSearchText()
  const filtered = useMemo(() => needle
    ? tasks.filter(t => `${t.name} ${t.target} ${t.kind ?? "tcp"}`.toLowerCase().includes(needle))
    : tasks, [tasks, needle])
  const toolbar = <SearchBox className="min-w-0 flex-1 basis-32" value={query} onChange={setQuery} placeholder="名称/目标" label="搜索监控" />
  return <CheckBoxMatrix {...selection} layout={taskLayout} rows={tasks} filtered={filtered} toolbar={toolbar} />
}

const visualLen = (s: string) => [...s].reduce((sum, ch) => sum + (ch > "\u2e7f" ? 1 : 0.55), 0)

export const nameText = (name: string) =>
  name.replace(/ (?=[·|/｜—–-] )/g, "\u00a0").split(/( )/).map((chunk, i) => {
    if (chunk.length <= 8 && !/[.-]/.test(chunk)) return chunk
    const parts = chunk.split(".").flatMap((seg, j) => (j ? [".", <wbr key={j} />, seg] : [seg]))
    if (visualLen(chunk) > 8) return <span key={i} className="wrap-anywhere [word-break:normal]">{parts}</span>
    return chunk.includes("-") ? <span key={i} className="whitespace-nowrap">{chunk}</span> : parts
  })

// Both tables reserve the same figure-space before the flag, including the
// operator picker when the country is not known yet.
export function nodeHeading(name: string, code: string, pinned: boolean, edit?: Pick<FlagChoice, "auto" | "onPick">) {
  const flag = edit ? <QuickFlagPicker {...edit} code={code} pinned={pinned} />
    : code && <CountryBadge code={code} pinned={pinned} />
  return <div className="font-medium text-balance break-keep">{nameText(name)}{flag && "\u2007"}{flag}</div>
}
