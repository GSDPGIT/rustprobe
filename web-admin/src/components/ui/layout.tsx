import { createElement } from "react"
import type { ComponentProps } from "react"
import { layouts, spaces, type Space } from "../../../../web-shared/layout"

type Box = Omit<ComponentProps<"div">, "align">

export const { Columns, FlexItem, Flow, Stack, Tiles, Tracks, flow, stack, tracks } = layouts(
  ({ className, ...attrs }: Box, base, ...slots: React.ReactNode[]) =>
    createElement("div", { className: className ? base + " " + className : base, ...attrs }, ...slots),
)

type SectionProps = ComponentProps<"section"> & Space & { divided?: boolean }
export const SettingsSection = (props: SectionProps) => settingsSection(props)
export function settingsSection({ space = 3, divided, className, ...attrs }: SectionProps, ...slots: React.ReactNode[]) {
  const base = divided ? spaces[space] + " border-t pt-5" : spaces[space]
  return createElement("section", { className: className ? base + " " + className : base, ...attrs }, ...slots)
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
