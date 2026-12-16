import type { ComponentProps } from "react"
import { DataGrid } from "./DataGrid"

export { TableRow, TableHead, TableCell } from "./DataGrid"

// Preserve the grid's own scrollbar when framing a table inside
// another panel; the outer edge clips just the rounded corners.
const frames = {
  compact: "overflow-x-auto rounded-lg border",
  wide: "overflow-x-auto rounded-xl border",
  scroll: "max-h-60 overflow-y-auto rounded-xl border [scrollbar-gutter:stable]",
}
export const FramedGrid = ({ frameStyle, ...table }: ComponentProps<typeof DataGrid> & { frameStyle: keyof typeof frames }) =>
  <div className={frames[frameStyle]}><DataGrid {...table} /></div>
