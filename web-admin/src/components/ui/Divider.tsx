import type { ComponentProps } from "react"
import { Separator as RadixSeparator } from "radix-ui"
import { cn } from "@/lib/mergeClasses"

const SEP_BASE = [
  "shrink-0 bg-border",
  "data-[orientation=horizontal]:h-px data-[orientation=horizontal]:w-full",
  "data-[orientation=vertical]:h-full data-[orientation=vertical]:w-px",
]

type RuleProps = ComponentProps<typeof RadixSeparator.Root>
export const Separator = ({ className, orientation = "horizontal", decorative = true, ...props }: RuleProps) => (
  <RadixSeparator.Root
    data-slot="separator"
    orientation={orientation}
    decorative={decorative}
    {...props}
    className={cn(SEP_BASE, className)}
  />
)
