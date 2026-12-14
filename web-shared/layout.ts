// Both renderers use the same Tailwind vocabulary. Keep the strings static:
// this module is scanned at build time and has no React or Preact dependency.
const gaps = {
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

const spaces = {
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

export type Line = { gap?: keyof typeof gaps; align?: keyof typeof items; shrinkable?: boolean }
export type Space = { space?: keyof typeof spaces }
export type Grid = { gap?: keyof typeof gaps; columns?: 2 | 3 | 4 }

const fixed = { 2: "grid-cols-2", 3: "grid-cols-3", 4: "grid-cols-4" }
const small = { 2: "sm:grid-cols-2", 3: "sm:grid-cols-3", 4: "sm:grid-cols-4" }

// The caller supplies the native div renderer. Remaining attributes, including
// children, event handlers and accessibility attributes, pass through untouched.
export function layouts<Native, Output>(render: (props: Native, classes: string) => Output) {
  function line(wrap: boolean, split: boolean) {
    return function LineLayout({ gap = 2, align = "center", shrinkable, ...attrs }: Native & Line) {
      let classes = wrap ? "flex flex-wrap" : "flex"
      if (items[align]) classes += " " + items[align]
      if (split) classes += " justify-between"
      if (gap) classes += " " + gaps[gap]
      if (shrinkable) classes += " min-w-0"
      return render(attrs as Native, classes)
    }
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
    Row: line(false, false),
    Split: line(false, true),
    Cluster: line(true, false),
    Toolbar: line(true, true),
    Stack,
    Columns: grid(true),
    Tiles: grid(false),
  }
}
