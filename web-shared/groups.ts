export function groupCounts(nodes: readonly { group?: string }[]) {
  const tally = new Map<string, number>()
  for (const { group } of nodes) {
    if (group) tally.set(group, (tally.get(group) ?? 0) + 1)
  }
  return tally
}

export const groupsOf = (nodes: readonly { group?: string }[]) => [...groupCounts(nodes).keys()]
