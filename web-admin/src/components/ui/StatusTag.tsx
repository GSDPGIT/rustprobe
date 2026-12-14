import type { ComponentProps } from "react"
import { cva, type VariantProps } from "class-variance-authority"
import { cn } from "@/lib/mergeClasses"

const badgeStyle = cva(
  [
    "inline-flex w-fit shrink-0 items-center justify-center gap-1 overflow-hidden",
    "rounded-full border border-transparent px-2 py-0.5 text-xs font-medium whitespace-nowrap",
    "transition-[color,box-shadow] [&>svg]:pointer-events-none [&>svg]:size-3",
    "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50",
    "aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40",
  ],
  {
    variants: {
      variant: {
        default: "bg-primary text-primary-foreground",
        secondary: "bg-secondary text-secondary-foreground",
        outline: "border-border text-foreground",
      },
    },
    defaultVariants: { variant: "default" },
  },
)

export function Badge({
  className,
  variant = "default",
  ...rest
}: ComponentProps<"span"> & VariantProps<typeof badgeStyle>) {
  return (
    <span
      data-slot="badge"
      data-variant={variant}
      className={cn(badgeStyle({ variant }), className)}
      {...rest}
    />
  )
}
