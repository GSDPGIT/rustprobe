import type { ComponentChildren, JSX } from "preact"
import { layouts } from "../../../web-shared/layout"
import { cn } from "@/lib/classNames"

type Box = Omit<JSX.HTMLAttributes<HTMLDivElement>, "class" | "className" | "align" | "ref"> & {
  className?: string
}

export const { Columns, FlexItem, Flow, Stack, Tiles } = layouts(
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

const actionLayout = {
  iconSm: "inline-flex size-7 items-center justify-center",
  icon: "inline-flex size-8 items-center justify-center",
  label: "inline-flex items-center gap-1.5 rounded-lg",
  compact: "inline-flex items-center gap-1 rounded-lg",
}

type ActionProps = Omit<JSX.IntrinsicElements["button"], "type" | "className"> & {
  layout?: keyof typeof actionLayout
  className?: string
}

// These controls never submit the surrounding form, even when reused in a modal.
export const Action = ({ layout, className, ...attrs }: ActionProps) => (
  <button type="button" className={layout ? cn(actionLayout[layout], className) : className} {...attrs} />
)
