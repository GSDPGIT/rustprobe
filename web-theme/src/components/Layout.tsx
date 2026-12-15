import type { ComponentChildren, JSX } from "preact"
import { gaps, layouts, type Line } from "../../../web-shared/layout"
import { cn } from "@/lib/classNames"

export type { ComponentChildren }

type Box = Omit<JSX.HTMLAttributes<HTMLDivElement>, "class" | "className" | "align" | "ref"> & {
  className?: string
}

export const { Columns, FlexItem, Flow, Stack, Tiles, Tracks } = layouts(
  ({ className, ...attrs }: Box, base) => <div className={cn(base, className)} {...attrs} />,
)

type SurfaceProps = Box & { section?: boolean; divided?: boolean }

export function Surface({ section, divided, className, ...attrs }: SurfaceProps) {
  const panel = cn("surface", divided && "divide-y divide-border/70 overflow-hidden", className)
  return section ? <section className={panel} {...attrs} /> : <div className={panel} {...attrs} />
}

const paddings = { normal: "py-14", large: "py-16", small: "py-12" }
type Notice = { size?: keyof typeof paddings; error?: boolean; children: ComponentChildren }
export const EmptyPanel = ({ size = "normal", error, children }: Notice) => (
  <Surface className={cn(paddings[size], "text-center text-sm", error ? "text-danger" : "text-muted-foreground")}>{children}</Surface>
)

export const Skeleton = ({ height }: { height: string }) => (
  <Surface className={cn(height, "animate-pulse bg-muted/40")} />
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

type InlineProps = Omit<JSX.HTMLAttributes<HTMLSpanElement>, "class" | "className" | "ref">
  & Pick<Line, "gap" | "numeric" | "fixed" | "shrinkable">
  & { className?: string }

export function Inline({ gap = 1, numeric, fixed, shrinkable, className, ...attrs }: InlineProps) {
  const style = cn("inline-flex items-center", gaps[gap], numeric && "tnum", fixed && "shrink-0", shrinkable && "min-w-0", className)
  return <span className={style} {...attrs} />
}

// Share the SVG coordinate space and a11y contract, without mounting an
// extra component for every sparkline in a virtualized fleet row.
type Drawing = Omit<JSX.IntrinsicElements["svg"], "viewBox" | "ref">
export const drawing = (width: number, height: number, attrs: Drawing, children: ComponentChildren) => (
  <svg viewBox={`0 0 ${width} ${height}`} {...attrs}>{children}</svg>
)

export const spark = (width: number, height: number, attrs: Drawing, children: ComponentChildren) =>
  drawing(width, height, { preserveAspectRatio: "none", "aria-hidden": "true", ...attrs }, children)
