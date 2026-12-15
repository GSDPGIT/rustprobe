/// <reference types="node" />
import assert from "node:assert/strict"
export default assert

// The CLI runs the contracts in one process. An exception, or a new test
// between two cases, must never leave the previous case's fetch installed.
export async function withFetch(run: (mock: (handler: typeof fetch) => void) => Promise<void>) {
  const previous = globalThis.fetch
  try {
    await run(handler => { globalThis.fetch = handler })
  } finally {
    globalThis.fetch = previous
  }
}
