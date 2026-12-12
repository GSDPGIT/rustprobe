import type { ComponentProps } from "react"

type Box = ComponentProps<"div">

// Keep full utility names in the source so the Tailwind scanner can see them.
const gaps = {
  0.5: "gap-0.5",
  1: "gap-1",
  1.5: "gap-1.5",
  2: "gap-2",
  2.5: "gap-2.5",
  3: "gap-3",
  4: "gap-4",
  5: "gap-5",
  6: "gap-6",
}

const spacing = {
  0.5: "space-y-0.5",
  1: "space-y-1",
  1.5: "space-y-1.5",
  2: "space-y-2",
  2.5: "space-y-2.5",
  3: "space-y-3",
  4: "space-y-4",
  5: "space-y-5",
  6: "space-y-6",
}

const alignments = {
  center: "items-center",
  start: "items-start",
  baseline: "items-baseline",
  end: "items-end",
  stretch: "",
}

type RowProps = Omit<Box, "align"> & {
  wrap?: boolean
  split?: boolean
  align?: keyof typeof alignments
  gap?: keyof typeof gaps | 0
}

export function Row({ wrap, split, align = "center", gap = 2, className, ...props }: RowProps) {
  const classes = [
    "flex",
    wrap && "flex-wrap",
    alignments[align],
    split && "justify-between",
    gap && gaps[gap],
    className,
  ]
  return <div className={classes.filter(Boolean).join(" ")} {...props} />
}

export function Stack({ space = 4, className, ...props }: Box & { space?: keyof typeof spacing }) {
  const base = spacing[space]
  return <div className={className ? base + " " + className : base} {...props} />
}

type ColumnsProps = Box & { gap?: keyof typeof gaps; columns?: 2 | 3 }

export function Columns({ gap = 4, columns = 2, className, ...props }: ColumnsProps) {
  const count = columns === 2 ? "sm:grid-cols-2" : "sm:grid-cols-3"
  const classes = ["grid", gaps[gap], count, className]
  return <div className={classes.filter(Boolean).join(" ")} {...props} />
}
