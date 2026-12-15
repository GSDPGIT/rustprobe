import type { ComponentProps, ReactNode } from "react"
import { Card } from "./PanelCard"
import { cn } from "@/lib/mergeClasses"

const CELL_CHECKBOX_CLS = "[&:has([role=checkbox])]:pr-0 [&>[role=checkbox]]:translate-y-[2px]"

type GridProps = ComponentProps<"table"> & {
  columns: ReactNode
  headRef?: ComponentProps<"tr">["ref"]
}

export const DataGrid = ({ className, columns, headRef, children, ...attrs }: GridProps) => (
  <div data-slot="table-container" className="relative w-full overflow-x-auto">
    <table data-slot="table" className={cn("w-full caption-bottom text-sm", className)} {...attrs}>
      <thead data-slot="table-header" className="[&_tr]:border-b">
        <TableRow ref={headRef}>{columns}</TableRow>
      </thead>
      <tbody data-slot="table-body" className="[&_tr:last-child]:border-0">{children}</tbody>
    </table>
  </div>
)

export const rowProps = (className?: string) => ({
  "data-slot": "table-row",
  className: cn("border-b transition-colors hover:bg-muted/50 has-aria-expanded:bg-muted/50 data-[state=selected]:bg-muted", className),
})

export function TableRow({ className, ...rest }: ComponentProps<"tr">) {
  return <tr {...rowProps(className)} {...rest} />
}

const columnHeader = { "data-slot": "table-head", scope: "col" }
const headingStyle = "h-10 px-2 text-left align-middle font-medium whitespace-nowrap text-foreground"

export const TableHead = ({ className, ...props }: ComponentProps<"th">) => (
  <th {...columnHeader} className={cn(headingStyle, CELL_CHECKBOX_CLS, className)} {...props} />
)

export const cellProps = (className?: string, checkbox = false) => ({
  "data-slot": "table-cell",
  className: cn("p-2 align-middle whitespace-nowrap", checkbox && CELL_CHECKBOX_CLS, className),
})

export function TableCell({ className, ...rest }: ComponentProps<"td">) {
  return <td {...cellProps(className, true)} {...rest} />
}

// One descriptor determines header order, cell styling and the empty span.
// Cell classes are resolved once, not for every node on every refresh.
type Column = [label: string, header?: string, cell?: string]

export function tableView<K extends string>(columns: Record<K, Column>, action: Column) {
  const compile = (key: string, [label, width, style]: Column) => {
    const attributes = cellProps(style, true)
    return {
      header: <TableHead key={key} className={width}>{label}</TableHead>,
      cell: (value: ReactNode) => <td key={key} {...attributes}>{value}</td>,
    }
  }
  const fields = (Object.keys(columns) as K[]).map(key => ({ key, ...compile(key, columns[key]) }))
  const controls = compile("actions", action)
  const headers = fields.map(field => field.header)
  const all = [...headers, controls.header]
  const Table = ({ actions, empty, children }: { actions: boolean; empty: ReactNode; children: ReactNode }) => (
    <Card variant="table">
      <DataGrid columns={actions ? all : headers}>
        {children}
        {empty && <TableRow><TableCell colSpan={actions ? all.length : headers.length} className="py-10 text-center text-sm text-muted-foreground">{empty}</TableCell></TableRow>}
      </DataGrid>
    </Card>
  )
  const row = (id: number, values: Record<K, ReactNode>, actions: ReactNode, attrs?: ComponentProps<"tr">) => (
    <TableRow key={id} {...attrs}>
      {fields.map(field => field.cell(values[field.key]))}
      {actions && controls.cell(actions)}
    </TableRow>
  )
  return { Table, row }
}
