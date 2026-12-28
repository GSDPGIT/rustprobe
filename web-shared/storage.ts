export function capacityPercent(used: number | undefined, capacity: number): number | undefined {
  if (used == null || !Number.isFinite(used) || used < 0 || !Number.isFinite(capacity) || capacity <= 0) return undefined
  return Math.min(100, (used / capacity) * 100)
}

// Only a full list from a counting agent implies the first 15 mounts and
// the fullest remaining one. A legacy full list has no known denominator.
export function mountCoverage(shown: number, count?: number) {
  if (!shown || count === shown) return null
  if (count != null && Number.isInteger(count) && count > shown && count <= 0xffff_ffff) {
    return { count, sampled: shown === 16 }
  }
  return shown >= 16 ? { count: null, sampled: false } : null
}
