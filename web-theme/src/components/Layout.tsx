import type { ComponentChildren, JSX } from "preact"
import { layouts } from "../../../web-shared/layout"
import { cn } from "@/lib/classNames"

type Box = Omit<JSX.HTMLAttributes<HTMLDivElement>, "class" | "className" | "align" | "ref"> & {
  className?: string
}

export const { Row, Split, Cluster, Toolbar, Stack, Columns, Tiles } = layouts(
  ({ className, ...attrs }: Box, base) => <div className={cn(base, className)} {...attrs} />,
)

type MatrixProps = { columns: ComponentChildren; children: ComponentChildren; wide?: boolean }

export const MatrixTable = ({ columns, children, wide }: MatrixProps) => (
  <table className={cn("w-full border-collapse text-xs", wide && "min-w-[780px]")}>
    <thead>
      <tr className="border-b border-border/80 bg-muted/35">{columns}</tr>
    </thead>
    <tbody className="divide-y divide-border/60">{children}</tbody>
  </table>
)
