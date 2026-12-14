import { useEffect, useMemo, useRef, useState } from "preact/hooks"
import { resolveStudioSkin, STUDIO_SKINS, type LayoutId, type StudioSkinDef } from "@/lib/appearanceSchema"
import { EDITIONS } from "@/lib/collection"
import { IconPalette, IconX } from "@/components/Glyphs"
import { useI18n } from "@/lib/i18n"
import type { Density } from "../TelemetryCard"
import "./skinLibrary.css"

const editions = new Set<string>(EDITIONS.map(item => item.id))
const library = [...STUDIO_SKINS.filter(item => editions.has(item.id)), ...STUDIO_SKINS.filter(item => !editions.has(item.id))]
const groups = ["all", "multi", "wide"] as const
type Group = typeof groups[number]

function includesSkin(skin: StudioSkinDef, group: Group) {
  return group === "all" || (group === "wide") === (skin.gridMode === "grid-1")
}

const counts = groups.map(group => library.filter(item => includesSkin(item, group)).length)

function SampleTile({ skin }: { skin: StudioSkinDef }) {
  const [panel, ink, detail] = skin.swatch
  const wide = skin.gridMode === "grid-1"
  const round = skin.arch === "parallax" || skin.arch === "capsule-rings" || skin.arch === "linear-cycle-2col"
  return <svg aria-hidden="true" className="rp-miniature" viewBox="0 0 76 54" fill="none">
    <rect width="76" height="54" rx="9" fill={skin.pageBg} />
    <rect x="5" y="6" width="66" height="42" rx={skin.sharp ? 2 : 6} fill={panel} stroke={skin.border} />
    <circle cx="13" cy="14" r="2.5" fill={ink} />
    <path d="M20 14H39" stroke={skin.fg} stroke-width="2.5" stroke-linecap="round" />
    <rect x="51" y="12" width="13" height="4" rx="2" fill={detail} />
    {round ? [18, 38, 58].map((x, i) =>
      <g key={x}>
        <circle cx={x} cy="32" r="6" stroke={skin.trackBg} stroke-width="3" />
        <circle cx={x} cy="32" r="6" stroke={i === 1 ? detail : ink} stroke-width="3" stroke-dasharray={9 + i * 8 + " 40"} />
      </g>
    ) : wide ? [23, 31, 39].map((y, i) =>
      <path key={y} d={`M12 ${y}h13m5 0h${30 - i * 6}`} stroke={i === 1 ? detail : ink} stroke-width="3" />
    ) : skin.arch === "meridian" ? [19, 38, 57].map(x =>
      <path key={x} d={`M${x - 7} 35a7 7 0 0 1 14 0`} stroke={ink} stroke-width="3" />
    ) : skin.arch === "estuary" ?
      <path d="M11 33Q18 39 25 32T39 30T53 25T66 27" stroke={ink} stroke-width="2" />
    : [3, 7, 5, 9, 13, 6, 8, 12, 10, 17, 6, 12, 8, 4].map((v, i) =>
      <path key={i} d={`M${12+i*4} 39v-${v}`} stroke={i % 4 === 0 ? detail : ink} stroke-width="2.5" stroke-linecap={skin.sharp ? "butt" : "round"} />
    )}
  </svg>
}

export function SkinDrawerTrigger({ activeLayout, open, onToggle }: { activeLayout: LayoutId; open: boolean; onToggle: () => void }) {
  const { lang, t } = useI18n()
  const skin = resolveStudioSkin(activeLayout, false) ?? STUDIO_SKINS[0]
  const name = lang.startsWith("en") ? skin.nameEn : skin.shortName
  return <button type="button" className="rp-chooser" title={t("skinTitle") + " · " + name}
    aria-label={t("skinTitle")} aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? "skin-library" : undefined} onClick={onToggle}>
    <IconPalette className="size-3.5" />
    <span aria-hidden="true" className="rp-chip-pair"><i /><i /></span>
  </button>
}

type DrawerProps = {
  open: boolean
  setOpen: (value: boolean) => void
  activeLayout: LayoutId
  defaultLayout: LayoutId
  isDark: boolean
  isCustom: boolean
  onSelectLayout: (layout: LayoutId) => void
  density: Density
  onDensity: (density: Density) => void
  onReset: () => void
}

export function SkinDrawerPanel(props: DrawerProps) {
  const { open, setOpen, activeLayout, defaultLayout, isDark, isCustom, onSelectLayout, onReset } = props
  const { lang, t } = useI18n()
  const en = lang.startsWith("en"), ja = lang.startsWith("ja")
  const label = (zh: string, english: string, japanese: string) => en ? english : ja ? japanese : zh
  const [filter, setFilter] = useState<Group>("all")
  const [query, setQuery] = useState("")
  const panel = useRef<HTMLElement>(null)
  const current = resolveStudioSkin(activeLayout, isDark) ?? STUDIO_SKINS[0]
  const choices = useMemo(() => {
    const term = query.trim().toLowerCase()
    return library.filter(item => includesSkin(item, filter) &&
      [item.id, item.name, item.shortName, item.nameEn, item.group, item.desc, item.descEn]
        .some(field => field.toLowerCase().includes(term)))
  }, [filter, query])

  useEffect(() => {
    const drawer = panel.current
    if (!open || !drawer) return
    const origin = document.activeElement
    const previousOverflow = document.body.style.overflow
    document.body.style.overflow = "hidden"
    drawer.focus({ preventScroll: true })
    function keyAction(event: KeyboardEvent) {
      if (event.key === "Escape") setOpen(false)
      if (event.key !== "Tab" || !drawer) return
      const controls = drawer.querySelectorAll<HTMLElement>("button:not(:disabled),input")
      const first = controls[0], last = controls[controls.length - 1]
      const at = document.activeElement
      if ((event.shiftKey && (at === first || at === drawer)) || (!event.shiftKey && at === last)) {
        event.preventDefault()
        ;(event.shiftKey ? last : first)?.focus()
      }
    }
    document.addEventListener("keydown", keyAction)
    return () => {
      document.removeEventListener("keydown", keyAction)
      document.body.style.overflow = previousOverflow
      if (origin instanceof HTMLElement) origin.focus({ preventScroll: true })
    }
  }, [open, setOpen])

  if (!open) return null
  const cycle = (step: number) => {
    const pool = choices.length ? choices : library
    const index = pool.findIndex(item => item.id === current.id)
    const next = index < 0 ? (step < 0 ? pool.length - 1 : 0) : (index + step + pool.length) % pool.length
    onSelectLayout(pool[next].id)
  }
  const labels = [label("全部", "All", "すべて"), label("多列", "Grid", "グリッド"), label("宽行", "Wide", "ワイド")]
  const hint = label("搜索皮肤名称或风格…", "Search theme name or layout…", "テーマ名・スタイルを検索…")

  return <>
    <div className="rp-library-scrim" aria-hidden="true" onClick={() => setOpen(false)} />
    <aside className="rp-library" id="skin-library" ref={panel} tabIndex={-1} role="dialog" aria-modal="true"
      aria-label={label("右侧精选皮肤切换栏", "Curated Theme Switcher", "テーマを選ぶ")}>
      <header>
        <div>
          <small>RustProbe / {label("外观", "Appearance", "外観")}</small>
          <h2>{label("皮肤库", "Themes", "テーマ")} <span>{library.length}</span></h2>
        </div>
        <button type="button" aria-label={label("收起皮肤栏", "Close theme drawer", "閉じる")} onClick={() => setOpen(false)}>
          <IconX className="size-4" />
        </button>
      </header>
      <div className="rp-active-skin">
        <SampleTile skin={current} />
        <div>
          <small>{label("当前皮肤", "Current", "適用中")}</small>
          <strong>{en ? current.nameEn : current.shortName}</strong>
        </div>
        <button type="button" title={label("上一套皮肤", "Previous theme", "前のテーマ")} onClick={() => cycle(-1)}>←</button>
        <button type="button" title={label("下一套皮肤", "Next theme", "次のテーマ")} onClick={() => cycle(1)}>→</button>
      </div>
      <div className="rp-density" role="group" aria-label={label("卡片密度", "Card density", "カード密度")}>
        <span>{label("卡片密度", "Density", "密度")}</span>
        {(["comfortable", "standard", "compact"] as const).map((mode, i) =>
          <button type="button" key={mode} data-spacing={mode} aria-pressed={props.density === mode}
            onClick={() => props.onDensity(mode)}>
            {[label("舒适", "Roomy", "ゆったり"), label("标准", "Normal", "標準"), label("紧凑", "Dense", "コンパクト")][i]}
          </button>
        )}
      </div>
      <div className="rp-library-tools">
        <input type="search" value={query} aria-label={hint} placeholder={hint}
          onInput={event => setQuery(event.currentTarget.value)} />
        <div>
          {groups.map((key, i) => <button key={key} type="button" aria-pressed={filter === key}
            onClick={() => setFilter(key)}>{labels[i]} <span>{counts[i]}</span></button>)}
        </div>
      </div>
      <div className="rp-library-list">
        {choices.map(item => {
          const preview = resolveStudioSkin(item.id, item.defaultDark) ?? item
          const name = en ? item.nameEn : item.shortName
          const description = en ? item.descEn : item.desc
          return <button type="button" key={item.id} className="rp-option" title={name + " · " + description}
            aria-pressed={current.id === item.id} data-choice={item.id} onClick={() => { onSelectLayout(item.id); setOpen(false) }}>
            <SampleTile skin={preview} />
            <span className="rp-option-copy">
              <strong>{name}
                {item.id === defaultLayout && <em>{label("默认", "Default", "既定")}</em>}
                {editions.has(item.id) && <em>{label("新", "New", "新着")}</em>}
              </strong>
              <small>{description}</small>
            </span>
            <span className="rp-option-mark">{current.id === item.id ? "✓" : item.defaultDark ? "◐" : "○"}</span>
          </button>
        })}
        {!choices.length && <p role="status">{label("没有匹配的皮肤", "No matching themes", "該当するテーマはありません")}</p>}
      </div>
      {isCustom && <button type="button" className="rp-reset" onClick={onReset}>{t("skinReset")}</button>}
    </aside>
  </>
}
