import { h, isValidElement, render, toChildArray, type ComponentChildren } from "preact"
import { act } from "preact/test-utils"
import { expect, it, vi } from "vitest"
import { LazyLatencyPanel } from "./LazyLatencyPanel"
import { Action } from "./Layout"
import { fetchNodeHistory, type HistoryResponse } from "@/lib/fleetClient"

vi.mock("@/lib/fleetClient", () => ({fetchNodeHistory: vi.fn()}))
const Chart = vi.hoisted(() => () => null)
vi.mock("@/lib/lifetime", async original => ({
  ...await original<typeof import("@/lib/lifetime")>(),
  lazyWidget: () => () => [Chart, () => {}, false],
}))

type Props = {children?: ComponentChildren; onClick?: () => void; ping?: unknown[]}
function* find(children: ComponentChildren, type: unknown): Generator<Props> {
  for (const item of toChildArray(children)) {
    if (!isValidElement(item)) continue
    const props = item.props as Props
    if (item.type === type) yield props
    yield* find(props.children, type)
  }
}

it("keeps the range picker and retry usable after an error, empty response or delayed reply", async () => {
  const root = {childNodes:[]} as unknown as Element
  let output: ComponentChildren
  function Reader() {
    output = LazyLatencyPanel({nodeId: 81})
    return null
  }
  const reads = vi.mocked(fetchNodeHistory)
  const empty = {metrics:[],ping:[],probes:{}}
  let complete!: (result: HistoryResponse) => void
  reads.mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce(empty)
    .mockImplementationOnce(() => new Promise(done => { complete = done }))
    .mockResolvedValueOnce({...empty,ping:[{ts:60,task_id:12,latency:0}]})
  const button = (label: string) => [...find(output, Action)].find(p => p.children === label)?.onClick
  vi.stubGlobal("document", {})
  try {
    await act(() => { render(h(Reader, {}), root) })
    await act(async () => { await Promise.resolve() })
    expect(button("1小时")).toBeTypeOf("function")
    expect(button("重试加载")).toBeTypeOf("function")
    await act(() => button("重试加载")!())
    await act(async () => { await Promise.resolve() })
    expect(reads.mock.calls[1]).toEqual([81,24,"ping",480,true])
    expect(button("重试加载")).toBeTypeOf("function")
    await act(() => button("1小时")!())
    expect(button("重试加载")).toBeUndefined()
    await act(() => button("6小时")!())
    await act(async () => { complete(empty); await Promise.resolve() })
    expect(reads.mock.calls.map(call => call[1])).toEqual([24,24,1,6])
    expect(reads.mock.calls.map(call => call[4])).toEqual([false,true,false,false])
    expect(button("重试加载")).toBeUndefined()
    expect([...find(output, Chart)][0].ping).toEqual([{ts:60,task_id:12,latency:0}])
  } finally {
    await act(() => { render(null, root) })
    vi.unstubAllGlobals()
  }
})
