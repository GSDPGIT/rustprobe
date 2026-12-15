// Both renderers use the same Tailwind vocabulary. Keep the strings static:
// this module is scanned at build time and has no React or Preact dependency.
export const gaps = {
  0: "",
  0.5: "gap-0.5",
  1: "gap-1",
  1.5: "gap-1.5",
  2: "gap-2",
  2.5: "gap-2.5",
  3: "gap-3",
  3.5: "gap-3.5",
  4: "gap-4",
  5: "gap-5",
  6: "gap-6",
}

export const spaces = {
  0.5: "space-y-0.5",
  1: "space-y-1",
  1.5: "space-y-1.5",
  2: "space-y-2",
  2.5: "space-y-2.5",
  3: "space-y-3",
  3.5: "space-y-3.5",
  4: "space-y-4",
  5: "space-y-5",
  6: "space-y-6",
}

const items = {
  center: "items-center",
  baseline: "items-baseline",
  start: "items-start",
  end: "items-end",
  stretch: "",
}

export type Line = {
  numeric?: boolean
  gap?: keyof typeof gaps
  align?: keyof typeof items
  inline?: boolean
  column?: boolean
  wrap?: boolean
  split?: boolean
  shrinkable?: boolean
  fixed?: boolean
}
export type Space = { space?: keyof typeof spaces }
export type Grid = { gap?: keyof typeof gaps; columns?: 2 | 3 | 4 }

const fixed = { 2: "grid-cols-2", 3: "grid-cols-3", 4: "grid-cols-4" }
const small = { 2: "sm:grid-cols-2", 3: "sm:grid-cols-3", 4: "sm:grid-cols-4" }

// The caller supplies the native div renderer. Remaining attributes, including
// children, event handlers and accessibility attributes, pass through untouched.
export function layouts<Native, Output>(render: (props: Native, classes: string) => Output) {
  function Flow({
    gap = 2, align = "center", numeric, inline, column, wrap, split, shrinkable, fixed, ...attrs
  }: Native & Line) {
    let classes = inline ? "inline-flex" : "flex"
    if (numeric) classes += " tnum"
    if (column) classes += " flex-col"
    if (wrap) classes += " flex-wrap"
    if (items[align]) classes += " " + items[align]
    if (split) classes += " justify-between"
    if (gap) classes += " " + gaps[gap]
    if (shrinkable) classes += " min-w-0"
    if (fixed) classes += " shrink-0"
    return render(attrs as Native, classes)
  }

  // Unequal column tracks and nested charts still need the same gap scale.
  function Tracks({ gap, align = "stretch", numeric, ...attrs }: Native & Pick<Line, "gap" | "align" | "numeric">) {
    let base = "grid"
    if (numeric) base += " tnum"
    if (gap) base += " " + gaps[gap]
    if (items[align]) base += " " + items[align]
    return render(attrs as Native, base)
  }

  // A text or chart cell must be allowed to shrink inside a flex/grid line.
  function FlexItem({ grow, ...attrs }: Native & { grow?: boolean }) {
    return render(attrs as Native, grow ? "min-w-0 flex-1" : "min-w-0")
  }

  function Stack({ space = 4, ...attrs }: Native & Space) {
    return render(attrs as Native, spaces[space])
  }

  function grid(responsive: boolean) {
    const widths = responsive ? small : fixed
    return function GridLayout({ columns = 2, gap = responsive ? 4 : 2, ...attrs }: Native & Grid) {
      const classes = "grid " + widths[columns] + (gap ? " " + gaps[gap] : "")
      return render(attrs as Native, classes)
    }
  }

  return {
    Flow,
    FlexItem,
    Stack,
    Columns: grid(true),
    Tiles: grid(false),
    Tracks,
  }
}
