import { h, render } from "preact"
import { act } from "preact/test-utils"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

const save = vi.fn()
beforeEach(() => {
  vi.resetModules()
  vi.stubGlobal("location", { search: "" })
  vi.stubGlobal("document", { documentElement: { lang: "zh-CN" } })
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: save.mockClear() })
})
afterEach(() => {
  vi.doUnmock("./locales/en")
  vi.doUnmock("./locales/ja")
  vi.unstubAllGlobals()
})

it("keeps the displayed language, HTML and saved preference together when a chunk fails", async () => {
  vi.doMock("./locales/ja", () => { throw new Error("offline") })
  const i18n = await import("./i18n")
  await i18n.setLang("en")
  await i18n.setLang("ja")
  expect(i18n.t("online")).toBe("Online")
  expect(document.documentElement.lang).toBe("en-US")
  expect(save.mock.calls).toEqual([["rustprobe_lang", "en-US"]])
  vi.doUnmock("./locales/ja")
  await i18n.setLang("ja")
  expect(i18n.t("online")).toBe("稼働中")
  expect(document.documentElement.lang).toBe("ja-JP")
  expect(save).toHaveBeenLastCalledWith("rustprobe_lang", "ja-JP")
})

it("does not persist or announce a pending choice superseded by a cached language", async () => {
  let release!: () => void
  const gate = new Promise<void>(resolve => { release = resolve })
  vi.doMock("./locales/en", async () => {
    await gate
    return vi.importActual("./locales/en")
  })
  const i18n = await import("./i18n")
  const pending = i18n.setLang("en")
  const initial = document.documentElement.lang
  await i18n.setLang("zh")
  release()
  await pending
  expect(initial).toBe("zh-CN")
  expect(i18n.getLang()).toBe("zh-CN")
  expect(document.documentElement.lang).toBe("zh-CN")
  expect(save.mock.calls).toEqual([["rustprobe_lang", "zh-CN"]])
})

it("exposes failed startup choices to the switcher and clears the warning on selection", async () => {
  location.search = "?lang=jp"
  vi.doMock("./locales/ja", () => { throw new Error("offline") })
  const i18n = await import("./i18n")
  await vi.dynamicImportSettled()
  expect(save).not.toHaveBeenCalled()
  expect(document.documentElement.lang).toBe("zh-CN")
  const root = { childNodes: [] } as unknown as Element
  let failed: string | null = null
  function Reader() {
    failed = i18n.useLanguageError()
    return null
  }
  try {
    await act(() => { render(h(Reader, {}), root) })
    expect(failed).toBe("ja-JP")
    await act(async () => { await i18n.setLang("en") })
    expect(failed).toBeNull()
  } finally {
    await act(() => { render(null, root) })
  }
})

it("keeps a working URL override temporary", async () => {
  location.search = "?lang=en"
  const i18n = await import("./i18n")
  await vi.dynamicImportSettled()
  expect(document.documentElement.lang).toBe("en-US")
  expect(i18n.getLang()).toBe("en-US")
  expect(save).not.toHaveBeenCalled()
})

it("ignores a late failure after a different language has loaded even without writable storage", async () => {
  let release!: () => void
  const gate = new Promise<void>(resolve => { release = resolve })
  vi.doMock("./locales/en", async () => {
    await gate
    throw new Error("offline")
  })
  save.mockImplementationOnce(() => { throw new Error("storage unavailable") })
  const i18n = await import("./i18n")
  const pending = i18n.setLang("en")
  await i18n.setLang("ja")
  release()
  await pending
  const root = { childNodes: [] } as unknown as Element
  const errors: (string | null)[] = []
  function Reader() {
    errors.push(i18n.useLanguageError())
    return null
  }
  try {
    await act(() => { render(h(Reader, {}), root) })
    expect(errors).toEqual([null])
    expect(document.documentElement.lang).toBe("ja-JP")
    expect(i18n.t("online")).toBe("稼働中")
  } finally {
    await act(() => { render(null, root) })
  }
})
