import type { ComponentProps, ReactNode } from "react"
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

export function rowProps(className?: string) {
  return {
    "data-slot": "table-row",
    className: cn("border-b transition-colors hover:bg-muted/50 has-aria-expanded:bg-muted/50 data-[state=selected]:bg-muted", className),
  }
}

export function TableRow({ className, ...rest }: ComponentProps<"tr">) {
  return <tr {...rowProps(className)} {...rest} />
}

export function TableHead({ className, ...rest }: ComponentProps<"th">) {
  return (
    <th
      data-slot="table-head"
      scope="col"
      className={cn("h-10 px-2 text-left align-middle font-medium whitespace-nowrap text-foreground", CELL_CHECKBOX_CLS, className)}
      {...rest}
    />
  )
}

export function cellProps(className?: string, checkbox = false) {
  return {
    "data-slot": "table-cell",
    className: cn("p-2 align-middle whitespace-nowrap", checkbox && CELL_CHECKBOX_CLS, className),
  }
}

export function TableCell({ className, ...rest }: ComponentProps<"td">) {
  return <td {...cellProps(className, true)} {...rest} />
}
