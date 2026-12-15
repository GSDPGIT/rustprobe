import { Flow } from "./layout"
import type { ComponentProps, ReactNode } from "react"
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

export function Card({ variant = "default", className, ...rest }: CardProps) {
  return <div data-slot="card" className={cn(CARD_BASE, variants[variant], className)} {...rest} />
}

type SettingsProps = {
  title: string
  description?: ReactNode
  caption?: ReactNode
  icon?: ReactNode
  adornment?: ReactNode
  tight?: boolean
  relaxed?: boolean
  numeric?: boolean
  children: ReactNode
}

export const SettingsPanel = ({
  title, description, relaxed, numeric, children, icon, adornment, tight, caption,
}: SettingsProps) => {
  const heading = <h3 className="text-sm font-medium">{title}</h3>
  const detail = cn("mt-1 text-xs text-muted-foreground", relaxed && "leading-relaxed", numeric && "tnum")
  return (
    <Card variant="panel">
      <div>
        {icon || adornment != null
          ? <Flow gap={tight ? 1.5 : 2}>{icon}{heading}{adornment}</Flow>
          : heading}
        {caption ?? <p className={detail}>{description}</p>}
      </div>
      {children}
    </Card>
  )
}
