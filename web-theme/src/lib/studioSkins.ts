import { EDITIONS, type EditionStyle, type EditionId } from "./collection"

export type StudioSkinId = EditionId | "s317" | "s06" | "s43" | "s256" | "s684" | "s788" | "s29" | "s94" | "s356" | "s374" | "s396" | "s495" | "s516" | "s537"

export type StudioArch =
  | EditionStyle
  | "capsule-rings"
  | "capsule-bars"
  | "compact-4col"
  | "segmented-16"
  | "linear-cycle-2col"
  | "mclaren-mono-2col"
  | "blade-wide"
  | "terminal-hud"
  | "raycast-2col"
  | "tailscale-wide"
  | "flighty-pass"
  | "border-beam-2col"

export type StudioTelMode = "m1" | "m2" | "m4" | "m5" | "m7"
export type StudioGridMode = "grid-1" | "grid-2" | "grid-3" | "grid-4" | "grid-hairline"

export type StudioSkinPalette = {
  pageBg: string; bgCss: string; cardBg: string; cardSolid: string; subBg: string
  border: string; rowBorder: string; trackBg: string; topHighlight: string | null
  fg: string; muted: string; accent: string; barTopRgb: string; barBotRgb: string
  glowRgb: string | null; okHex: string; okRgb: string; offHex: string; offRgb: string
  slaHex: string; slaRgb: string; swatch: [string, string, string]
}

export type StudioSkinDef = StudioSkinPalette & {
  id: StudioSkinId; num: string; name: string; shortName: string; nameEn: string
  group: string; desc: string; descEn: string; arch: StudioArch; telMode: StudioTelMode
  gridMode: StudioGridMode; dark: boolean; defaultDark: boolean; sharp: boolean
  glass: boolean; pillNav: boolean; lightPalette: StudioSkinPalette; darkPalette: StudioSkinPalette
}

// A preset must supply every field not covered by its own light or dark base.
type PaletteDelta<Base extends Partial<StudioSkinPalette>> =
  Omit<StudioSkinPalette, keyof Base> & Partial<StudioSkinPalette>

type SkinPreset = {
  id: StudioSkinId; num: string; name: string; shortName: string; nameEn?: string
  group: string; desc: string; descEn?: string; arch: StudioArch; telMode: StudioTelMode
  gridMode: StudioGridMode; defaultDark?: boolean; sharp: boolean; glass: boolean; pillNav: boolean
  light: PaletteDelta<typeof LIGHT_BASE>
  dark: PaletteDelta<typeof DARK_BASE>
}

const LIGHT_BASE = {
  "cardBg": "#ffffff",
  "cardSolid": "#ffffff",
  "subBg": "#f3f5f9",
  "border": "rgba(15,23,42,0.085)",
  "rowBorder": "rgba(15,23,42,0.075)",
  "topHighlight": "rgba(255,255,255,0.96)",
  "fg": "#0f172a",
  "muted": "#5f6c80",
  "accent": "#334155",
  "barTopRgb": "51,65,85",
  "barBotRgb": "56,189,248",
  "glowRgb": null,
  "okHex": "#059669",
  "okRgb": "5,150,105",
  "offHex": "#e11d48",
  "offRgb": "225,29,72",
  "slaHex": "#059669",
  "slaRgb": "5,150,105"
} satisfies Partial<StudioSkinPalette>

const DARK_BASE = {
  "subBg": "rgba(255,255,255,0.04)",
  "border": "rgba(255,255,255,0.11)",
  "rowBorder": "rgba(255,255,255,0.075)",
  "trackBg": "rgba(255,255,255,0.095)",
  "topHighlight": "rgba(255,255,255,0.16)",
  "fg": "#f1f5f9",
  "accent": "#e2e8f0",
  "barTopRgb": "56,189,248",
  "barBotRgb": "148,163,184",
  "glowRgb": "226,232,240",
  "okHex": "#34d399",
  "okRgb": "52,211,153",
  "offHex": "#fb7185",
  "offRgb": "251,113,133",
  "slaHex": "#34d399",
  "slaRgb": "52,211,153"
} satisfies Partial<StudioSkinPalette>

function hydrateSkin(preset: SkinPreset): StudioSkinDef {
  const lightPalette = { ...LIGHT_BASE, ...preset.light }
  const darkPalette = { ...DARK_BASE, ...preset.dark }
  return {
    id: preset.id,
    num: preset.num,
    name: preset.name,
    shortName: preset.shortName,
    nameEn: preset.nameEn ?? preset.shortName,
    group: preset.group,
    desc: preset.desc,
    descEn: preset.descEn ?? preset.desc,
    arch: preset.arch,
    telMode: preset.telMode,
    gridMode: preset.gridMode,
    dark: false,
    defaultDark: Boolean(preset.defaultDark),
    sharp: preset.sharp,
    glass: preset.glass,
    pillNav: preset.pillNav,
    ...lightPalette,
    lightPalette,
    darkPalette,
  }
}

const SKIN_PRESETS: readonly SkinPreset[] = [
  {
    id: "s317", num: "默认", name: "精密刻度", shortName: "精密刻度", group: "三列卡片", desc: "3列16段精密刻度槽 · 冷静钴蓝工程排版", arch: "segmented-16", telMode: "m1", gridMode: "grid-3", sharp: true, glass: false, pillNav: false, nameEn: "Precision Scale", descEn: "3-col 16-segment precision ticks · cobalt engineering grid",
    light: { pageBg: "#f1f6fb", bgCss: "radial-gradient(circle at 15% 0%, rgba(2,132,199,0.09), transparent 46%), linear-gradient(180deg, #f3f7fc 0%, #ebf1f8 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafdff 100%)", subBg: "#f1f6fb", border: "rgba(12,74,110,0.11)", rowBorder: "rgba(12,74,110,0.08)", trackBg: "#dde8f3", fg: "#0c2038", muted: "#546e8a", accent: "#0369a1", barTopRgb: "3,105,161", slaHex: "#0284c7", slaRgb: "2,132,199", swatch: ["#f3f7fc", "#0369a1", "#38bdf8"] },
    dark: { pageBg: "#0a111a", bgCss: "radial-gradient(circle at 15% 0%, rgba(56,189,248,0.12), transparent 46%), linear-gradient(180deg, #0d1520 0%, #080d14 100%)", cardBg: "linear-gradient(180deg, #121c29 0%, #0d1520 100%)", cardSolid: "#101925", subBg: "rgba(56,189,248,0.06)", border: "rgba(56,189,248,0.16)", rowBorder: "rgba(148,163,184,0.10)", trackBg: "rgba(56,189,248,0.13)", topHighlight: "rgba(186,230,253,0.16)", fg: "#e8f2fc", muted: "#87a0bc", accent: "#38bdf8", barBotRgb: "14,165,233", glowRgb: "56,189,248", slaHex: "#38bdf8", slaRgb: "56,189,248", swatch: ["#0d1520", "#38bdf8", "#34d399"] },
  },
  {
    id: "s06", num: "圆环", name: "冰川琉璃", shortName: "冰川琉璃", group: "三列卡片", desc: "3列四圆环仪表胶囊 · 均衡留白卡片", arch: "capsule-rings", telMode: "m4", gridMode: "grid-3", sharp: false, glass: false, pillNav: false, nameEn: "Glacier Glass", descEn: "3-col 4-ring telemetry gauges · balanced clean cards",
    light: { pageBg: "#f3f6fb", bgCss: "linear-gradient(180deg, #f3f6fb 0%, #eef2f8 100%)", subBg: "#f6f8fc", trackBg: "#e2e8f0", topHighlight: null, muted: "#64748b", accent: "#0284c7", barTopRgb: "2,132,199", barBotRgb: "16,185,129", okRgb: "16,185,129", slaHex: "#10b981", slaRgb: "16,185,129", swatch: ["#f3f6fb", "#0284c7", "#10b981"] },
    dark: { pageBg: "#0b1018", bgCss: "radial-gradient(circle at 20% 0%, rgba(14,165,233,0.10), transparent 48%), linear-gradient(180deg, #0e141f 0%, #090d14 100%)", cardBg: "linear-gradient(180deg, #141c29 0%, #101621 100%)", cardSolid: "#121925", subBg: "rgba(255,255,255,0.045)", border: "rgba(148,163,184,0.14)", rowBorder: "rgba(148,163,184,0.09)", trackBg: "rgba(255,255,255,0.10)", topHighlight: "rgba(255,255,255,0.10)", muted: "#94a3b8", accent: "#38bdf8", barBotRgb: "52,211,153", glowRgb: "56,189,248", swatch: ["#0e141f", "#38bdf8", "#34d399"] },
  },
  {
    id: "s43", num: "光刃", name: "雾蓝微光 · 三列横条光刃", shortName: "雾蓝微光 · 横条光刃", group: "三列卡片", desc: "3列柔和微光横条 · 精细蓝刃进度展示", arch: "capsule-bars", telMode: "m2", gridMode: "grid-3", sharp: false, glass: false, pillNav: false,
    light: { pageBg: "#eef4fb", bgCss: "radial-gradient(circle at 22% 0%, rgba(59,130,246,0.10), transparent 48%), linear-gradient(180deg, #f2f7fd 0%, #eaf1fa 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fbfdff 100%)", subBg: "#f2f6fc", border: "rgba(30,64,175,0.10)", rowBorder: "rgba(30,64,175,0.075)", trackBg: "#e2eaf6", topHighlight: "rgba(255,255,255,0.95)", muted: "#5b6b82", accent: "#2563eb", barTopRgb: "37,99,235", slaHex: "#0ea5e9", slaRgb: "14,165,233", swatch: ["#f2f7fd", "#2563eb", "#38bdf8"] },
    dark: { pageBg: "#0b101b", bgCss: "radial-gradient(circle at 22% 0%, rgba(96,165,250,0.13), transparent 48%), linear-gradient(180deg, #0f1625 0%, #090d17 100%)", cardBg: "linear-gradient(180deg, #141d30 0%, #101726 100%)", cardSolid: "#121a2b", subBg: "rgba(96,165,250,0.06)", border: "rgba(96,165,250,0.16)", rowBorder: "rgba(148,163,184,0.09)", trackBg: "rgba(96,165,250,0.12)", topHighlight: "rgba(191,219,254,0.14)", fg: "#eff6ff", muted: "#8ea4c4", accent: "#60a5fa", barTopRgb: "96,165,250", barBotRgb: "56,189,248", glowRgb: "96,165,250", slaHex: "#60a5fa", slaRgb: "96,165,250", swatch: ["#0f1625", "#60a5fa", "#38bdf8"] },
  },
  {
    id: "s256", num: "四列", name: "冰川紧凑", shortName: "冰川紧凑", group: "四列高密度", desc: "4列高密度一屏全览 · 适配 20+ 节点集群", arch: "compact-4col", telMode: "m5", gridMode: "grid-4", sharp: false, glass: false, pillNav: false, nameEn: "Glacier Compact", descEn: "4-col dense overview · built for 20+ server fleets",
    light: { pageBg: "#f2f5fa", bgCss: "radial-gradient(circle at 80% 0%, rgba(14,165,233,0.09), transparent 44%), linear-gradient(180deg, #f5f8fc 0%, #eef2f8 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafcff 100%)", subBg: "#f3f6fb", rowBorder: "rgba(15,23,42,0.07)", trackBg: "#e2e8f0", topHighlight: "rgba(255,255,255,0.95)", muted: "#5f6e84", accent: "#0284c7", barTopRgb: "2,132,199", slaHex: "#10b981", slaRgb: "16,185,129", swatch: ["#f5f8fc", "#0284c7", "#10b981"] },
    dark: { pageBg: "#0b0f17", bgCss: "radial-gradient(circle at 80% 0%, rgba(56,189,248,0.10), transparent 44%), linear-gradient(180deg, #0f141e 0%, #090d14 100%)", cardBg: "linear-gradient(180deg, #151c28 0%, #111722 100%)", cardSolid: "#131a25", border: "rgba(148,163,184,0.13)", rowBorder: "rgba(148,163,184,0.08)", topHighlight: "rgba(255,255,255,0.11)", muted: "#8d9bb0", accent: "#38bdf8", barBotRgb: "52,211,153", glowRgb: "56,189,248", swatch: ["#0f141e", "#38bdf8", "#34d399"] },
  },
  {
    id: "s684", num: "周期", name: "Linear 周期环 · 舒展双列", shortName: "Linear 周期环 · 双列", group: "双列卡片", desc: "2列舒展留白周期环 · 细银刻线与克制节奏", arch: "linear-cycle-2col", telMode: "m5", gridMode: "grid-2", sharp: false, glass: false, pillNav: false,
    light: { pageBg: "#f5f6f9", bgCss: "radial-gradient(circle at 78% 0%, rgba(2,132,199,0.07), transparent 45%), linear-gradient(180deg, #f7f8fb 0%, #f0f2f7 100%)", subBg: "#f5f7fa", rowBorder: "rgba(15,23,42,0.07)", trackBg: "#e5e9f0", topHighlight: "rgba(255,255,255,0.98)", fg: "#111827", muted: "#64748b", accent: "#0369a1", barTopRgb: "3,105,161", swatch: ["#f7f8fb", "#0369a1", "#10b981"] },
    dark: { pageBg: "#0d0f14", bgCss: "radial-gradient(circle at 78% 0%, rgba(56,189,248,0.09), transparent 45%), linear-gradient(180deg, #10131a 0%, #0b0d12 100%)", cardBg: "linear-gradient(180deg, #161a24 0%, #12151e 100%)", cardSolid: "#141821", border: "rgba(255,255,255,0.095)", rowBorder: "rgba(255,255,255,0.07)", trackBg: "rgba(255,255,255,0.09)", topHighlight: "rgba(255,255,255,0.12)", fg: "#f3f5f8", muted: "#8f98a9", accent: "#7dd3fc", barTopRgb: "125,211,252", barBotRgb: "56,189,248", glowRgb: "125,211,252", swatch: ["#10131a", "#7dd3fc", "#34d399"] },
  },
  {
    id: "s788", num: "M4", name: "Silicon M4", shortName: "Silicon M4", group: "双列卡片", desc: "22px 芯片倒角 · 硅片微点阵与钛金属指标格", arch: "mclaren-mono-2col", telMode: "m2", gridMode: "grid-2", sharp: false, glass: true, pillNav: true, descEn: "22px anodized bevel · wafer dot-grid & titanium KPIs",
    light: { pageBg: "#eef0f4", bgCss: "radial-gradient(65% 42% at 22% -4%, rgba(0,113,227,0.10), transparent 62%), radial-gradient(50% 38% at 84% 4%, rgba(5,150,105,0.06), transparent 60%), linear-gradient(180deg, #f2f4f8 0%, #eaedf3 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #f8f9fc 100%)", trackBg: "rgba(15,23,42,0.085)", topHighlight: "rgba(255,255,255,0.98)", fg: "#141519", muted: "#5b6170", accent: "#0071e3", barTopRgb: "0,113,227", slaHex: "#0071e3", slaRgb: "0,113,227", swatch: ["#eef0f4", "#0071e3", "#141519"] },
    dark: { pageBg: "#000000", bgCss: "radial-gradient(65% 42% at 22% -4%, rgba(94,156,255,0.15), transparent 62%), radial-gradient(50% 38% at 84% 4%, rgba(48,209,88,0.08), transparent 60%), #000000", cardBg: "linear-gradient(180deg, #111319 0%, #0b0c10 100%)", cardSolid: "#0c0d11", subBg: "#151821", border: "rgba(255,255,255,0.105)", rowBorder: "rgba(255,255,255,0.08)", trackBg: "rgba(255,255,255,0.10)", topHighlight: "rgba(255,255,255,0.22)", fg: "#f5f5f7", muted: "#9aa0ae", accent: "#5e9cff", barTopRgb: "94,156,255", barBotRgb: "48,209,88", glowRgb: "94,156,255", okHex: "#30d158", okRgb: "48,209,88", offHex: "#ff453a", offRgb: "255,69,58", slaHex: "#5e9cff", slaRgb: "94,156,255", swatch: ["#000000", "#5e9cff", "#30d158"] },
  },
  {
    id: "s29", num: "锐刃", name: "激光锐刃 · 极简高对比双列", shortName: "激光锐刃 · 双列", group: "双列卡片", desc: "2列锐角高对比排版 · 细激光指针与微高光顶边", arch: "blade-wide", telMode: "m7", gridMode: "grid-2", sharp: true, glass: false, pillNav: false,
    light: { pageBg: "#f5f5f4", bgCss: "linear-gradient(180deg, #f7f7f6 0%, #f0f0ee 100%)", subBg: "#f4f4f3", border: "rgba(24,24,27,0.12)", rowBorder: "rgba(24,24,27,0.08)", trackBg: "#e4e4e7", fg: "#18181b", muted: "#64646c", accent: "#18181b", barTopRgb: "24,24,27", barBotRgb: "113,113,122", slaHex: "#18181b", slaRgb: "24,24,27", swatch: ["#f7f7f6", "#18181b", "#059669"] },
    dark: { pageBg: "#040507", bgCss: "radial-gradient(circle at 50% 0%, #11131a 0%, #040507 62%)", cardBg: "linear-gradient(180deg, #0d0f14 0%, #08090d 100%)", cardSolid: "#0a0b0f", topHighlight: "rgba(255,255,255,0.20)", fg: "#f4f6fa", muted: "#8b92a1", barTopRgb: "241,245,249", slaHex: "#e2e8f0", slaRgb: "226,232,240", swatch: ["#040507", "#e2e8f0", "#34d399"] },
  },
  {
    id: "s94", num: "终端", name: "Matrix 终端", shortName: "Matrix 终端", group: "三列卡片", desc: "3列单色极客终端 HUD · 等宽网格与光柱指标", arch: "terminal-hud", telMode: "m2", gridMode: "grid-3", sharp: true, glass: false, pillNav: false, nameEn: "Matrix Terminal", descEn: "3-col monochrome geek HUD · monospace grid & laser bars", defaultDark: true,
    light: { pageBg: "#f2f4f7", bgCss: "linear-gradient(180deg, #f5f7fa 0%, #eaedf2 100%)", subBg: "#f1f4f8", border: "rgba(15,23,42,0.13)", rowBorder: "rgba(15,23,42,0.085)", trackBg: "#e1e6ee", topHighlight: "rgba(255,255,255,0.92)", muted: "#526074", accent: "#1e293b", barTopRgb: "30,41,59", barBotRgb: "100,116,139", slaHex: "#334155", slaRgb: "51,65,85", swatch: ["#f5f7fa", "#1e293b", "#64748b"] },
    dark: { pageBg: "#07090d", bgCss: "radial-gradient(circle at 25% 0%, #131722 0%, #07090d 66%)", cardBg: "linear-gradient(180deg, #10131a 0%, #0a0c11 100%)", cardSolid: "#0d1016", subBg: "rgba(255,255,255,0.048)", border: "rgba(255,255,255,0.13)", rowBorder: "rgba(255,255,255,0.085)", fg: "#f4f7fb", muted: "#94a0b4", barTopRgb: "241,245,249", slaHex: "#e2e8f0", slaRgb: "226,232,240", swatch: ["#07090d", "#e2e8f0", "#94a0b4"] },
  },
  {
    id: "s356", num: "分舱", name: "钛银分舱", shortName: "钛银分舱", group: "双列卡片", desc: "2列舒展左右分舱横卡 · 左侧汇总配右侧光刃", arch: "raycast-2col", telMode: "m2", gridMode: "grid-2", sharp: false, glass: false, pillNav: false, nameEn: "Titanium Split", descEn: "2-col split-deck cards · summary rail + live telemetry", defaultDark: true,
    light: { pageBg: "#f2f4f8", bgCss: "radial-gradient(circle at 20% 0%, rgba(100,116,139,0.09), transparent 46%), linear-gradient(180deg, #f5f7fa 0%, #eceff5 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafbfd 100%)", border: "rgba(15,23,42,0.095)", rowBorder: "rgba(15,23,42,0.07)", trackBg: "#e2e7f0", topHighlight: "rgba(255,255,255,0.95)", fg: "#111827", barBotRgb: "14,165,233", swatch: ["#f5f7fa", "#334155", "#0ea5e9"] },
    dark: { pageBg: "#0b0e14", bgCss: "radial-gradient(circle at 20% 0%, rgba(125,211,252,0.11), transparent 46%), linear-gradient(180deg, #10141d 0%, #090c11 100%)", cardBg: "linear-gradient(180deg, #171b26 0%, #11151e 100%)", cardSolid: "#141822", subBg: "rgba(255,255,255,0.048)", topHighlight: "rgba(255,255,255,0.14)", fg: "#f4f7fb", muted: "#95a1b4", accent: "#cbd5e1", barTopRgb: "226,232,240", barBotRgb: "125,211,252", glowRgb: "203,213,225", swatch: ["#10141d", "#cbd5e1", "#7dd3fc"] },
  },
  {
    id: "s374", num: "宽行", name: "石墨宽行", shortName: "石墨宽行", group: "单列宽行", desc: "1列呼吸感宽行布局 · 四格指标与实时曲线", arch: "tailscale-wide", telMode: "m5", gridMode: "grid-1", sharp: false, glass: false, pillNav: false, nameEn: "Graphite Wide", descEn: "1-col breathable wide rows · 4-cell metrics & sparklines", defaultDark: true,
    light: { pageBg: "#f3f5f8", bgCss: "radial-gradient(circle at 75% 0%, rgba(100,116,139,0.08), transparent 48%), linear-gradient(180deg, #f6f7fa 0%, #eef1f6 100%)", subBg: "#f4f6f9", border: "rgba(15,23,42,0.09)", rowBorder: "rgba(15,23,42,0.07)", trackBg: "#e3e8f0", barBotRgb: "100,116,139", swatch: ["#f6f7fa", "#334155", "#059669"] },
    dark: { pageBg: "#0c0f15", bgCss: "radial-gradient(circle at 75% 0%, rgba(148,163,184,0.11), transparent 48%), linear-gradient(180deg, #11151e 0%, #0a0d13 100%)", cardBg: "linear-gradient(180deg, #171c26 0%, #121620 100%)", cardSolid: "#151923", subBg: "rgba(255,255,255,0.048)", topHighlight: "rgba(255,255,255,0.13)", fg: "#f4f7fb", muted: "#95a1b4", accent: "#cbd5e1", barTopRgb: "226,232,240", glowRgb: "203,213,225", swatch: ["#11151e", "#e2e8f0", "#34d399"] },
  },
  {
    id: "s396", num: "报头", name: "极客报头 · 锐角杂志宽行", shortName: "极客报头 · 杂志宽行", group: "单列宽行", desc: "1列锐角杂志报头宽行 · 硬朗左脊与激光刻度", arch: "tailscale-wide", telMode: "m2", gridMode: "grid-1", sharp: true, glass: false, pillNav: false,
    light: { pageBg: "#f5f5f3", bgCss: "linear-gradient(180deg, #f8f8f6 0%, #efefec 100%)", subBg: "#f4f4f2", border: "rgba(24,24,27,0.12)", rowBorder: "rgba(24,24,27,0.08)", trackBg: "#e4e4e7", topHighlight: "rgba(255,255,255,0.95)", fg: "#18181b", muted: "#62626a", accent: "#18181b", barTopRgb: "24,24,27", barBotRgb: "113,113,122", slaHex: "#18181b", slaRgb: "24,24,27", swatch: ["#f8f8f6", "#18181b", "#059669"] },
    dark: { pageBg: "#06070a", bgCss: "radial-gradient(circle at 25% 0%, #12141c 0%, #06070a 64%)", cardBg: "linear-gradient(180deg, #0f1117 0%, #0b0d12 100%)", cardSolid: "#0d0f14", trackBg: "rgba(255,255,255,0.09)", fg: "#f8fafc", muted: "#8c95a6", accent: "#f1f5f9", barTopRgb: "248,250,252", glowRgb: "248,250,252", slaHex: "#f1f5f9", slaRgb: "241,245,249", swatch: ["#06070a", "#f8fafc", "#34d399"] },
  },
  {
    id: "s495", num: "导轨", name: "铂银导轨 · 冰蓝左脊宽行", shortName: "铂银导轨 · 左脊宽行", group: "单列宽行", desc: "1列冰蓝微光左导轨 · 信息齐整均衡排布", arch: "tailscale-wide", telMode: "m2", gridMode: "grid-1", sharp: false, glass: false, pillNav: false,
    light: { pageBg: "#f1f5fa", bgCss: "radial-gradient(circle at 22% 0%, rgba(59,130,246,0.09), transparent 46%), linear-gradient(180deg, #f4f7fc 0%, #ebf0f7 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafcff 100%)", subBg: "#f1f5fb", border: "rgba(30,64,175,0.11)", trackBg: "#dfe8f4", muted: "#596a82", accent: "#2563eb", barTopRgb: "37,99,235", barBotRgb: "96,165,250", swatch: ["#f4f7fc", "#2563eb", "#059669"] },
    dark: { pageBg: "#0e1117", bgCss: "radial-gradient(circle at 22% 0%, rgba(147,197,253,0.10), transparent 46%), linear-gradient(180deg, #11151d 0%, #0c0f15 100%)", cardBg: "linear-gradient(180deg, #171c26 0%, #131720 100%)", cardSolid: "#151a23", subBg: "rgba(255,255,255,0.042)", border: "rgba(148,163,184,0.15)", trackBg: "rgba(255,255,255,0.09)", topHighlight: "rgba(255,255,255,0.13)", muted: "#909cb0", accent: "#93c5fd", barTopRgb: "147,197,253", barBotRgb: "226,232,240", glowRgb: "147,197,253", swatch: ["#11151d", "#93c5fd", "#e2e8f0"] },
  },
  {
    id: "s516", num: "航电", name: "Flighty 航电", shortName: "Flighty 航电", group: "三列卡片", desc: "3列实切圆孔登机牌 · 虚线撕票与航空仪表感", arch: "flighty-pass", telMode: "m2", gridMode: "grid-3", sharp: false, glass: false, pillNav: false, nameEn: "Flighty Avionics", descEn: "3-col cut-notch boarding pass · aviation instrument panel", defaultDark: true,
    light: { pageBg: "#f2f4f7", bgCss: "radial-gradient(circle at 24% 0%, rgba(15,23,42,0.06), transparent 46%), linear-gradient(180deg, #f5f7fa 0%, #eceff4 100%)", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafbfd 100%)", border: "rgba(15,23,42,0.105)", rowBorder: "rgba(15,23,42,0.08)", trackBg: "#e2e7ef", muted: "#5b677a", accent: "#0f172a", barTopRgb: "15,23,42", barBotRgb: "2,132,199", swatch: ["#f5f7fa", "#0f172a", "#059669"] },
    dark: { pageBg: "#0a0c11", bgCss: "radial-gradient(circle at 24% 0%, rgba(148,163,184,0.10), transparent 46%), linear-gradient(180deg, #0d1017 0%, #090b10 100%)", cardBg: "linear-gradient(180deg, #161923 0%, #11141c 100%)", cardSolid: "#141720", subBg: "rgba(255,255,255,0.045)", border: "rgba(255,255,255,0.105)", topHighlight: "rgba(255,255,255,0.14)", fg: "#f8fafc", muted: "#919bad", barTopRgb: "226,232,240", barBotRgb: "125,211,252", swatch: ["#0d1017", "#e2e8f0", "#34d399"] },
  },
  {
    id: "s537", num: "光边", name: "Linear 光边 · 铂金细轨双列", shortName: "Linear 铂金光边", group: "双列卡片", desc: "2列1px金属斜射光边 · 细轨秩序与宽裕留白", arch: "border-beam-2col", telMode: "m2", gridMode: "grid-2", sharp: false, glass: false, pillNav: false,
    light: { pageBg: "#f3f5f9", bgCss: "radial-gradient(circle at 20% 0%, rgba(100,116,139,0.09), transparent 44%), radial-gradient(circle at 80% 0%, rgba(56,189,248,0.08), transparent 44%), #f5f7fb", cardBg: "linear-gradient(180deg, #ffffff 0%, #fafbfd 100%)", subBg: "#f2f5fa", border: "rgba(15,23,42,0.105)", trackBg: "#e3e8f0", barBotRgb: "100,116,139", swatch: ["#f5f7fb", "#334155", "#059669"] },
    dark: { pageBg: "#08090d", bgCss: "radial-gradient(circle at 20% 0%, rgba(148,163,184,0.10), transparent 44%), radial-gradient(circle at 80% 0%, rgba(125,211,252,0.08), transparent 44%), #08090d", cardBg: "linear-gradient(180deg, #131620 0%, #0e1017 100%)", cardSolid: "#11131b", trackBg: "rgba(255,255,255,0.085)", fg: "#f8fafc", muted: "#9099ab", barTopRgb: "241,245,249", swatch: ["#08090d", "#f1f5f9", "#94a3b8"] },
  },
  ...EDITIONS,
] as const

export const STUDIO_SKINS: readonly StudioSkinDef[] = SKIN_PRESETS.map(hydrateSkin)

export const STUDIO_SKIN_MAP: Record<StudioSkinId, StudioSkinDef> = Object.fromEntries(
  STUDIO_SKINS.map((s) => [s.id, s]),
) as Record<StudioSkinId, StudioSkinDef>

const DARK_SKIN_MAP: Record<StudioSkinId, StudioSkinDef> = Object.fromEntries(
  STUDIO_SKINS.map((s) => [s.id, { ...s, dark: true, ...s.darkPalette }]),
) as Record<StudioSkinId, StudioSkinDef>

export const STUDIO_SKIN_IDS = new Set<string>(STUDIO_SKINS.map((s) => s.id))

export const isStudioSkin = (id: string | undefined | null): id is StudioSkinId =>
  typeof id === "string" && STUDIO_SKIN_IDS.has(id)

export const getStudioSkin = (id: string | undefined | null): StudioSkinDef | null =>
  isStudioSkin(id) ? STUDIO_SKIN_MAP[id] : null

const LEGACY_LAYOUT_FALLBACK: Record<string, StudioSkinId> = {
  bento: "s317",
  nezha: "s374",
  komari: "s06",
  terminal: "s94",
  glass: "s788",
  editorial: "s256",
  quitaview: "s516",
}

export function resolveStudioSkin(id: string | undefined | null, dark: boolean): StudioSkinDef | null {
  const mapped = id && id in LEGACY_LAYOUT_FALLBACK ? LEGACY_LAYOUT_FALLBACK[id] : id
  if (!isStudioSkin(mapped)) return null
  return dark ? DARK_SKIN_MAP[mapped] : STUDIO_SKIN_MAP[mapped]
}
