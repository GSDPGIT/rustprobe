import type { ComponentProps } from "react"
import { CheckIcon, ChevronDownIcon, ChevronUpIcon } from "lucide-react"
import { Select as RadixSelect } from "radix-ui"
import { cn } from "@/lib/mergeClasses"

const TRIGGER_CLS = [
  "flex w-fit items-center justify-between gap-2 rounded-md border border-input bg-transparent px-3 py-2 text-sm whitespace-nowrap",
  "shadow-xs transition-[color,box-shadow] outline-none dark:bg-input/30 dark:hover:bg-input/50",
  "data-[placeholder]:text-muted-foreground data-[size=default]:h-9",
  "*:data-[slot=select-value]:line-clamp-1 *:data-[slot=select-value]:flex *:data-[slot=select-value]:items-center *:data-[slot=select-value]:gap-2",
  "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50",
  "disabled:cursor-not-allowed disabled:opacity-50",
  "aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40",
  "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4 [&_svg:not([class*='text-'])]:text-muted-foreground",
]

const CONTENT_CLS = [
  "relative z-50 max-h-(--radix-select-content-available-height) min-w-[8rem] origin-(--radix-select-content-transform-origin)",
  "overflow-x-hidden overflow-y-auto rounded-md border bg-popover text-popover-foreground shadow-md",
  "data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95",
  "data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95",
  "data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2",
]

const POPPER_SHIFT =
  "data-[side=bottom]:translate-y-1 data-[side=left]:-translate-x-1 data-[side=right]:translate-x-1 data-[side=top]:-translate-y-1"

const ITEM_CLS = [
  "relative flex w-full cursor-default items-center gap-2 rounded-sm py-1.5 pr-8 pl-2 text-sm outline-hidden select-none",
  "focus:bg-accent focus:text-accent-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50",
  "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4 [&_svg:not([class*='text-'])]:text-muted-foreground",
  "*:[span]:last:flex *:[span]:last:items-center *:[span]:last:gap-2",
]

type ChoiceProps = ComponentProps<typeof RadixSelect.Root> & {
  label?: string
  triggerClass?: string
  placeholder?: string
  display?: ComponentProps<typeof RadixSelect.Value>["children"]
  align?: ComponentProps<typeof RadixSelect.Content>["align"]
}

export function Choice({
  label, triggerClass = "w-full", placeholder, display, align, children, ...props
}: ChoiceProps) {
  return (
    <RadixSelect.Root data-slot="select" {...props}>
      <RadixSelect.Trigger
        data-slot="select-trigger"
        data-size="default"
        aria-label={label}
        className={cn(TRIGGER_CLS, triggerClass)}
      >
        <RadixSelect.Value data-slot="select-value" placeholder={placeholder}>{display}</RadixSelect.Value>
        <RadixSelect.Icon asChild>
          <ChevronDownIcon className="size-4 opacity-50" />
        </RadixSelect.Icon>
      </RadixSelect.Trigger>
      <SelectContent align={align}>{children}</SelectContent>
    </RadixSelect.Root>
  )
}

function SelectContent({ children, align = "center" }: Pick<ChoiceProps, "children" | "align">) {
  return (
    <RadixSelect.Portal>
      <RadixSelect.Content
        data-slot="select-content"
        position="popper"
        align={align}
        className={cn(CONTENT_CLS, POPPER_SHIFT)}
      >
        <RadixSelect.ScrollUpButton data-slot="select-scroll-up-button" className="flex cursor-default items-center justify-center py-1">
          <ChevronUpIcon className="size-4" />
        </RadixSelect.ScrollUpButton>
        <RadixSelect.Viewport
          className="p-1 h-[var(--radix-select-trigger-height)] w-full min-w-[var(--radix-select-trigger-width)] scroll-my-1"
        >
          {children}
        </RadixSelect.Viewport>
        <RadixSelect.ScrollDownButton data-slot="select-scroll-down-button" className="flex cursor-default items-center justify-center py-1">
          <ChevronDownIcon className="size-4" />
        </RadixSelect.ScrollDownButton>
      </RadixSelect.Content>
    </RadixSelect.Portal>
  )
}

export function SelectItem({ className, children, ...rest }: ComponentProps<typeof RadixSelect.Item>) {
  return (
    <RadixSelect.Item data-slot="select-item" className={cn(ITEM_CLS, className)} {...rest}>
      <span data-slot="select-item-indicator" className="absolute right-2 flex size-3.5 items-center justify-center">
        <RadixSelect.ItemIndicator>
          <CheckIcon className="size-4" />
        </RadixSelect.ItemIndicator>
      </span>
      <RadixSelect.ItemText>{children}</RadixSelect.ItemText>
    </RadixSelect.Item>
  )
}
