import { Row, Split, Stack } from "@/components/Layout"
import { useEffect, useMemo, useState } from "preact/hooks"
import { getStudioSkin, resolveStudioSkin, STUDIO_SKINS, type LayoutId } from "@/lib/appearanceSchema"
import { IconPalette, IconX } from "@/components/Glyphs"
import { cn } from "@/lib/classNames"
import { useI18n } from "@/lib/i18n"

const CURATED_IDS = new Set<string>(["s317", "s516", "s06", "s94", "s256", "s788", "s356", "s374"])
const CURATED_LIST = STUDIO_SKINS.filter((s) => CURATED_IDS.has(s.id))

export function SkinDrawerTrigger({ activeLayout, open, onToggle }: { activeLayout: LayoutId; open: boolean; onToggle: () => void }) {
  const { lang, t } = useI18n(), skin = getStudioSkin(activeLayout) ?? STUDIO_SKINS[0]
  return (
    <button type="button" title={`${t("skinTitle")} · ${lang.startsWith("en") ? skin.nameEn : skin.shortName}`} aria-label={t("skinTitle")} aria-expanded={open} onClick={onToggle}
      className="inline-flex h-8 items-center gap-1.5 rounded-lg border bg-card px-2 text-xs font-medium text-foreground shadow-2xs transition-colors hover:bg-accent">
      <IconPalette className="size-3.5 text-brand" />
      <span className="inline-flex items-center -space-x-1">
        {[skin.swatch[1], skin.swatch[2]].map((bg, i) => <span key={i} className="size-2 rounded-full ring-1 ring-black/15 dark:ring-white/25" style={{ background: bg }} />)}
      </span>
    </button>
  )
}

export function SkinDrawerPanel({ open, setOpen, activeLayout, defaultLayout, isDark, isCustom, onSelectLayout, onReset }: {
  open: boolean; setOpen: (v: boolean) => void; activeLayout: LayoutId; defaultLayout: LayoutId
  isDark: boolean; isCustom: boolean; onSelectLayout: (next: LayoutId) => void; onReset: () => void
}) {
  const { lang, t } = useI18n(), en = lang.startsWith("en")
  const [filterMode, setFilterMode] = useState<"all" | "multi" | "wide">("all"), [query, setQuery] = useState("")

  useEffect(() => {
    if (!open) return
    const onEsc = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false) }
    document.addEventListener("keydown", onEsc)
    return () => document.removeEventListener("keydown", onEsc)
  }, [open, setOpen])

  const current = resolveStudioSkin(activeLayout, isDark) ?? CURATED_LIST[0]
  const multiCount = CURATED_LIST.filter((s) => s.gridMode !== "grid-1").length, wideCount = CURATED_LIST.length - multiCount
  const visibleSkins = useMemo(() => {
    const q = query.trim().toLowerCase()
    return CURATED_LIST.filter((s) =>
      (filterMode !== "wide" || s.gridMode === "grid-1") &&
      (filterMode !== "multi" || s.gridMode !== "grid-1") &&
      (!q || `${s.name} ${s.shortName} ${s.nameEn} ${s.group} ${s.desc} ${s.descEn}`.toLowerCase().includes(q)),
    )
  }, [filterMode, query])

  if (!open) return null
  const cycleSkin = (delta: number) => {
    const pool = visibleSkins.length ? visibleSkins : CURATED_LIST
    const next = pool[(pool.findIndex((s) => s.id === activeLayout) + delta + pool.length) % pool.length]
    if (next) onSelectLayout(next.id)
  }
  const chips = [["all", en ? `All (${CURATED_LIST.length})` : `全部 (${CURATED_LIST.length})`], ["multi", en ? `Grid (${multiCount})` : `多列 (${multiCount})`], ["wide", en ? `Wide (${wideCount})` : `宽行 (${wideCount})`]] as const

  return (
    <>
      <div aria-hidden="true" onClick={() => setOpen(false)} className="fixed inset-0 z-[48] bg-transparent" />
      <aside role="dialog" aria-label={en ? "Curated Theme Switcher" : "右侧精选皮肤切换栏"}
        className="fixed inset-y-0 right-0 z-50 flex h-[100dvh] w-[min(22rem,92vw)] flex-col border-l border-border/80 shadow-[-12px_0_32px_rgba(0,0,0,0.14)]" style={{ backgroundColor: "var(--popover)" }}>
        <Split className="border-b border-border/70 px-3.5 py-3">
          <Row shrinkable>
            <IconPalette className="size-4 shrink-0 text-brand" />
            <div className="min-w-0">
              <div className="truncate text-xs font-bold text-foreground">{en ? `Curated Themes · ${CURATED_LIST.length}` : `精选皮肤 · ${CURATED_LIST.length} 套`}</div>
              <div className="truncate text-[10px] text-muted-foreground">{en ? current.nameEn : current.shortName}</div>
            </div>
          </Row>
          <Row gap={1} className="shrink-0">
            {([[-1, "←", en ? "Previous theme" : "上一套皮肤"], [1, "→", en ? "Next theme" : "下一套皮肤"]] as const).map(([step, glyph, tip]) => (
              <button key={glyph} type="button" onClick={() => cycleSkin(step)} title={tip} className="inline-flex h-6 items-center justify-center rounded-md border border-border/70 bg-card/70 px-1.5 text-[11px] text-foreground hover:bg-accent">{glyph}</button>
            ))}
            <button type="button" onClick={() => setOpen(false)} aria-label={en ? "Close theme drawer" : "收起皮肤栏"} className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"><IconX className="size-3.5" /></button>
          </Row>
        </Split>

        <Stack space={2} className="border-b border-border/70 px-3 py-2.5">
          <input type="text" value={query} onInput={(e) => setQuery((e.target as HTMLInputElement).value)} placeholder={en ? "Search theme name or layout…" : "搜索皮肤名称或风格…"}
            className="w-full rounded-lg border border-border/70 bg-card/70 px-2.5 py-1.5 text-[11px] text-foreground outline-none placeholder:text-muted-foreground focus:border-brand" />
          <Split>
            <Row gap={1} className="text-[10px]">
              {chips.map(([key, label]) => (
                <button key={key} type="button" onClick={() => setFilterMode(key)}
                  className={cn("rounded-full border px-2 py-0.5 font-medium transition-colors", filterMode === key ? "border-brand bg-brand/15 text-brand" : "border-border/70 bg-card/50 text-muted-foreground hover:text-foreground")}>{label}</button>
              ))}
            </Row>
            {isCustom && <button type="button" onClick={onReset} className="text-[10.5px] font-medium text-brand hover:underline">{t("skinReset")}</button>}
          </Split>
        </Stack>

        <div className="min-h-0 flex-1 overflow-y-auto px-3 py-2.5">
          <div className="grid grid-cols-1 gap-1.5">
            {visibleSkins.map((raw) => {
              const preview = resolveStudioSkin(raw.id, raw.defaultDark) ?? raw, selected = activeLayout === raw.id
              const label = en ? raw.nameEn : raw.shortName, desc = en ? raw.descEn : raw.desc
              return (
                <button key={raw.id} type="button" aria-pressed={selected} onClick={() => { onSelectLayout(raw.id); setOpen(false) }} title={`${label} · ${desc}`}
                  className={cn("flex items-center gap-2.5 rounded-lg border px-2.5 py-2 text-left transition-all", selected ? "border-brand bg-brand/10 ring-1 ring-brand/40" : "border-border/70 bg-card/60 hover:border-brand/40 hover:bg-accent/60")}>
                  <span className="flex size-7 shrink-0 items-end justify-center gap-[2px] rounded-md border border-black/15 p-1 dark:border-white/15" style={{ backgroundColor: preview.swatch[0] }}>
                    <span className="h-[42%] w-[2.5px] rounded-full opacity-50" style={{ backgroundColor: preview.swatch[1] }} />
                    <span className="h-[72%] w-[2.5px] rounded-full opacity-85" style={{ backgroundColor: preview.swatch[1] }} />
                    <span className="h-full w-[2.5px] rounded-full" style={{ backgroundColor: preview.swatch[2] }} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex items-center gap-1.5">
                      <span className="truncate text-[11.5px] font-semibold text-foreground">{label}</span>
                      <span className={cn("shrink-0 rounded-full px-1.5 py-px text-[8.5px] font-medium", raw.defaultDark ? "bg-slate-800 text-slate-200 dark:bg-white/12 dark:text-slate-200" : "bg-sky-500/12 text-sky-700 dark:bg-sky-400/15 dark:text-sky-300")}>{raw.defaultDark ? (en ? "Dark" : "暗") : (en ? "Light" : "浅")}</span>
                      {raw.id === defaultLayout && <span className="shrink-0 rounded-full bg-brand/15 px-1.5 py-px text-[8.5px] font-semibold text-brand">{en ? "Default" : "默认"}</span>}
                    </span>
                    <span className="block truncate text-[9.5px] text-muted-foreground">{desc}</span>
                  </span>
                </button>
              )
            })}
          </div>
        </div>
      </aside>
    </>
  )
}
