import type { ComponentProps } from "react"
import { layouts } from "../../../../web-shared/layout"

type Box = Omit<ComponentProps<"div">, "align">

export const { Row, Split, Cluster, Toolbar, Stack, Columns, Tiles } = layouts(
  ({ className, ...attrs }: Box, base) => (
    <div className={className ? base + " " + className : base} {...attrs} />
  ),
)
