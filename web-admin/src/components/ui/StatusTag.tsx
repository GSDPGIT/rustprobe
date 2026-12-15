import type { ComponentProps } from "react"
import { cn, focusRing } from "@/lib/mergeClasses"

const baseStyle = [
  "inline-flex w-fit shrink-0 items-center justify-center gap-1 overflow-hidden",
  "rounded-full border border-transparent px-2 py-0.5 text-xs font-medium whitespace-nowrap",
  "transition-[color,box-shadow] [&>svg]:pointer-events-none [&>svg]:size-3",
  focusRing,
]

const variantStyles = {
  default: "bg-primary text-primary-foreground",
  secondary: "bg-secondary text-secondary-foreground",
  outline: "border-border text-foreground",
}

type BadgeProps = ComponentProps<"span"> & { variant?: keyof typeof variantStyles | null }

export function badgeProps(variant: BadgeProps["variant"] = "default", className?: string) {
  return {
    "data-slot": "badge",
    "data-variant": variant,
    className: cn(baseStyle, variant && variantStyles[variant], className),
  }
}

export function Badge({ className, variant, ...rest }: BadgeProps) {
  return <span {...badgeProps(variant, className)} {...rest} />
}
