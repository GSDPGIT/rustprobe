import { memo, useId, useMemo, useRef, useState, type ReactNode } from "react"
import { Check, ChevronDown, Search } from "lucide-react"
import { ALL_COUNTRY_CODES, CountryBadge, CountryFlag, regionName } from "@/components/RegionFlag"
import {
  Badge,
  Button,
  Choice,
  Cluster,
  Input,
  Popover,
  PopoverAnchor,
  PopoverContent,
  PopoverTrigger,
  SelectItem,
  Stack,
} from "@/components/ui"
import { groupsOf, inGroup, type Node, type PingTask } from "@/lib/controlClient"

const TOP_ISO = ["CN", "HK", "TW", "MO", "JP", "SG", "KR", "US", "DE", "GB", "NL", "FR", "CA", "AU", "RU"]
const SORTED_ISO = [...TOP_ISO.filter((c) => ALL_COUNTRY_CODES.includes(c)), ...ALL_COUNTRY_CODES.filter((c) => !TOP_ISO.includes(c))]
const matchIso = (needle: string) => (needle ? SORTED_ISO.filter((c) => c.toLowerCase().includes(needle) || regionName(c).toLowerCase().includes(needle)) : SORTED_ISO)

export function useNodeScope(nodes: Node[], order = nodes) {
  const [query, setQuery] = useState("")
  const [group, setGroup] = useState("all")
  const groups = useMemo(() => groupsOf(nodes), [nodes])
  if (group !== "all" && !(group === "none" ? groups.length : groups.includes(group.slice(1)))) {
    setGroup("all")
  }

  const needle = query.trim().toLowerCase()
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
  const apply = (set: (v: string) => void) => (v: string) => {
    beforeChange?.()
    set(v)
  }
  return (
    <>
      <NodeSearch className={className} value={query} onChange={apply(setQuery)} />
      {groups.length > 0 && (
        <Choice label="按分组筛选" triggerClass="w-32" value={group} onValueChange={apply(setGroup)}>
          <SelectItem value="all">全部分组</SelectItem>
          {groups.map((g) => <SelectItem key={g} value={`=${g}`}>{g}</SelectItem>)}
          <SelectItem value="none">未分组</SelectItem>
        </Choice>
      )}
    </>
  )
}

function NodeSearch({ value, onChange, className = "", placeholder = "名称/地址/地区/分组", label = "搜索节点" }: { value: string; onChange: (value: string) => void; className?: string; placeholder?: string; label?: string }) {
  return (
    <div className={`relative ${className}`}>
      <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
      <Input className="pl-8" placeholder={placeholder} aria-label={label} value={value} onChange={(e) => onChange(e.target.value)} onKeyDown={(e) => e.key === "Enter" && e.preventDefault()} />
    </div>
  )
}

function CheckBoxMatrix<T extends { id: number }>(p: { visible: T[]; chosen: Set<number>; onPick: (list: T[], on: boolean) => void; disabled?: boolean; toolbar: ReactNode; empty: string; listClass: string; title: (item: T) => string; children: (item: T) => ReactNode }) {
  const [minH, setMinH] = useState(0)
  let hitCount = 0
  for (const item of p.visible) {
    if (p.chosen.has(item.id)) hitCount++
  }
  return (
    <div className="rounded-lg border">
      <Cluster gap={1} className="border-b p-2">
        {p.toolbar}
        <Button type="button" size="sm" variant="ghost" className="px-2.5" disabled={p.disabled || hitCount === p.visible.length} onClick={() => p.onPick(p.visible, true)}>全选</Button>
        <Button type="button" size="sm" variant="ghost" className="px-2.5" disabled={p.disabled || hitCount === 0} onClick={() => p.onPick(p.visible, false)}>全不选</Button>
      </Cluster>
      <div ref={(el) => { if (el && !minH) setMinH(el.offsetHeight) }} style={{ minHeight: minH ? `min(${minH}px, 16rem, 40dvh)` : undefined }} className={`grid max-h-[min(16rem,40dvh)] content-start gap-0.5 overflow-y-auto p-1.5 [scrollbar-gutter:stable] ${p.listClass}`}>
        {p.visible.map((it) => (
          <label key={it.id} title={p.title(it)} className="flex min-w-0 cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-muted">
            <input type="checkbox" checked={p.chosen.has(it.id)} disabled={p.disabled} onChange={(e) => p.onPick([it], e.target.checked)} className="shrink-0 accent-primary" />
            {p.children(it)}
          </label>
        ))}
        {!p.visible.length && <p className="col-span-full p-2 text-xs text-muted-foreground">{p.empty}</p>}
      </div>
    </div>
  )
}

export const NodePicker = memo(function NodePicker({ nodes, chosen, onPick, disabled = false }: { nodes: Node[]; chosen: Set<number>; onPick: (list: Node[], on: boolean) => void; disabled?: boolean }) {
  const scope = useNodeScope(nodes)
  return (
    <CheckBoxMatrix
      visible={scope.visible}
      chosen={chosen}
      onPick={onPick}
      disabled={disabled}
      toolbar={<ScopeFields scope={scope} className="min-w-0 flex-1 basis-40" />}
      empty={nodes.length ? "没有匹配的节点" : "先添加节点"}
      listClass="grid-cols-1 min-[480px]:grid-cols-2 sm:grid-cols-3"
      title={(n) => (n.group ? `${n.name} · ${n.group}` : n.name)}
    >
      {(n) => (
        <>
          <span className={`truncate ${n.online ? "" : "text-muted-foreground"}`}>{n.name}</span>
          {n.country && <span className="ml-auto shrink-0"><CountryBadge code={n.country} compact /></span>}
        </>
      )}
    </CheckBoxMatrix>
  )
})

function IsoMenuList(p: { id?: string; ariaLabel: string; codes: string[]; selected: string; showAuto: boolean; autoOn: boolean; autoCode?: string; autoLabel: string; emptyHint: string; compact?: boolean; onSelect: (code: string) => void }) {
  const textSz = p.compact ? "text-xs" : "text-sm"
  const rowCls = `relative flex cursor-pointer items-center gap-2 rounded-sm py-1.5 pr-7 pl-2 ${textSz} hover:bg-accent`
  return (
    <div role="listbox" id={p.id} aria-label={p.ariaLabel} className={`${p.compact ? "max-h-56" : "max-h-60"} overflow-y-auto [scrollbar-gutter:stable]`}>
      {p.showAuto && (
        <>
          <div role="option" aria-selected={p.autoOn} onClick={() => p.onSelect("")} className={rowCls}>
            {p.autoCode ? <CountryFlag code={p.autoCode} className="h-3 w-[18px] opacity-65" /> : <span className="w-[18px]" />}
            <span className="truncate text-muted-foreground">{p.autoLabel}</span>
            {p.autoOn && <Check className="absolute right-2 size-3.5" />}
          </div>
          <div className="my-1 h-px bg-border" />
        </>
      )}
      {p.codes.map((iso) => (
        <div key={iso} role="option" aria-selected={p.selected === iso} onClick={() => p.onSelect(iso)} className={rowCls}>
          <CountryFlag code={iso} className="h-3 w-[18px]" />
          <span className="min-w-0 flex-1 truncate">{regionName(iso)}</span>
          <span className={`tnum shrink-0 ${p.compact ? "text-[11px]" : "text-xs"} text-muted-foreground`}>{iso}</span>
          {p.selected === iso && <Check className="absolute right-2 size-3.5" />}
        </div>
      ))}
      {!p.codes.length && <p className="px-2 py-2 text-xs text-muted-foreground">{p.emptyHint}</p>}
    </div>
  )
}

export function CountryPicker({ value, auto, onChange }: { value: string; auto?: string; onChange: (value: string) => void }) {
  const boxId = useId()
  const ref = useRef<HTMLInputElement>(null)
  const [open, setOpen] = useState(false)
  const [typing, setTyping] = useState(false)
  const upper = value.trim().toUpperCase()
  const flag = upper || (auto ?? "").trim().toUpperCase()
  const needle = typing ? value.trim().toLowerCase() : ""
  const hits = matchIso(needle)
  const pick = (v: string) => { onChange(v); setTyping(false); setOpen(false) }

  return (
    <Popover open={open} onOpenChange={(v) => { setOpen(v); if (!v) setTyping(false) }}>
      <PopoverAnchor asChild>
        <div className="relative">
          {flag && <span className={`pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 ${upper ? "" : "opacity-55"}`}><CountryFlag code={flag} className="h-3 w-[18px]" /></span>}
          <Input
            ref={ref} role="combobox" aria-expanded={open} aria-controls={boxId} value={value} maxLength={12} spellCheck={false}
            placeholder={`自动：${auto || "无"}`} className={`${flag ? "pl-8" : ""} pr-8 uppercase placeholder:normal-case`}
            onChange={(e) => { const s = e.target.value; onChange(/^[a-zA-Z]{0,2}$/.test(s) ? s.toUpperCase() : s); setTyping(true); setOpen(true) }}
            onClick={() => setOpen(true)}
            onBlur={() => { if (value && !/^[A-Za-z]{2}$/.test(value.trim())) onChange(hits[0] ?? ""); else if (value) onChange(value.trim().toUpperCase()) }}
          />
          <button type="button" tabIndex={-1} aria-label="选择国家或地区" className="absolute inset-y-0 right-0 flex w-8 items-center justify-center text-muted-foreground" onMouseDown={(e) => { e.preventDefault(); if (open) return setOpen(false); ref.current?.focus(); setTyping(false); setOpen(true) }}>
            <ChevronDown className={`size-4 opacity-50 transition-transform ${open ? "rotate-180" : ""}`} />
          </button>
        </div>
      </PopoverAnchor>
      <PopoverContent align="end" className="w-56 p-1" onOpenAutoFocus={(e) => e.preventDefault()} onCloseAutoFocus={(e) => e.preventDefault()} onInteractOutside={(e) => ref.current?.parentElement?.contains(e.target as Element) && e.preventDefault()} onMouseDown={(e) => e.preventDefault()}>
        <IsoMenuList id={boxId} ariaLabel="国家/地区" codes={hits} selected={upper} showAuto={!needle} autoOn={upper === ""} autoCode={auto} autoLabel={`自动识别（${auto || "无"}）`} emptyHint="未找到匹配的地区，可直接输入两字母代码" onSelect={pick} />
      </PopoverContent>
    </Popover>
  )
}

export function QuickFlagPicker({ code, pinned, auto, onPick }: { code: string; pinned: boolean; auto?: string; onPick: (nextPin: string) => void }) {
  const [open, setOpen] = useState(false)
  const [q, setQ] = useState("")
  const selected = pinned ? code.trim().toUpperCase() : ""
  const needle = q.trim().toLowerCase()
  const pick = (v: string) => { setOpen(false); setQ(""); onPick(v) }

  return (
    <Popover open={open} onOpenChange={(v) => { setOpen(v); if (!v) setQ("") }}>
      <PopoverTrigger asChild>
        <button type="button" title={code ? `${regionName(code)}（${pinned ? "手动指定国旗" : "按 IP 自动识别"}）· 点击修改国旗` : "未识别地区 · 点击手动指定国旗"} aria-label="点击修改节点国旗" className="inline-flex cursor-pointer items-center rounded px-1 py-0.5 align-middle transition-colors hover:bg-accent focus-visible:ring-2 focus-visible:ring-primary/40 focus-visible:outline-none">
          {code ? <CountryBadge code={code} pinned={pinned} /> : <span className="rounded border border-dashed border-muted-foreground/40 px-1 text-[10px] font-normal text-muted-foreground">设国旗</span>}
        </button>
      </PopoverTrigger>
      <PopoverContent align="start" className="w-60 p-2">
        <Stack space={2}>
          <div className="text-xs font-medium">修改节点国旗 / 国家地区</div>
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <Input value={q} onChange={(e) => setQ(e.target.value)} placeholder="搜中文名或代码，如 香港 / JP" className="h-7 pl-7 text-xs" />
          </div>
          <IsoMenuList ariaLabel="选择国旗" codes={matchIso(needle)} selected={selected} showAuto={!needle} autoOn={!pinned} autoCode={auto} autoLabel={`按 IP 自动识别（${auto ? regionName(auto) : "无"}）`} emptyHint="未找到匹配的地区" compact onSelect={pick} />
        </Stack>
      </PopoverContent>
    </Popover>
  )
}

export function ProbePicker({ tasks, chosen, onPick }: { tasks: PingTask[]; chosen: Set<number>; onPick: (list: PingTask[], on: boolean) => void }) {
  const [q, setQ] = useState("")
  const needle = q.trim().toLowerCase()
  const visible = needle ? tasks.filter((t) => `${t.name} ${t.target} ${t.kind ?? "tcp"}`.toLowerCase().includes(needle)) : tasks
  return (
    <CheckBoxMatrix
      visible={visible} chosen={chosen} onPick={onPick}
      toolbar={<NodeSearch className="min-w-0 flex-1 basis-32" value={q} onChange={setQ} placeholder="名称/目标" label="搜索监控" />}
      empty={tasks.length ? "没有匹配的监控" : "还没有服务监控，先点「添加监控」"} listClass="grid-cols-1"
      title={(t) => `${t.name} · ${(t.kind ?? "tcp").toUpperCase()} · ${t.target}`}
    >
      {(t) => (
        <>
          <Badge variant="outline" className="px-1.5 py-0 text-[10px] font-medium uppercase">{t.kind === "http" ? "HTTP" : t.kind === "icmp" ? "ICMP" : "TCP"}</Badge>
          <span className="min-w-0 flex-1 truncate">{t.name}</span>
          <span className="tnum max-w-[42%] shrink-0 truncate text-xs text-muted-foreground">{t.target}</span>
          <span className="tnum w-12 shrink-0 text-right text-xs text-muted-foreground">{t.interval}s</span>
        </>
      )}
    </CheckBoxMatrix>
  )
}

const visualLen = (s: string) => [...s].reduce((sum, ch) => sum + (ch > "\u2e7f" ? 1 : 0.55), 0)

export function nameText(name: string) {
  return name.replace(/ (?=[·|/｜—–-] )/g, "\u00a0").split(/( )/).map((chunk, i) => {
    const parts = chunk.split(".").flatMap((seg, j) => (j ? [".", <wbr key={j} />, seg] : [seg]))
    if (visualLen(chunk) > 8) return <span key={i} className="wrap-anywhere [word-break:normal]">{parts}</span>
    return chunk.includes("-") ? <span key={i} className="whitespace-nowrap">{chunk}</span> : parts
  })
}
