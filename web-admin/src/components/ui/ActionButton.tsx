import type { ComponentProps } from "react"
import { Slot } from "radix-ui"
import { cn, focusRing } from "@/lib/mergeClasses"

const baseStyle = [
  "inline-flex shrink-0 items-center justify-center gap-2 rounded-md text-sm font-medium whitespace-nowrap",
  "transition-all outline-none disabled:pointer-events-none disabled:opacity-50",
  focusRing,
  "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
]

const variantStyles = {
  default: "bg-primary text-primary-foreground hover:bg-primary/90",
  destructive:
    "bg-destructive text-white hover:bg-destructive/90 focus-visible:ring-destructive/20 dark:bg-destructive/60 dark:focus-visible:ring-destructive/40",
  outline:
    "border bg-background shadow-xs hover:bg-accent hover:text-accent-foreground dark:border-input dark:bg-input/30 dark:hover:bg-input/50",
  secondary: "bg-secondary text-secondary-foreground hover:bg-secondary/80",
  ghost: "hover:bg-accent hover:text-accent-foreground dark:hover:bg-accent/50",
}

const sizeStyles = {
  default: "h-9 px-4 py-2 has-[>svg]:px-3",
  xs: "h-6 gap-1 rounded-md px-2 text-xs has-[>svg]:px-1.5 [&_svg:not([class*='size-'])]:size-3",
  sm: "h-8 gap-1.5 rounded-md px-3 has-[>svg]:px-2.5",
  icon: "size-9",
}

type ButtonProps = ComponentProps<"button"> & {
  variant?: keyof typeof variantStyles | null
  size?: keyof typeof sizeStyles | null
  asChild?: boolean
}

export function buttonProps({ variant = "default", size = "default", className }: ButtonProps) {
  return {
    "data-slot": "button",
    "data-variant": variant,
    "data-size": size,
    className: cn(baseStyle, variant && variantStyles[variant], size && sizeStyles[size], className),
  }
}

export function Button({ asChild, className, variant, size, ...rest }: ButtonProps) {
  const Tag = asChild ? Slot.Root : "button"
  return <Tag {...buttonProps({ className, variant, size })} {...rest} />
}
