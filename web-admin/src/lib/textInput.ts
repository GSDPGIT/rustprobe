// JSON null is valid. Only undefined denotes a parse failure.
export function attempt<T>(read: () => T) {
  try {
    return read()
  } catch {
    return undefined
  }
}

export const readUrl = (raw: string) => attempt(() => new URL(raw))
export const readJson = (raw: string) => attempt<unknown>(() => JSON.parse(raw))
