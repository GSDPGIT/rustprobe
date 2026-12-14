import type { ComponentProps } from "react"
import { Label as RadixLabel } from "radix-ui"
import { cn } from "@/lib/mergeClasses"

const LABEL_BASE = [
  "flex items-center gap-2 text-sm leading-none font-medium select-none",
  "group-data-[disabled=true]:pointer-events-none group-data-[disabled=true]:opacity-50",
  "peer-disabled:cursor-not-allowed peer-disabled:opacity-50",
]

export function Label({ className, ...rest }: ComponentProps<typeof RadixLabel.Root>) {
  return <RadixLabel.Root data-slot="label" className={cn(LABEL_BASE, className)} {...rest} />
}
