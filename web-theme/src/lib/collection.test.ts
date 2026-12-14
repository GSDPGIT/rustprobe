import { describe, expect, it } from "vitest"
import { EDITIONS } from "./collection"
import { resolveStudioSkin } from "./studioSkins"

function luminance(hex: string) {
  const channels = [1, 3, 5].map(index => {
    const value = Number.parseInt(hex.slice(index, index + 2), 16) / 255
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
  })
  return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722
}

function contrast(ink: string, background: string) {
  const text = luminance(ink)
  const fill = luminance(background)
  return (Math.max(text, fill) + 0.05) / (Math.min(text, fill) + 0.05)
}

describe("dashboard editions", () => {
  it("uses five distinct instruments rather than five color variants", () => {
    expect(new Set(EDITIONS.map(skin => skin.arch)).size).toBe(5)
  })

  for (const entry of EDITIONS) {
    it(entry.nameEn + " keeps the same layout and readable text in either mode", () => {
      for (const dark of [true, false]) {
        const skin = resolveStudioSkin(entry.id, dark)!
        expect(skin.arch).toBe(entry.arch)
        expect(skin.dark).toBe(dark)
        expect(skin.gridMode).toBe(entry.gridMode)
        const palette = dark ? entry.dark : entry.light
        expect(skin.cardSolid).toBe(palette.cardSolid)
        for (const ink of [skin.fg, skin.muted, skin.accent, skin.okHex, skin.offHex]) {
          expect(contrast(ink, skin.cardSolid)).toBeGreaterThanOrEqual(4.5)
        }
      }
    })
  }
})
