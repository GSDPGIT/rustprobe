import { h, render } from "preact"
import { act } from "preact/test-utils"
import { expect, it, vi } from "vitest"
import { lazyWidget } from "./lifetime"

// Run real hook updates without a DOM or browser. The observer renders no elements.
it("retries a failed widget import once for all mounted readers, then reuses the component", async () => {
  const Component = () => null
  const load = vi.fn<() => Promise<{default: typeof Component}>>()
    .mockRejectedValueOnce(new Error("module unavailable"))
    .mockResolvedValue({default: Component})
  const useWidget = lazyWidget(load)
  const readers: ReturnType<typeof useWidget>[] = []
  const roots = [0, 1, 2].map(() => ({childNodes:[]}) as unknown as Element)
  function Reader({ id }: { id: number }) {
    readers[id] = useWidget(true)
    return null
  }
  vi.stubGlobal("document", {})
  try {
    await act(() => {
      render(h(Reader, {id:0}), roots[0])
      render(h(Reader, {id:1}), roots[1])
    })
    await act(async () => { await Promise.resolve() })
    expect(load).toHaveBeenCalledTimes(1)
    expect(readers.map(view => view[2])).toEqual([true, true])
    await act(async () => {
      readers[0][1]()
      readers[1][1]()
      await Promise.resolve()
    })
    await act(() => { render(h(Reader, {id:2}), roots[2]) })
    expect(load).toHaveBeenCalledTimes(2)
    expect(readers.map(view => view[0])).toEqual([Component,Component,Component])
    expect(readers.map(view => view[2])).toEqual([false,false,false])
  } finally {
    await act(() => { for (const root of roots) render(null, root) })
    vi.unstubAllGlobals()
  }
})
