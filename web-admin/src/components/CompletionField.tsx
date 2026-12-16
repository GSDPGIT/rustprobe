import { AnchorPanel } from "@/components/ui/AnchorPanel"
import { Input } from "@/components/ui"
import { createElement, useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react"
import { Check, ChevronDown } from "lucide-react"
import { zoneNames, zoneOffset } from "@/lib/displayUnits"

type ListProps = React.PropsWithChildren<{ id?: string; label: string; compact?: boolean }>
export const PickList = ({ compact, label, ...list }: ListProps) => (
  <div role="listbox" aria-label={label} {...list}
    className={`${compact ? "max-h-56" : "max-h-60"} overflow-y-auto [scrollbar-gutter:stable]`}
  />
)

// Produce the native option directly. The ISO menu can have hundreds
// of rows, but none of them own state or need their own component.
type EntryProps = Pick<React.ComponentProps<"div">, "key" | "id" | "onMouseEnter" | "onClick"> & {
  selected: boolean; active?: boolean; region?: boolean; compact?: boolean
}
export function pickEntry({ selected, active, region, compact, ...events }: EntryProps, ...cells: React.ReactNode[]) {
  const style = region
    ? `cursor-pointer pr-7 ${compact ? "text-xs" : "text-sm"} hover:bg-accent`
    : `cursor-default pr-8 text-sm select-none ${active ? "bg-accent text-accent-foreground" : ""}`
  const className = `relative flex items-center gap-2 rounded-sm py-1.5 pl-2 ${style}`
  return createElement("div", { ...events, className, role: "option", "aria-selected": selected },
    ...cells, selected && <Check className={region ? "absolute right-2 size-3.5" : "absolute right-2 size-4"} />)
}

export const itemDivider = <div className="my-1 h-px bg-border" />

const preventFocus = (event: { preventDefault: () => void }) => event.preventDefault()

// Position decorations relative to the actual input, not the surrounding label.
export function adornedInput(control: React.ReactElement, trailing?: React.ReactNode,
  leading?: React.ReactNode, className?: string) {
  return <div className={className ? `relative ${className}` : "relative"}>
    {leading}{control}{trailing}
  </div>
}

// Input and disclosure share an anchor: moving between them must not dismiss
// the list or transfer focus to a menu item.
export function PickerField({ shown, label, open, close, collapse = close, compact, leading, children, ...input }: React.ComponentProps<typeof Input> & {
  shown: boolean; label: string; open: () => void; close: () => void
  compact?: boolean; leading?: React.ReactNode; collapse?: () => void
}) {
  const field = useRef<HTMLInputElement>(null)
  const toggle = (event: React.MouseEvent) => {
    preventFocus(event)
    if (shown) return collapse()
    field.current?.focus()
    open()
  }
  const indicator = `size-4 opacity-50 transition-transform ${shown ? "rotate-180" : ""}`
  const anchor = adornedInput(
    <Input {...input} ref={field} role="combobox" aria-expanded={shown} spellCheck={false} />,
    <button type="button" tabIndex={-1} aria-label={`选择${label}`} onMouseDown={toggle}
      className={`absolute inset-y-0 right-0 flex ${compact ? "w-8" : "w-9"} items-center justify-center text-muted-foreground`}>
      <ChevronDown className={indicator} />
    </button>,
    leading,
  )
  return <AnchorPanel anchor={anchor} open={shown} onOpenChange={next => next ? open() : close()}
    align={compact ? "end" : "start"} className={compact ? "w-56 p-1" : "w-(--radix-popover-trigger-width) p-1"}
    onOpenAutoFocus={preventFocus} onCloseAutoFocus={preventFocus} onMouseDown={preventFocus}
    onInteractOutside={e => field.current?.parentElement?.contains(e.target as Element) && e.preventDefault()}
  >{children}</AnchorPanel>
}

interface Candidate { value: string; note?: string }

export function SuggestInput(p: { options: () => Candidate[]; empty: string; label: string; value: string; onChange: (value: string) => void; maxLength?: number; pickFirst?: boolean; searchNotes?: boolean; fresh?: (typed: string) => string }) {
  const menuId = useId()
  const [menu, setMenu] = useState<{ list: Candidate[]; active: number; filtering: boolean } | null>(null)
  const { list = [], active = 0, filtering = false } = menu ?? {}
  const focus = (index: number) => setMenu(current =>
    current && current.active !== index ? { ...current, active: index } : current)
  const clean = p.value.trim()
  const needle = filtering ? clean.toLowerCase() : ""
  const hits = !needle ? list : list.filter((c) => c.value.toLowerCase().includes(needle) || (p.searchNotes && c.note?.toLowerCase().includes(needle)))
  const rows: Candidate[] = needle ? hits : [...hits, { value: "" }]
  const novel = filtering && clean !== "" && !list.some((c) => c.value === clean)
  const shown = menu !== null && (hits.length > 0 || (novel && Boolean(p.fresh)))

  useEffect(() => { if (shown) document.getElementById(`${menuId}-${active}`)?.scrollIntoView({ block: "nearest" }) }, [menuId, active, shown])

  const openList = () => {
    const src = menu?.list ?? p.options()
    const match = src.findIndex(o => o.value === clean)
    setMenu({ list: src, filtering: false, active: match >= 0 ? match : clean ? 0 : src.length })
  }
  const dismiss = () => setMenu(null)
  const select = (v: string) => { p.onChange(v); dismiss() }

  const onKey = (ev: ReactKeyboardEvent) => {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault()
      if (!shown) return openList()
      if (!rows.length) return
      const dir = ev.key === "ArrowDown" ? 1 : -1
      focus((Math.max(active, dir > 0 ? -1 : 0) + dir + rows.length) % rows.length)
    } else if (ev.key === "Enter" && shown) {
      ev.preventDefault()
      if (rows[active] !== undefined) select(rows[active].value)
      else dismiss()
    }
  }

  return (
    <PickerField shown={shown} label={p.label} open={openList} close={dismiss}
      aria-controls={menuId} aria-autocomplete="list"
      aria-activedescendant={shown && rows[active] ? `${menuId}-${active}` : undefined}
      maxLength={p.maxLength} value={p.value} placeholder={p.empty} className="pr-9"
      onChange={(ev) => {
        setMenu({ list: menu?.list ?? p.options(), filtering: true, active: p.pickFirst ? 0 : -1 })
        p.onChange(ev.target.value)
      }}
      onClick={openList} onKeyDown={onKey}
    >
      <PickList id={menuId} label={p.label}>
        {rows.map((opt, idx) => (
          <div key={opt.value || "\0"}>
            {opt.value === "" && itemDivider}
            {pickEntry({
              id: `${menuId}-${idx}`, selected: opt.value === clean, active: idx === active,
              onMouseEnter: () => focus(idx), onClick: () => select(opt.value),
            },
              <span className={`truncate ${opt.value ? "" : "text-muted-foreground"}`}>{opt.value || p.empty}</span>,
              opt.note && <span className="tnum ml-auto shrink-0 text-xs text-muted-foreground">{opt.note}</span>,
            )}
          </div>
        ))}
        {novel && p.fresh && <p className="px-2 py-1.5 text-xs text-muted-foreground">{p.fresh(clean)}</p>}
      </PickList>
    </PickerField>
  )
}

export const ZoneInput = ({ zones, empty, value, onChange }: { zones: string[]; empty: string; value: string; onChange: (value: string) => void }) => (
  <SuggestInput options={() => (zones.length ? zones : zoneNames()).map((z) => ({ value: z, note: zoneOffset(z) }))} empty={empty} label="时区" value={value} onChange={onChange} pickFirst searchNotes fresh={() => "列表里没有这个时区名，保存时由 hub 核对"} />
)
