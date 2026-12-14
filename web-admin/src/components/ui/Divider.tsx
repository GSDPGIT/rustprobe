import type { ComponentProps } from "react"
import { Separator as RadixSeparator } from "radix-ui"
import { cn } from "@/lib/mergeClasses"

const SEP_BASE = [
  "shrink-0 bg-border",
  "data-[orientation=horizontal]:h-px data-[orientation=horizontal]:w-full",
  "data-[orientation=vertical]:h-full data-[orientation=vertical]:w-px",
]

export function Separator({
  className,
  orientation = "horizontal",
  decorative = true,
  ...rest
}: ComponentProps<typeof RadixSeparator.Root>) {
  return (
    <RadixSeparator.Root
      data-slot="separator"
      decorative={decorative}
      orientation={orientation}
      className={cn(SEP_BASE, className)}
      {...rest}
    />
  )
}
