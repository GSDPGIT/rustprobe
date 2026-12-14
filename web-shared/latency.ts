export interface MatrixCell { latest: number | null; avg: number | null; loss: number; jitter?: number | null }
export interface NodeHealthSummary { score: number; avgMs: number | null; avgJitter: number; avgLoss: number; validCount: number; totalCount: number }

export type CellMap = ReadonlyMap<number, Record<string, MatrixCell>>
export type MatrixRows = ReadonlyMap<number, NonNullable<ReturnType<typeof readMatrixRow>>>

const isNonNegNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0

export function readMatrixRow(
  cells: Record<string, MatrixCell> | undefined,
  taskIds: readonly number[],
) {
  if (!cells || taskIds.length === 0) return null
  let totalCount = 0
  let validCount = 0
  let jitterCount = 0
  let lossSum = 0
  let latestSum = 0
  let rttSum = 0
  let jitterSum = 0

  for (const tid of taskIds) {
    const cell = cells[String(tid)]
    if (!cell) continue
    totalCount++
    const loss = Number.isFinite(cell.loss) ? Math.max(0, Math.min(100, cell.loss)) : 100
    lossSum += loss
    if (isNonNegNum(cell.latest) && loss < 100) {
      latestSum += cell.latest
      rttSum += isNonNegNum(cell.avg) ? cell.avg : cell.latest
      validCount++
      if (isNonNegNum(cell.jitter)) {
        jitterSum += cell.jitter
        jitterCount++
      }
    }
  }

  if (totalCount === 0) return null
  const avgLoss = lossSum / totalCount
  // The display average uses latest values; scoring prefers each cell's rolling average.
  const average = { avg: validCount ? latestSum / validCount : -1, loss: avgLoss, validCount, totalCount }
  const avgMs = validCount ? rttSum / validCount : null
  const avgJitter = jitterCount ? jitterSum / jitterCount : 0
  const penalty =
    ((totalCount - validCount) / totalCount) * 55 +
    Math.min(45, avgLoss * 2.2) +
    Math.min(30, Math.max(0, (avgMs ?? 0) - 50) * 0.12) +
    Math.min(20, Math.max(0, avgJitter - 8) * 0.45)
  const score = validCount ? Math.round(Math.max(0, 100 - penalty)) : 0
  return { health: { score, avgMs, avgJitter, avgLoss, validCount, totalCount }, average }
}

export function computeNodeHealth(cells: Record<string, MatrixCell> | undefined, taskIds: readonly number[]) {
  return readMatrixRow(cells, taskIds)?.health ?? null
}

export function matrixReport<T extends { id: number }>(
  nodes: readonly T[], cells: CellMap, taskIds: readonly number[],
) {
  const readings = new Map<number, NonNullable<ReturnType<typeof readMatrixRow>>>()
  const items: { node: T; health: NodeHealthSummary }[] = []
  let totalScore = 0
  for (const node of nodes) {
    const row = readMatrixRow(cells.get(node.id), taskIds)
    if (!row) continue
    readings.set(node.id, row)
    items.push({ node, health: row.health })
    totalScore += row.health.score
  }

  const overview = {
    fleetAvgScore: items.length ? Math.round(totalScore / items.length) : null,
    items,
    topJitter: items
      .filter((e) => e.health.avgJitter >= 5)
      .sort((a, b) => b.health.avgJitter - a.health.avgJitter)
      .slice(0, 3),
    topLoss: items
      .filter((e) => e.health.avgLoss >= 0.5 || e.health.validCount < e.health.totalCount)
      .sort((a, b) => b.health.avgLoss - a.health.avgLoss || a.health.score - b.health.score)
      .slice(0, 3),
  }
  return { readings, overview }
}
