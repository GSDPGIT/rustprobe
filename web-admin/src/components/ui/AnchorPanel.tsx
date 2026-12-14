import { useState, type ComponentProps, type ReactNode } from "react"
import { Popover as RadixPopover } from "radix-ui"
import { cn } from "@/lib/mergeClasses"

const POPOVER_CLS = [
  "z-50 w-72 origin-(--radix-popover-content-transform-origin) rounded-md border bg-popover p-4 text-popover-foreground shadow-md outline-hidden",
  "data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95",
  "data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95",
  "data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2",
]

export function Popover(props: ComponentProps<typeof RadixPopover.Root>) {
  return <RadixPopover.Root data-slot="popover" {...props} />
}

export function PopoverTrigger(props: ComponentProps<typeof RadixPopover.Trigger>) {
  return <RadixPopover.Trigger data-slot="popover-trigger" {...props} />
}

// Mount the floating panel on first activation. Keep its trigger afterwards
// so Escape, outside clicks and focus restoration stay under Radix control.
export function ActionMenu<T>({ trigger, onSelect, children, ...panel }: {
  trigger: Omit<ComponentProps<"button">, "onClick">
  onSelect: (value: T) => void
  children: (select: (value: T) => void) => ReactNode
} & Pick<ComponentProps<typeof PopoverContent>, "align" | "side" | "className">) {
  const [open, setOpen] = useState<boolean>()
  const button = { ...trigger, "data-slot": "popover-trigger" }
  if (open === undefined) {
    return <button {...button} data-state="closed" aria-haspopup="dialog" aria-expanded={false} onClick={() => setOpen(true)} />
  }
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild><button {...button} /></PopoverTrigger>
      <PopoverContent {...panel}>
        {children((value) => { setOpen(false); onSelect(value) })}
      </PopoverContent>
    </Popover>
  )
}

export function PopoverAnchor(props: ComponentProps<typeof RadixPopover.Anchor>) {
  return <RadixPopover.Anchor data-slot="popover-anchor" {...props} />
}

export function PopoverContent({
  className,
  align = "center",
  sideOffset = 4,
  ...rest
}: ComponentProps<typeof RadixPopover.Content>) {
  return (
    <RadixPopover.Portal>
      <RadixPopover.Content
        data-slot="popover-content"
        align={align}
        sideOffset={sideOffset}
        className={cn(POPOVER_CLS, className)}
        {...rest}
      />
    </RadixPopover.Portal>
  )
}
