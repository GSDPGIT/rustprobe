import type { ComponentProps } from "react"
import { layouts, spaces, type Space } from "../../../../web-shared/layout"

type Box = Omit<ComponentProps<"div">, "align">

export const { Columns, FlexItem, Flow, Stack, Tiles, Tracks } = layouts(
  ({ className, ...attrs }: Box, base) => (
    <div className={className ? base + " " + className : base} {...attrs} />
  ),
)

type SectionProps = ComponentProps<"section"> & Space & { divided?: boolean }
export function SettingsSection({ space = 3, divided, className, ...attrs }: SectionProps) {
  const base = divided ? spaces[space] + " border-t pt-5" : spaces[space]
  return <section className={className ? base + " " + className : base} {...attrs} />
}

type ListProps = Box & { variant?: "plain" | "inset" | "bordered" }
const lists = {
  plain: "divide-y",
  inset: "divide-y rounded-xl border bg-muted/15 px-3.5",
  bordered: "divide-y rounded-lg border",
}
export function SettingsList({ variant = "inset", className, ...attrs }: ListProps) {
  const base = lists[variant]
  return <div className={className ? base + " " + className : base} {...attrs} />
}
