import type { JSX } from "preact"
import { layouts } from "../../../web-shared/layout"
import { cn } from "@/lib/classNames"

type Box = Omit<JSX.HTMLAttributes<HTMLDivElement>, "class" | "className" | "align" | "ref"> & {
  className?: string
}

export const { Row, Split, Cluster, Toolbar, Stack, Columns, Tiles } = layouts(
  ({ className, ...attrs }: Box, base) => <div className={cn(base, className)} {...attrs} />,
)
