import type { Node } from "@/lib/fleetClient"
import type { TargetCurrency } from "@/lib/appearanceSchema"
import { CompactFleetList } from "@/components/CompactFleetList"
import { LatencyMatrix } from "@/components/ProbeMatrix"
import { FleetTable } from "@/components/FleetTable"

export function SecondaryViews({
  mode,
  nodes,
  showBilling,
  targetCurrency,
  onOpen,
  onShare,
  onWarmDetail,
}: {
  mode: "compact" | "table" | "matrix"
  nodes: Node[]
  showBilling: boolean
  targetCurrency: TargetCurrency
  onOpen: (id: number) => void
  onShare: (node: Node) => void
  onWarmDetail: () => void
}) {
  if (mode === "compact") {
    return (
      <CompactFleetList
        nodes={nodes}
        showBilling={showBilling}
        targetCurrency={targetCurrency}
        onOpen={onOpen}
        onWarmDetail={onWarmDetail}
      />
    )
  }
  if (mode === "table") {
    return (
      <FleetTable
        nodes={nodes}
        showBilling={showBilling}
        targetCurrency={targetCurrency}
        onOpen={onOpen}
        onShare={onShare}
        onWarmDetail={onWarmDetail}
      />
    )
  }
  return <LatencyMatrix nodes={nodes} onOpen={onOpen} onWarmDetail={onWarmDetail} />
}
