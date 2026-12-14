import type { StudioGridMode, StudioSkinPalette, StudioTelMode } from "./studioSkins"

export type EditionId = "s701" | "s702" | "s703" | "s704" | "s705"
export type EditionStyle = "estuary" | "meridian" | "parallax" | "folio" | "canopy"

type Inks = {
  paper: string
  panel: string
  text: string
  secondary: string
  primary: string
  detail: string
}

type Edition = {
  id: EditionId
  arch: EditionStyle
  name: string
  nameEn: string
  desc: string
  descEn: string
  gridMode: StudioGridMode
  telMode: StudioTelMode
  night?: boolean
  day: Inks
  dusk: Inks
}

const editions: readonly Edition[] = [
  {
    id: "s701", arch: "estuary", name: "潮汐", nameEn: "Estuary",
    desc: "海松青 · 潮线曲面与横向刻度", descEn: "Sea glass, contour lines and linear scales",
    gridMode: "grid-2", telMode: "m5",
    day: { paper: "#eaf3f2", panel: "#fcfffe", text: "#123c41", secondary: "#506d71", primary: "#00696c", detail: "#3fb5af" },
    dusk: { paper: "#081e23", panel: "#102c32", text: "#e6fbf7", secondary: "#9cc0c0", primary: "#77e6d6", detail: "#259da6" },
  },
  {
    id: "s702", arch: "meridian", name: "日晷", nameEn: "Meridian",
    desc: "砂岩白 · 落日弧表与细刻度", descEn: "Travertine, amber dials and fine ticks",
    gridMode: "grid-3", telMode: "m2",
    day: { paper: "#f4efe6", panel: "#fffdf7", text: "#382c25", secondary: "#756458", primary: "#a54118", detail: "#e99941" },
    dusk: { paper: "#1c1917", panel: "#29231f", text: "#fff4e4", secondary: "#c6b29e", primary: "#ffae71", detail: "#d58441" },
  },
  {
    id: "s703", arch: "parallax", name: "星轨", nameEn: "Parallax",
    desc: "深空蓝 · 同心轨道与双栏仪表", descEn: "Midnight blue with concentric instruments",
    gridMode: "grid-2", telMode: "m4", night: true,
    day: { paper: "#edf0fc", panel: "#fdfdff", text: "#1e2446", secondary: "#58618a", primary: "#4548ae", detail: "#878bfc" },
    dusk: { paper: "#0c1023", panel: "#151b35", text: "#f0f3ff", secondary: "#a9b4db", primary: "#abbaff", detail: "#8078fc" },
  },
  {
    id: "s704", arch: "folio", name: "版式", nameEn: "Folio",
    desc: "朱砂红 · 瑞士网格与横向账页", descEn: "Vermilion accents on a Swiss ledger",
    gridMode: "grid-1", telMode: "m7",
    day: { paper: "#efefeb", panel: "#fefefa", text: "#202322", secondary: "#62645f", primary: "#b42f22", detail: "#e55340" },
    dusk: { paper: "#151618", panel: "#202224", text: "#fafaf7", secondary: "#bcbdb7", primary: "#ff8977", detail: "#e85643" },
  },
  {
    id: "s705", arch: "canopy", name: "林间", nameEn: "Canopy",
    desc: "月桂绿 · 叶脉纹理与点阵读数", descEn: "Laurel, botanical forms and dot meters",
    gridMode: "grid-3", telMode: "m1",
    day: { paper: "#edf2e9", panel: "#fcfff9", text: "#233f30", secondary: "#526e5b", primary: "#386b49", detail: "#8bb75f" },
    dusk: { paper: "#101c17", panel: "#1a2b22", text: "#e9f8e5", secondary: "#a1bea8", primary: "#b7e399", detail: "#70ae80" },
  },
]

function rgb(color: string) {
  const n = Number.parseInt(color.slice(1), 16)
  return [n >> 16, (n >> 8) & 255, n & 255].join(",")
}

function materials(ink: Inks, dark: boolean, arch: EditionStyle): StudioSkinPalette {
  const { paper, panel, text, secondary, primary, detail } = ink
  const neutral = (alpha: number) => "rgba(" + rgb(text) + "," + alpha + ")"
  const ok = dark ? "#62e7b4" : "#007052"
  const off = dark ? "#ff929d" : "#bc3644"
  return {
    pageBg: paper, cardBg: panel, cardSolid: panel, fg: text, muted: secondary,
    bgCss: arch === "folio" ? paper : "radial-gradient(ellipse at 90% 0%, " + detail + "23, transparent 52%), " + paper,
    subBg: neutral(dark ? 0.065 : 0.04),
    border: neutral(dark ? 0.16 : 0.12),
    rowBorder: neutral(0.115), trackBg: neutral(0.11), topHighlight: null,
    accent: primary, barTopRgb: rgb(primary), barBotRgb: rgb(detail), glowRgb: null,
    okHex: ok, okRgb: rgb(ok), offHex: off, offRgb: rgb(off),
    slaHex: primary, slaRgb: rgb(primary), swatch: [panel, primary, detail],
  }
}

export const EDITIONS = editions.map(({ day, dusk, night, ...spec }) => ({
  ...spec,
  num: spec.name, shortName: spec.name,
  group: spec.gridMode === "grid-1" ? "单列宽行" : spec.gridMode === "grid-2" ? "双列卡片" : "三列卡片",
  defaultDark: Boolean(night), sharp: spec.arch === "folio", glass: false, pillNav: spec.arch === "canopy",
  light: materials(day, false, spec.arch),
  dark: materials(dusk, true, spec.arch),
}))
