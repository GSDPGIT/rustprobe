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

type Limits = { min?: number; max?: number }
export const inRange = (value: unknown, { min, max }: Limits) =>
  typeof value === "number" && Number.isFinite(value)
  && (min === undefined || value >= min) && (max === undefined || value <= max)

export const wholeIn = (n: number, limits: Limits) => Number.isInteger(n) && inRange(n, limits)
