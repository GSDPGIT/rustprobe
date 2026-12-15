import type { ComponentProps } from "react"
import { cn } from "@/lib/mergeClasses"

export const Skeleton = ({ className, ...rest }: ComponentProps<"div">) =>
  <div data-slot="skeleton" className={cn("animate-pulse rounded-md bg-accent", className)} {...rest} />
