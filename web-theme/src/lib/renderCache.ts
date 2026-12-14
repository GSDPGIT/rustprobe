import { Component, createElement, type FunctionComponent } from "preact"

function shallowDiffers(a: Record<string, unknown>, b: Record<string, unknown>): boolean {
  for (const k in a) if (k !== "__source" && !(k in b)) return true
  for (const k in b) if (k !== "__source" && a[k] !== b[k]) return true
  return false
}

/**
 * Lightweight Preact component memoizer that renders `fn` as a child VNode
 * so inner `useState` / `useEffect` hook updates are never blocked by `shouldComponentUpdate`.
 */
export function memo<P extends object>(fn: FunctionComponent<P>): FunctionComponent<P> {
  class Memoed extends Component<P> {
    shouldComponentUpdate(nextProps: P) {
      return shallowDiffers(
        this.props as unknown as Record<string, unknown>,
        nextProps as unknown as Record<string, unknown>,
      )
    }
    render(props: P) {
      return createElement(fn, props)
    }
  }
  ;(Memoed as unknown as { displayName: string }).displayName = `Memo(${fn.displayName || fn.name})`
  return Memoed as unknown as FunctionComponent<P>
}
