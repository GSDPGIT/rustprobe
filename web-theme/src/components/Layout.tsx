import { h } from "preact"
import type { ComponentChildren, JSX } from "preact"
import { gaps, layouts, spaces, type Line } from "../../../web-shared/layout"
import { cn } from "@/lib/classNames"

export type { ComponentChildren }

type DivProps = Omit<JSX.HTMLAttributes<HTMLDivElement>, "class" | "className" | "align" | "ref"> & { className?: string }

export const Box = ({ children, ...attrs }: DivProps) => h("div", attrs, children)

export const { Columns, FlexItem, Flow, Stack, Tiles, Tracks, flow, stack, tracks } = layouts(
  ({ className, ...attrs }: DivProps, base, ...slots: ComponentChildren[]) =>
    h("div", { className: cn(base, className), ...attrs }, ...slots),
)

type Section = { space: keyof typeof spaces; key?: string; className?: string }
export const sectionStack = ({ space, key, className }: Section, ...items: ComponentChildren[]) =>
  h("section", { key, className: cn(spaces[space], className) }, ...items)

type SurfaceProps = DivProps & { section?: boolean; divided?: boolean }

export const Surface = (props: SurfaceProps) => surfaceBox(props)
export function surfaceBox({ section, divided, className, ...attrs }: SurfaceProps, ...slots: ComponentChildren[]) {
  const panel = cn("surface", divided && "divide-y divide-border/70 overflow-hidden", className)
  return h(section ? "section" : "div", { className: panel, ...attrs }, ...slots)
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
    <thead><tr className="border-b border-border/80 bg-muted/35">{columns}</tr></thead>
    <tbody className="divide-y divide-border/60">{children}</tbody></table>
)

const actionLayout = {
  iconSm: "inline-flex size-7 items-center justify-center",
  icon: "inline-flex size-8 items-center justify-center",
  label: "inline-flex items-center gap-1.5 rounded-lg",
  compact: "inline-flex items-center gap-1 rounded-lg",
}

type ActionProps = Omit<JSX.IntrinsicElements["button"], "type" | "className"> & { layout?: keyof typeof actionLayout; className?: string }

// These controls never submit the surrounding form, even when reused in a modal.
export const Action = (props: ActionProps) => actionButton(props)
export function actionButton({ layout, className, ...attrs }: ActionProps, ...slots: ComponentChildren[]) {
  const style = layout ? cn(actionLayout[layout], className) : className
  return h("button", { type: "button", className: style, ...attrs }, ...slots)
}

type InlineProps = Omit<JSX.HTMLAttributes<HTMLSpanElement>, "class" | "className" | "ref">
  & Pick<Line, "gap" | "numeric" | "fixed" | "shrinkable">
  & { className?: string }

export const Inline = (props: InlineProps) => inlineRow(props)
export function inlineRow({ gap = 1, numeric, fixed, shrinkable, className, ...attrs }: InlineProps, ...slots: ComponentChildren[]) {
  const style = cn("inline-flex items-center", gaps[gap], numeric && "tnum", fixed && "shrink-0", shrinkable && "min-w-0", className)
  return h("span", { className: style, ...attrs }, ...slots)
}

// Share the SVG coordinate space and a11y contract, without mounting an
// extra component for every sparkline in a virtualized fleet row.
type Drawing = Omit<JSX.IntrinsicElements["svg"], "viewBox" | "ref">
export const drawing = (width: number, height: number, attrs: Drawing, children: ComponentChildren) => (
  <svg viewBox={`0 0 ${width} ${height}`} {...attrs}>{children}</svg>
)

export const spark = (width: number, height: number, attrs: Drawing, children: ComponentChildren) =>
  drawing(width, height, { preserveAspectRatio: "none", "aria-hidden": "true", ...attrs }, children)
