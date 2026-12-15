export function groupCounts(nodes: readonly { group?: string }[]) {
  const counts = new Map<string, number>()
  for (const { group } of nodes) {
    if (group) counts.set(group, (counts.get(group) ?? 0) + 1)
  }
  return counts
}

export const groupsOf = (nodes: readonly { group?: string }[]) => [...groupCounts(nodes).keys()]
