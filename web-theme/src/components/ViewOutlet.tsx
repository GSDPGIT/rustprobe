import { CompactFleetList } from "@/components/CompactFleetList"
import { LatencyMatrix } from "@/components/ProbeMatrix"
import { FleetTable } from "@/components/FleetTable"

export type ViewsProps = Parameters<typeof FleetTable>[0] & { mode: "compact" | "table" | "matrix" }

export default function SecondaryViews({ mode, ...props }: ViewsProps) {
  const View = mode === "compact" ? CompactFleetList : mode === "table" ? FleetTable : LatencyMatrix
  return <View {...props} />
}
