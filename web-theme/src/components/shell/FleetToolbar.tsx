import { Action, Flow, flow } from "@/components/Layout"
import type { Node } from "@/lib/fleetClient"
import type { RefObject } from "preact"
import type { ViewMode } from "@/lib/appearanceSchema"
import { CountryFlag } from "@/components/NodeSignals"
import { IconArrowDown, IconArrowUp, IconSearch, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { countryDisplayName, type FleetOrder } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

export type StatusFilter = "all" | "online" | "offline" | "expiring"
const sortLabels = {
  default: "sortDefault", speed: "sortSpeed", cpu: "sortCpu", mem: "sortMem",
  traffic: "sortTraffic", expiry: "sortExpiry", value: "sortValue",
  name: "sortName", uptime: "sortUptime", load: "loadLabel", disk: "storage", sla: "sortSla",
} as const satisfies Record<FleetOrder, string>
export type SortOption = keyof typeof sortLabels
const sortKeys = Object.keys(sortLabels) as SortOption[]

const FilterPill = ({ active, count, flagCode, label, onClick }: { active: boolean; count: number; flagCode?: string; label: string; onClick: () => void }) => (
  <Action aria-pressed={active} onClick={onClick}
    className={cn("inline-flex h-8 items-center justify-center gap-1.5 rounded-lg px-3 text-xs leading-none font-medium transition-all", active ? "bg-primary text-primary-foreground shadow-2xs" : "bg-muted/65 text-muted-foreground hover:bg-muted hover:text-foreground")}>
    {flagCode && <CountryFlag code={flagCode} />}<span>{label}</span>
    <span className={cn("tnum text-[11px] leading-none", active ? "opacity-85" : "opacity-65")}>{count}</span>
  </Action>
)

export function FleetToolbar({
  totalCount, groupMode, onGroupModeChange, groups, validGroup, onSelectGroup,
  regionEntries, validRegion, onSelectRegion, query, onQueryChange, searchInputRef, statusFilter, onStatusFilterChange,
  activeView, sortBy, onSortByChange, sortAsc, onToggleSortAsc, showBilling,
}: {
  totalCount: number; groupMode: "group" | "region"; onGroupModeChange: (next: "group" | "region") => void
  groups: Map<string, Node[]>; validGroup: string | null; onSelectGroup: (g: string | null) => void
  regionEntries: [string, Node[]][]; validRegion: string | null; onSelectRegion: (r: string | null) => void
  query: string; onQueryChange: (q: string) => void; searchInputRef: RefObject<HTMLInputElement>
  statusFilter: StatusFilter; onStatusFilterChange: (s: StatusFilter) => void; activeView: ViewMode
  sortBy: SortOption; onSortByChange: (s: SortOption) => void; sortAsc: boolean; onToggleSortAsc: () => void; showBilling: boolean
}) {
  const { lang, t } = useI18n()
  const DirectionIcon = sortAsc ? IconArrowUp : IconArrowDown
  const statusTabs: readonly [StatusFilter, string][] = [["all", t("all")], ["online", t("online")], ["offline", t("offline")], ["expiring", t("expiring")]]
  const groupChips: [string | null, string, number][] = [[null, t("all"), totalCount]]
  for (const [name, members] of groups) {
    if (name) groupChips.push([name, name, members.length])
  }
  const ungrouped = groups.get("")
  if (ungrouped && groups.size > 1) groupChips.push(["", t("ungrouped"), ungrouped.length])

  return flow({
    column: true,
    align: "stretch",
    gap: 2.5,
    className: "surface px-3.5 py-2.5 lg:flex-row lg:items-center lg:justify-between",
  },
    <Flow wrap gap={1.5}>
      {totalCount > 0 && (
        <Flow inline gap={0} role="group" aria-label="分组维度" className="mr-1 h-8 rounded-lg border bg-muted/50 p-0.5 text-[11px]">
          {([["group", t("groupByGroup")], ["region", t("groupByRegion")]] as const).map(([k, lbl]) => (
            <Action key={k} aria-pressed={groupMode === k} onClick={() => onGroupModeChange(k)}
              className={cn("inline-flex h-full items-center justify-center rounded-md px-2 leading-none font-medium transition-colors", groupMode === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{lbl}</Action>
          ))}
        </Flow>
      )}
      {groupMode === "region" ? (
        <>
          <FilterPill active={validRegion === null} count={totalCount} label={t("all")} onClick={() => onSelectRegion(null)} />
          {regionEntries.map(([code, { length: count }]) => <FilterPill key={`r=${code}`} active={validRegion === code} count={count} flagCode={code || undefined} label={code ? countryDisplayName(code, lang) : t("unknownRegion")} onClick={() => onSelectRegion(code)} />)}
        </>
      ) : groupChips.map(([val, label, count]) => <FilterPill key={val === null ? "*" : `=${val}`} active={validGroup === val} count={count} label={label} onClick={() => onSelectGroup(val)} />)}
    </Flow>,
    <Flow wrap>
      <div className="relative flex-1 sm:w-60 sm:flex-initial">
        <IconSearch className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
        <input ref={searchInputRef} type="text" value={query} onInput={(e) => onQueryChange((e.target as HTMLInputElement).value)}
          onKeyDown={(e) => { if (e.key === "Escape") { onQueryChange(""); searchInputRef.current?.blur() } }}
          placeholder={t("searchPlaceholder")} className="h-8 w-full rounded-lg border bg-background/70 pr-7 pl-8 text-xs text-foreground placeholder:text-muted-foreground focus:border-brand focus:outline-none" />
        {query ? <Action onClick={() => onQueryChange("")} className="absolute top-1/2 right-2 -translate-y-1/2 text-muted-foreground hover:text-foreground"><IconX className="size-3.5" /></Action>
          : <kbd className="pointer-events-none absolute top-1/2 right-2 hidden h-5 -translate-y-1/2 items-center justify-center rounded border bg-muted px-1.5 font-mono text-[10px] leading-none text-muted-foreground sm:inline-flex">/</kbd>}
      </div>

      <Flow inline gap={0} className="h-8 rounded-lg border bg-muted/50 p-0.5 text-xs">
        {statusTabs.map(([k, lbl]) => (
          <Action key={k} onClick={() => onStatusFilterChange(k)}
            className={cn("inline-flex h-full items-center justify-center rounded-md px-2.5 leading-none font-medium transition-colors", statusFilter === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{lbl}</Action>
        ))}
      </Flow>

      {activeView !== "matrix" && activeView !== "map" && flow({ inline: true, gap: 1 },
        <select aria-label="Sort" value={sortBy} onChange={(e) => onSortByChange((e.target as HTMLSelectElement).value as SortOption)}
          className="h-8 rounded-lg border bg-card px-2.5 text-xs leading-none font-medium text-foreground focus:border-brand focus:outline-none">
          {sortKeys.map(key => (showBilling || key !== "value") &&
            <option key={key} value={key}>{t(sortLabels[key])}</option>)}
        </select>,
        sortBy !== "default" && (
          <Action layout="icon" onClick={onToggleSortAsc} aria-label="Toggle Sort Direction" data-asc={sortAsc ? "1" : "0"}
            className="rounded-lg border bg-card text-muted-foreground hover:text-foreground"><DirectionIcon className="size-3.5 text-brand" /></Action>
        ),
      )}
    </Flow>,
  )
}
