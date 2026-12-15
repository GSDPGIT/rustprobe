import { useState, type ComponentProps, type ReactNode } from "react"
import { Popover as RadixPopover } from "radix-ui"
import { floatingMotion, cn } from "@/lib/mergeClasses"

const POPOVER_CLS = [
  "z-50 w-72 origin-(--radix-popover-content-transform-origin) rounded-md border bg-popover p-4 text-popover-foreground shadow-md outline-hidden",
  floatingMotion,
]

type PanelProps = ComponentProps<typeof RadixPopover.Content>
type Overlay = PanelProps & {
  anchor: React.ReactElement
  open: boolean
  onOpenChange: (value: boolean) => void
  trigger?: boolean
}

// Completion inputs own focus. Action buttons instead delegate opening,
// dismissal and focus restoration to the trigger.
export function AnchorPanel({ anchor, open, onOpenChange, trigger, className, ...content }: Overlay) {
  const Target = trigger ? RadixPopover.Trigger : RadixPopover.Anchor
  return <RadixPopover.Root data-slot="popover" open={open} onOpenChange={onOpenChange}>
    <Target data-slot={trigger ? "popover-trigger" : "popover-anchor"} asChild>{anchor}</Target>
    <RadixPopover.Portal>
      <RadixPopover.Content data-slot="popover-content" sideOffset={4} align="center"
        {...content} className={cn(POPOVER_CLS, className)} />
    </RadixPopover.Portal>
  </RadixPopover.Root>
}

// Mount the floating panel on first activation. Keep its trigger afterwards
// so Escape, outside clicks and focus restoration stay under Radix control.
export function ActionMenu<T>({ trigger, onSelect, children, ...panel }: {
  trigger: Omit<ComponentProps<"button">, "onClick">
  onSelect: (value: T) => void
  children: (select: (value: T) => void) => ReactNode
} & Pick<PanelProps, "align" | "side" | "className">) {
  const [open, setOpen] = useState<boolean>()
  const button = { ...trigger, "data-slot": "popover-trigger" }
  if (open === undefined) {
    return <button {...button} data-state="closed" aria-haspopup="dialog" aria-expanded={false} onClick={() => setOpen(true)} />
  }
  const choose = (value: T) => {
    setOpen(false)
    onSelect(value)
  }
  return <AnchorPanel {...panel} trigger anchor={<button {...button} />} open={open} onOpenChange={setOpen}>
    {children(choose)}
  </AnchorPanel>
}
