import { Cluster } from "@/components/Layout"
import type { RefObject } from "preact"
import type { ViewMode } from "@/lib/appearanceSchema"
import { CountryFlag } from "@/components/NodeSignals"
import { IconSearch, IconSort, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { countryDisplayName } from "@/lib/readings"
import { useI18n } from "@/lib/i18n"

export type StatusFilter = "all" | "online" | "offline" | "expiring"
export type SortOption = "default" | "speed" | "cpu" | "mem" | "traffic" | "expiry" | "value"

const FilterPill = ({ active, count, flagCode, label, onClick }: { active: boolean; count: number; flagCode?: string; label: string; onClick: () => void }) => (
  <button type="button" aria-pressed={active} onClick={onClick}
    className={cn("inline-flex h-8 items-center justify-center gap-1.5 rounded-lg px-3 text-xs leading-none font-medium transition-all", active ? "bg-primary text-primary-foreground shadow-2xs" : "bg-muted/65 text-muted-foreground hover:bg-muted hover:text-foreground")}>
    {flagCode && <CountryFlag code={flagCode} />}<span>{label}</span>
    <span className={cn("tnum text-[11px] leading-none", active ? "opacity-85" : "opacity-65")}>{count}</span>
  </button>
)

export function FleetToolbar({
  totalCount, groupMode, onGroupModeChange, groups, groupCounts, ungroupedCount, validGroup, onSelectGroup,
  regionEntries, validRegion, onSelectRegion, query, onQueryChange, searchInputRef, statusFilter, onStatusFilterChange,
  activeView, sortBy, onSortByChange, sortAsc, onToggleSortAsc, showBilling,
}: {
  totalCount: number; groupMode: "group" | "region"; onGroupModeChange: (next: "group" | "region") => void
  groups: string[]; groupCounts: Map<string, number>; ungroupedCount: number; validGroup: string | null; onSelectGroup: (g: string | null) => void
  regionEntries: [string, number][]; validRegion: string | null; onSelectRegion: (r: string | null) => void
  query: string; onQueryChange: (q: string) => void; searchInputRef: RefObject<HTMLInputElement>
  statusFilter: StatusFilter; onStatusFilterChange: (s: StatusFilter) => void; activeView: ViewMode
  sortBy: SortOption; onSortByChange: (s: SortOption) => void; sortAsc: boolean; onToggleSortAsc: () => void; showBilling: boolean
}) {
  const { lang, t } = useI18n()
  const statusTabs: readonly [StatusFilter, string][] = [["all", t("all")], ["online", t("online")], ["offline", t("offline")], ["expiring", t("expiring")]]
  const groupChips: [string | null, string, number][] = [
    [null, t("all"), totalCount], ...groups.map((g): [string, string, number] => [g, g, groupCounts.get(g) ?? 0]),
    ...(ungroupedCount > 0 && groups.length > 0 ? [["", t("ungrouped"), ungroupedCount] as [string, string, number]] : []),
  ]

  return (
    <div className="surface flex flex-col gap-2.5 px-3.5 py-2.5 lg:flex-row lg:items-center lg:justify-between">
      <Cluster gap={1.5}>
        {totalCount > 0 && (
          <div role="group" aria-label="分组维度" className="mr-1 inline-flex h-8 items-center rounded-lg border bg-muted/50 p-0.5 text-[11px]">
            {([["group", t("groupByGroup")], ["region", t("groupByRegion")]] as const).map(([k, lbl]) => (
              <button key={k} type="button" aria-pressed={groupMode === k} onClick={() => onGroupModeChange(k)}
                className={cn("inline-flex h-full items-center justify-center rounded-md px-2 leading-none font-medium transition-colors", groupMode === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{lbl}</button>
            ))}
          </div>
        )}
        {groupMode === "region" ? (
          <>
            <FilterPill active={validRegion === null} count={totalCount} label={t("all")} onClick={() => onSelectRegion(null)} />
            {regionEntries.map(([code, count]) => <FilterPill key={`r=${code}`} active={validRegion === code} count={count} flagCode={code || undefined} label={code ? countryDisplayName(code, lang) : t("unknownRegion")} onClick={() => onSelectRegion(code)} />)}
          </>
        ) : groupChips.map(([val, label, count]) => <FilterPill key={val === null ? "*" : `=${val}`} active={validGroup === val} count={count} label={label} onClick={() => onSelectGroup(val)} />)}
      </Cluster>

      <Cluster>
        <div className="relative flex-1 sm:w-60 sm:flex-initial">
          <IconSearch className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <input ref={searchInputRef} type="text" value={query} onInput={(e) => onQueryChange((e.target as HTMLInputElement).value)}
            onKeyDown={(e) => { if (e.key === "Escape") { onQueryChange(""); searchInputRef.current?.blur() } }}
            placeholder={t("searchPlaceholder")} className="h-8 w-full rounded-lg border bg-background/70 pr-7 pl-8 text-xs text-foreground placeholder:text-muted-foreground focus:border-brand focus:outline-none" />
          {query ? <button type="button" onClick={() => onQueryChange("")} className="absolute top-1/2 right-2 -translate-y-1/2 text-muted-foreground hover:text-foreground"><IconX className="size-3.5" /></button>
            : <kbd className="pointer-events-none absolute top-1/2 right-2 hidden h-5 -translate-y-1/2 items-center justify-center rounded border bg-muted px-1.5 font-mono text-[10px] leading-none text-muted-foreground sm:inline-flex">/</kbd>}
        </div>

        <div className="inline-flex h-8 items-center rounded-lg border bg-muted/50 p-0.5 text-xs">
          {statusTabs.map(([k, lbl]) => (
            <button key={k} type="button" onClick={() => onStatusFilterChange(k)}
              className={cn("inline-flex h-full items-center justify-center rounded-md px-2.5 leading-none font-medium transition-colors", statusFilter === k ? "bg-card text-foreground shadow-2xs" : "text-muted-foreground hover:text-foreground")}>{lbl}</button>
          ))}
        </div>

        {activeView !== "matrix" && activeView !== "map" && (
          <div className="inline-flex items-center gap-1">
            <select aria-label="Sort" value={sortBy} onChange={(e) => onSortByChange((e.target as HTMLSelectElement).value as SortOption)}
              className="h-8 rounded-lg border bg-card px-2.5 text-xs leading-none font-medium text-foreground focus:border-brand focus:outline-none">
              <option value="default">{t("sortDefault")}</option><option value="speed">{t("sortSpeed")}</option>
              <option value="cpu">{t("sortCpu")}</option><option value="mem">{t("sortMem")}</option>
              <option value="traffic">{t("sortTraffic")}</option><option value="expiry">{t("sortExpiry")}</option>
              {showBilling && <option value="value">{t("sortValue")}</option>}
            </select>
            {sortBy !== "default" && (
              <button type="button" onClick={onToggleSortAsc} aria-label="Toggle Sort Direction" data-asc={sortAsc ? "1" : "0"}
                className="inline-flex size-8 items-center justify-center rounded-lg border bg-card text-muted-foreground hover:text-foreground"><IconSort className="size-3.5 text-brand" /></button>
            )}
          </div>
        )}
      </Cluster>
    </div>
  )
}
