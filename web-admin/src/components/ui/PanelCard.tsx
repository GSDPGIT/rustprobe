import { createElement } from "react"
import type { ComponentProps } from "react"
import { cn } from "@/lib/mergeClasses"

const CARD_BASE = [
  "flex flex-col gap-6 rounded-xl border border-border/80 bg-card py-6 text-card-foreground",
  "shadow-[0_1px_2px_rgba(0,0,0,0.04)]",
  "dark:border-white/[0.08] dark:bg-card/95 dark:shadow-[inset_0_1px_0_0_rgba(255,255,255,0.05),0_2px_8px_rgba(0,0,0,0.24)]",
]

const variants = {
  default: "",
  panel: "gap-4 p-5",
  table: "overflow-x-auto p-0",
}

type CardProps = ComponentProps<"div"> & { variant?: keyof typeof variants }

export const Card = (props: CardProps) => panelCard(props)
export function panelCard({ variant = "default", className, ...rest }: CardProps, ...slots: React.ReactNode[]) {
  const classes = cn(CARD_BASE, variants[variant], className)
  return createElement("div", { "data-slot": "card", className: classes, ...rest }, ...slots)
}
