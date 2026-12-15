import { Component, createElement, type FunctionComponent } from "preact"

function shallowDiffers<P extends object>(current: P, next: P) {
  for (const key in current) {
    if (key !== "__source" && !(key in next)) return true
  }
  for (const key in next) {
    if (key !== "__source" && current[key] !== next[key]) return true
  }
  return false
}

/**
 * Lightweight Preact component memoizer that renders `fn` as a child VNode
 * so inner `useState` / `useEffect` hook updates are never blocked by `shouldComponentUpdate`.
 */
export function memo<P extends object>(fn: FunctionComponent<P>) {
  class Memoed extends Component<P> {
    static displayName = `Memo(${fn.displayName || fn.name})`
    shouldComponentUpdate(next: P) {
      return shallowDiffers(this.props, next)
    }
    render(props: P) {
      return createElement(fn, props)
    }
  }
  return Memoed
}
