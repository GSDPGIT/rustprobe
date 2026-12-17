import { savedNotice, showFailure, useDraft, useFormSave, useState } from "@/lib/editor"
import { choiceButton } from "@/components/QuickControls"
import { Button, Flow, Input } from "@/components/ui"
import { Modal } from "@/components/ui/ModalFrame"
import { Choice, SelectItem } from "@/components/ui/ChoiceMenu"
import { Download as ExportIcon, Upload as ImportIcon } from "lucide-react"
import { EditorForm, useFileChoice, fieldBody, OptionRow, TEXT_BOX } from "@/components/FieldKit"
import { api, buildSanitizedThemePreset, type ConfigField, configForm, configOverrides, configSections, configValues, fits, hasUnsafeCustomCss, isSafeWallpaperUrl, parseThemePresetImport } from "@/lib/controlClient"
import { downloadBlobFile } from "@/pages/shared/PagePrimitives"

const tabStyle = {
  base: "flex shrink-0 items-center gap-2 rounded-md px-3 py-1.5 text-left text-sm transition-colors",
  on: "bg-muted font-medium",
  off: "text-muted-foreground hover:bg-muted/60 hover:text-foreground",
}

export type ThemeItem = {
  name: string; short: string; description: string; version: string; author: string; url: string
  selected: boolean; builtin: boolean; config?: unknown; preview: boolean
}

type SwatchSpec = { id: string; name: string; colors: readonly [string, string, string] }
type SwatchTuple = readonly [string, string, string, string, string]

const SWATCHES: Record<string, readonly SwatchTuple[]> = {
  bento: [["p1", "极光靛蓝", "#f4f6fb", "#3b82f6", "#10b981"], ["p2", "奶油暖纸", "#f7f3eb", "#d97745", "#5a8f69"], ["p3", "翡翠森屿", "#eff7f3", "#059669", "#14b8a6"], ["p4", "曜石黑金", "#0d0d10", "#d4af37", "#f5d77f"], ["p5", "樱花绯红", "#fdf2f5", "#e11d48", "#fb7185"], ["p6", "暮光紫罗兰", "#f5f3ff", "#7c3aed", "#a78bfa"]],
  nezha: [["p1", "经典海蓝", "#f0f5fc", "#2563eb", "#38bdf8"], ["p2", "深海青碧", "#eef8f9", "#0891b2", "#2dd4bf"], ["p3", "丹霞琥珀", "#fdf6ee", "#d97706", "#f59e0b"], ["p4", "极夜石墨", "#14161a", "#64748b", "#94a3b8"], ["p5", "翠竹清风", "#f0f8f2", "#16a34a", "#4ade80"], ["p6", "玫瑰陶红", "#fcf2f3", "#be123c", "#f43f5e"]],
  komari: [["p1", "灵动天青", "#f0f9ff", "#0284c7", "#38bdf8"], ["p2", "薰衣草雾", "#f6f3ff", "#8b5cf6", "#c084fc"], ["p3", "蜜桃珊瑚", "#fff4f0", "#f97316", "#fb7185"], ["p4", "薄荷苏打", "#ecfdf5", "#10b981", "#34d399"], ["p5", "星夜靛紫", "#111322", "#6366f1", "#a855f7"], ["p6", "鎏金黑曜", "#12100e", "#eab308", "#f59e0b"]],
  terminal: [["p1", "矩阵磷绿", "#0d1512", "#22c55e", "#4ade80"], ["p2", "琥珀示波", "#14110b", "#f59e0b", "#fbbf24"], ["p3", "赛博霓虹青", "#0b1120", "#06b6d4", "#22d3ee"], ["p4", "告警赤红", "#170d0e", "#ef4444", "#fb7185"], ["p5", "冰川冷白", "#f1f5f9", "#0f172a", "#3b82f6"], ["p6", "德古拉紫", "#15121f", "#a855f7", "#f472b6"]],
  glass: [["p1", "琉璃极光", "#eef2ff", "#8b5cf6", "#06b6d4"], ["p2", "冰川晴空", "#ecfeff", "#0ea5e9", "#60a5fa"], ["p3", "晚霞珊瑚", "#fff1f2", "#f43f5e", "#fb923c"], ["p4", "幻彩紫晶", "#faf5ff", "#a855f7", "#ec4899"], ["p5", "碧海晴波", "#f0fdfa", "#14b8a6", "#38bdf8"], ["p6", "暗夜水银", "#101318", "#94a3b8", "#e2e8f0"]],
  editorial: [["p1", "纯粹黑白", "#fafafa", "#171717", "#525252"], ["p2", "瑞士国际红", "#faf9f7", "#dc2626", "#171717"], ["p3", "克莱因蓝", "#f7f9fc", "#1d4ed8", "#3b82f6"], ["p4", "橄榄纪事", "#f8f9f5", "#4d7c0f", "#65a30d"], ["p5", "焦糖复古", "#faf6f0", "#b45309", "#d97706"], ["p6", "午夜青灰", "#f4f6f8", "#334155", "#0284c7"]],
}
const NON_EMPTY_KEYS = new Set(["probe_placeholder_title", "probe_placeholder_label"])

const swatchLookup = (layout: string) => new Map<string, SwatchSpec>((SWATCHES[layout] ?? SWATCHES.bento).map(([id, name, a, b, c]) => [id, { id, name, colors: [a, b, c] }]))

function normalizeDefaults(fields: ConfigField[], src: Record<string, unknown>): Record<string, unknown> {
  const normalized = { ...src }
  for (const f of fields) if (NON_EMPTY_KEYS.has(f.key) && typeof normalized[f.key] === "string" && !(normalized[f.key] as string).trim()) normalized[f.key] = f.default
  return normalized
}

const PaletteSwatch = ({ spec }: { spec: SwatchSpec }) => (
  <span className="inline-flex items-center gap-2">
    <span className="inline-flex shrink-0 items-center gap-0.5" aria-hidden="true">{spec.colors.map((hex, i) => <span key={i} className="size-2.5 rounded-full border border-black/15 dark:border-white/20" style={{ backgroundColor: hex }} />)}</span>
    <span>{`${spec.id} · ${spec.name}`}</span></span>
)

export function ThemeSettingsDialog({ theme, saved, onClose }: { theme: ThemeItem; saved: Record<string, unknown>; onClose: () => void }) {
  const entries = configForm(theme.config)
  const fields = entries.filter((item): item is ConfigField => item.type !== "title")
  const sections = configSections(entries), wide = fields.length > 6, tabbed = wide && sections.length > 1
  const [sectionIdx, setSectionIdx] = useState(0)
  const { draft, set: patch, replace: setDraft } = useDraft(() => normalizeDefaults(fields, configValues(fields, saved)))
  const [baseline, setBaseline] = useState(saved)
  const presetFile = useFileChoice(".json,application/json")

  const titleOf = (f: ConfigField) => f.label || f.key
  const valueOf = (f: ConfigField) => (f.type !== "number" ? draft[f.key] : draft[f.key] === "" ? NaN : Number(draft[f.key]))
  const dirty = (f: ConfigField) => valueOf(f) !== f.default

  const palettes = theme.short === "default" ? swatchLookup(typeof draft.layout === "string" && draft.layout in SWATCHES ? draft.layout : "bento") : null

  function handleExport() {
    downloadBlobFile(`rustprobe-theme-${theme.short}.json`, JSON.stringify(buildSanitizedThemePreset(theme.short, fields, draft), null, 2), "application/json;charset=utf-8")
    savedNotice("已导出脱敏主题外观 JSON（不含任何密钥）")
  }
  function handleImport(file: File) {
    if (file.size > 64 * 1024) return void showFailure("配置文件体积超过 64 KiB 上限")
    file.text().then((raw) => {
      const parsed = parseThemePresetImport(raw, fields, draft)
      if (!parsed.ok) return void showFailure(parsed.error)
      setDraft(normalizeDefaults(fields, parsed.values))
      if (parsed.fullReset) setBaseline({})
      savedNotice(`已载入 ${parsed.appliedCount} 项外观配置${parsed.ignoredKeys.length > 0 ? `（已自动忽略 ${parsed.ignoredKeys.length} 个未声明字段）` : ""}，点击「保存」生效`)
    }).catch(() => showFailure("读取配置文件失败"))
  }

  const [saving, handleSave] = useFormSave(onClose, commit => {
    const bad = fields.find((f) => f.type === "number" && !fits(f, valueOf(f)))
    if (bad) {
      setSectionIdx(Math.max(0, sections.findIndex((sec) => sec.fields.includes(bad))))
      const bounds = bad.min !== undefined && bad.max !== undefined ? `${bad.min}–${bad.max} 之间的` : bad.min !== undefined ? `不小于 ${bad.min} 的` : bad.max !== undefined ? `不大于 ${bad.max} 的` : ""
      return `「${titleOf(bad)}」要填${bounds}数字`
    }
    const wallpaper = fields.find((f) => f.key === "wallpaper_url")
    if (wallpaper && typeof draft.wallpaper_url === "string" && !isSafeWallpaperUrl(draft.wallpaper_url)) {
      setSectionIdx(Math.max(0, sections.findIndex((sec) => sec.fields.includes(wallpaper))))
      return "壁纸 URL 不合法，仅允许 https:// 或站内 / 相对路径"
    }
    const cssField = fields.find((f) => f.key === "custom_css")
    if (cssField && typeof draft.custom_css === "string" && hasUnsafeCustomCss(draft.custom_css)) {
      setSectionIdx(Math.max(0, sections.findIndex((sec) => sec.fields.includes(cssField))))
      return "自定义 CSS 超出 16 KiB 上限或包含禁用规则（仅允许 https:// 与站内 / 路径）"
    }
    return commit(async () => {
      const cleaned = Object.fromEntries(fields.map((f) => {
        const v = valueOf(f)
        if (NON_EMPTY_KEYS.has(f.key) && typeof v === "string") return [f.key, v.trim() || f.default]
        return [f.key, v]
      }))
      const diff = configOverrides(fields, baseline, cleaned)
      await api(`/themes/${encodeURIComponent(theme.short)}/config`, { method: "PUT", body: JSON.stringify(diff) })
    }, "主题设置已保存，公开页刷新后生效")
  })

  function renderField(f: ConfigField) {
    if (f.type === "boolean") return <OptionRow key={f.key} title={titleOf(f)} hint={f.help} checked={Boolean(draft[f.key])} onChange={(v) => patch(f.key, v)} />
    const swMap = f.key === "palette" ? palettes : null, activeSw = swMap?.get(String(draft[f.key]))
    const isCss = f.key === "custom_css"
    const control = f.type === "text" ? (
      <textarea rows={isCss ? 8 : 4} spellCheck={isCss ? false : undefined} className={`${TEXT_BOX} ${isCss ? "font-mono text-xs" : "text-sm"}`}
        placeholder={isCss ? "/* 例如：自定义卡片圆角或字体\n.surface { border-radius: 14px; } */" : undefined} value={String(draft[f.key] ?? "")} onChange={(e) => patch(f.key, e.target.value)} />
    ) : f.type === "select" ? (
      <Choice
        display={activeSw ? <PaletteSwatch spec={activeSw} /> : undefined}
        value={String(draft[f.key] ?? "")}
        onValueChange={(v) => patch(f.key, v)}
      >
        {(f.options ?? []).map((opt) => { const sw = swMap?.get(opt.value); return <SelectItem key={opt.value} value={opt.value}>{sw ? <PaletteSwatch spec={sw} /> : opt.label || opt.value}</SelectItem> })}
      </Choice>
    ) : f.type === "number" ? (
      <Input type="number" required step={typeof f.step === "number" && f.step > 0 ? f.step : "any"} min={f.min} max={f.max} value={String(draft[f.key] ?? "")} onChange={(e) => patch(f.key, e.target.value)} />
    ) : <Input spellCheck={f.key === "wallpaper_url" ? false : undefined} value={String(draft[f.key] ?? "")} onChange={(e) => patch(f.key, e.target.value)} />
    return fieldBody({ label: titleOf(f), hint: f.help, className: wide && f.type === "text" ? "sm:col-span-2" : "" }, control, f.key)
  }

  return <Modal
      onClose={onClose}
      preventAutoFocus
      className={wide ? "flex h-[min(46rem,calc(100dvh-2rem))] flex-col overflow-hidden sm:max-w-4xl" : "sm:max-w-lg"}
      title={<>{theme.name} 设置</>}
    >
      <EditorForm className="flex min-h-0 flex-1 flex-col gap-4" onSubmit={handleSave}
        onClose={onClose} primary={<Button type="submit" disabled={saving}>保存</Button>}
        tools={<>
          <Button type="button" variant="ghost" size="sm" onClick={() => { setDraft(Object.fromEntries(fields.map((f) => [f.key, f.default]))); setBaseline({}) }}>{tabbed ? "全部恢复默认" : "恢复默认"}</Button>
          <Button type="button" variant="outline" size="sm" onClick={handleExport} title="导出脱敏外观配置 JSON（不含密码/密钥）"><ExportIcon className="size-3.5" /> 导出 JSON</Button>
          <Button type="button" variant="outline" size="sm" className="mr-auto" onClick={presetFile.open} title="导入主题外观 JSON 或 GitOps JSON"><ImportIcon className="size-3.5" /> 导入 JSON</Button>
          {presetFile.input(handleImport)}
        </>}>
        <Flow column align="stretch" gap={4} className="min-h-0 flex-1 sm:flex-row">
          {tabbed && (
            <nav className="flex shrink-0 gap-1 overflow-x-auto -mx-1 px-1 pb-1 sm:mx-0 sm:w-48 sm:flex-col sm:overflow-y-auto sm:px-0">
              {sections.map((sec, idx) => choiceButton(tabStyle, idx, idx === sectionIdx, () => setSectionIdx(idx),
                <>
                  <span className="whitespace-nowrap sm:whitespace-normal">{sec.label}</span>
                  {sec.fields.some(dirty) && <span className="ml-auto size-1.5 shrink-0 rounded-full bg-primary" title="有改动" />}
                </>, "tab"
              ))}</nav>
          )}
          <div className={`min-h-0 flex-1 ${wide ? "overflow-y-auto pr-1 [scrollbar-gutter:stable]" : ""}`}>
            <div className={`grid items-start gap-4 ${wide ? "sm:grid-cols-2" : ""}`}>
              {tabbed ? sections[sectionIdx].fields.map(renderField)
                : entries.map((entry, idx) => entry.type === "title"
                  ? <h3 key={`heading-${idx}`} className={`pt-2 text-sm font-semibold first:pt-0 ${wide ? "sm:col-span-2" : ""}`}>{entry.label}</h3>
                  : renderField(entry))}</div></div>
        </Flow>
      </EditorForm>
    </Modal>
}
