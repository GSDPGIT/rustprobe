import { useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react"
import { Check, ChevronDown } from "lucide-react"
import { Input, Popover, PopoverAnchor, PopoverContent } from "@/components/ui"
import { zoneNames, zoneOffset } from "@/lib/displayUnits"

interface Candidate { value: string; note?: string }

export function SuggestInput(p: { options: () => Candidate[]; empty: string; label: string; value: string; onChange: (value: string) => void; maxLength?: number; pickFirst?: boolean; searchNotes?: boolean; fresh?: (typed: string) => string }) {
  const menuId = useId()
  const fieldRef = useRef<HTMLInputElement>(null)
  const [open, setOpen] = useState(false)
  const [filtering, setFiltering] = useState(false)
  const [active, setActive] = useState(0)
  const [items, setItems] = useState<Candidate[] | null>(null)

  const list = items ?? []
  const clean = p.value.trim()
  const needle = filtering ? clean.toLowerCase() : ""
  const hits = list.filter((c) => c.value.toLowerCase().includes(needle) || (p.searchNotes && c.note?.toLowerCase().includes(needle)))
  const rows: Candidate[] = needle ? hits : [...hits, { value: "" }]
  const novel = filtering && clean !== "" && !list.some((c) => c.value === clean)
  const shown = open && (hits.length > 0 || (novel && Boolean(p.fresh)))

  useEffect(() => { if (shown) document.getElementById(`${menuId}-${active}`)?.scrollIntoView({ block: "nearest" }) }, [menuId, active, shown])

  const openList = () => {
    const src = items ?? p.options()
    if (!items) setItems(src)
    setFiltering(false)
    setActive(Math.max(0, [...src.map((o) => o.value), ""].indexOf(clean)))
    setOpen(true)
  }
  const dismiss = () => { setOpen(false); setItems(null) }
  const select = (v: string) => { p.onChange(v); setFiltering(false); dismiss() }

  const onKey = (ev: ReactKeyboardEvent) => {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault()
      if (!shown) return openList()
      if (!rows.length) return
      const dir = ev.key === "ArrowDown" ? 1 : -1
      setActive((cur) => (cur < 0 ? (dir > 0 ? 0 : rows.length - 1) : (cur + dir + rows.length) % rows.length))
    } else if (ev.key === "Enter" && shown) {
      ev.preventDefault()
      if (rows[active] !== undefined) select(rows[active].value)
      else dismiss()
    }
  }

  return (
    <Popover open={shown} onOpenChange={(next) => (next ? setOpen(true) : dismiss())}>
      <PopoverAnchor asChild>
        <div className="relative">
          <Input
            ref={fieldRef} role="combobox" aria-expanded={shown} aria-controls={menuId} aria-autocomplete="list"
            aria-activedescendant={shown && rows[active] !== undefined ? `${menuId}-${active}` : undefined}
            maxLength={p.maxLength} spellCheck={false} value={p.value} placeholder={p.empty} className="pr-9"
            onChange={(ev) => { if (!items) setItems(p.options()); p.onChange(ev.target.value); setFiltering(true); setActive(p.pickFirst ? 0 : -1); setOpen(true) }}
            onClick={openList} onKeyDown={onKey}
          />
          <button type="button" tabIndex={-1} aria-label={`选择${p.label}`} className="absolute inset-y-0 right-0 flex w-9 items-center justify-center text-muted-foreground" onMouseDown={(ev) => { ev.preventDefault(); if (shown) return dismiss(); fieldRef.current?.focus(); openList() }}>
            <ChevronDown className={`size-4 opacity-50 transition-transform ${shown ? "rotate-180" : ""}`} />
          </button>
        </div>
      </PopoverAnchor>
      <PopoverContent align="start" className="w-(--radix-popover-trigger-width) p-1" onOpenAutoFocus={(e) => e.preventDefault()} onCloseAutoFocus={(e) => e.preventDefault()} onInteractOutside={(e) => fieldRef.current?.parentElement?.contains(e.target as Element) && e.preventDefault()} onMouseDown={(e) => e.preventDefault()}>
        <div role="listbox" id={menuId} aria-label={p.label} className="max-h-60 overflow-y-auto [scrollbar-gutter:stable]">
          {rows.map((opt, idx) => (
            <div key={opt.value || "\0"}>
              {opt.value === "" && <div className="my-1 h-px bg-border" />}
              <div id={`${menuId}-${idx}`} role="option" aria-selected={opt.value === clean} onMouseEnter={() => setActive(idx)} onClick={() => select(opt.value)} className={`relative flex cursor-default items-center gap-2 rounded-sm py-1.5 pr-8 pl-2 text-sm select-none ${idx === active ? "bg-accent text-accent-foreground" : ""}`}>
                <span className={`truncate ${opt.value ? "" : "text-muted-foreground"}`}>{opt.value || p.empty}</span>
                {opt.note && <span className="tnum ml-auto shrink-0 text-xs text-muted-foreground">{opt.note}</span>}
                {opt.value === clean && <Check className="absolute right-2 size-4" />}
              </div>
            </div>
          ))}
          {novel && p.fresh && <p className="px-2 py-1.5 text-xs text-muted-foreground">{p.fresh(clean)}</p>}
        </div>
      </PopoverContent>
    </Popover>
  )
}

export const ZoneInput = ({ zones, empty, value, onChange }: { zones: string[]; empty: string; value: string; onChange: (value: string) => void }) => (
  <SuggestInput options={() => (zones.length ? zones : zoneNames()).map((z) => ({ value: z, note: zoneOffset(z) }))} empty={empty} label="时区" value={value} onChange={onChange} pickFirst searchNotes fresh={() => "列表里没有这个时区名，保存时由 hub 核对"} />
)
