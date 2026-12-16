import type { ComponentProps } from "react"
import { CheckIcon, ChevronDownIcon, ChevronUpIcon } from "lucide-react"
import { Select as RadixSelect } from "radix-ui"
import { iconRules, focusRing, floatingMotion, cn } from "@/lib/mergeClasses"

const iconStyle = [iconRules, "[&_svg:not([class*='text-'])]:text-muted-foreground"]
const TRIGGER_CLS = [
  "flex w-fit items-center justify-between gap-2 rounded-md border border-input bg-transparent px-3 py-2 text-sm whitespace-nowrap",
  "shadow-xs transition-[color,box-shadow] outline-none dark:bg-input/30 dark:hover:bg-input/50",
  "data-[placeholder]:text-muted-foreground data-[size=default]:h-9",
  "*:data-[slot=select-value]:line-clamp-1 *:data-[slot=select-value]:flex *:data-[slot=select-value]:items-center *:data-[slot=select-value]:gap-2",
  focusRing,
  "disabled:cursor-not-allowed disabled:opacity-50",
  iconStyle,
]

const CONTENT_CLS = [
  "relative z-50 max-h-(--radix-select-content-available-height) min-w-[8rem] origin-(--radix-select-content-transform-origin)",
  "overflow-x-hidden overflow-y-auto rounded-md border bg-popover text-popover-foreground shadow-md",
  floatingMotion,
]

const POPPER_SHIFT =
  "data-[side=bottom]:translate-y-1 data-[side=left]:-translate-x-1 data-[side=right]:translate-x-1 data-[side=top]:-translate-y-1"

const ITEM_CLS = [
  "relative flex w-full cursor-default items-center gap-2 rounded-sm py-1.5 pr-8 pl-2 text-sm outline-hidden select-none",
  "focus:bg-accent focus:text-accent-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50",
  iconStyle,
  "*:[span]:last:flex *:[span]:last:items-center *:[span]:last:gap-2",
]

type ChoiceProps = ComponentProps<typeof RadixSelect.Root> &
  Pick<ComponentProps<typeof RadixSelect.Value>, "placeholder"> & {
  label?: ComponentProps<typeof RadixSelect.Trigger>["aria-label"]
  triggerClass?: string
  display?: ComponentProps<typeof RadixSelect.Value>["children"]
  align?: ComponentProps<typeof RadixSelect.Content>["align"]
}

const triggerIcon = <RadixSelect.Icon asChild><ChevronDownIcon className="size-4 opacity-50" /></RadixSelect.Icon>
const scrollStyle = "flex cursor-default items-center justify-center py-1"
const scrollButton = (up: boolean) => {
  const Control = up ? RadixSelect.ScrollUpButton : RadixSelect.ScrollDownButton
  const Icon = up ? ChevronUpIcon : ChevronDownIcon
  const slot = up ? "select-scroll-up-button" : "select-scroll-down-button"
  return <Control data-slot={slot} className={scrollStyle}><Icon className="size-4" /></Control>
}

// These decorations contain no instance state. Radix still supplies the
// per-menu context when each instance is mounted.
const scrollUp = scrollButton(true)
const scrollDown = scrollButton(false)
const selectionMark = (
  <span data-slot="select-item-indicator" className="absolute right-2 flex size-3.5 items-center justify-center">
    <RadixSelect.ItemIndicator><CheckIcon className="size-4" /></RadixSelect.ItemIndicator>
  </span>
)

export const Choice = ({
  label, triggerClass = "w-full", placeholder, display, align, children, ...props
}: ChoiceProps) => (
  <RadixSelect.Root data-slot="select" {...props}>
    <RadixSelect.Trigger
      data-slot="select-trigger"
      data-size="default"
      aria-label={label}
      className={cn(TRIGGER_CLS, triggerClass)}
    >
      <RadixSelect.Value data-slot="select-value" placeholder={placeholder}>{display}</RadixSelect.Value>
      {triggerIcon}
    </RadixSelect.Trigger>
    <SelectContent align={align}>{children}</SelectContent>
  </RadixSelect.Root>
)

const SelectContent = ({ children, align = "center" }: Pick<ChoiceProps, "children" | "align">) => (
  <RadixSelect.Portal>
    <RadixSelect.Content
      data-slot="select-content"
      position="popper" align={align}
      className={cn(CONTENT_CLS, POPPER_SHIFT)}
    >
      {scrollUp}
      <RadixSelect.Viewport
        className="p-1 h-[var(--radix-select-trigger-height)] w-full min-w-[var(--radix-select-trigger-width)] scroll-my-1"
      >
        {children}
      </RadixSelect.Viewport>
      {scrollDown}
    </RadixSelect.Content>
  </RadixSelect.Portal>
)

export const SelectItem = ({ className, children, ...rest }: ComponentProps<typeof RadixSelect.Item>) => (
  <RadixSelect.Item data-slot="select-item" className={cn(ITEM_CLS, className)} {...rest}>
    {selectionMark}
    <RadixSelect.ItemText>{children}</RadixSelect.ItemText>
  </RadixSelect.Item>
)

// Build immutable options once for fixed menus. Custom swatches and node
// labels continue to use SelectItem directly.
export const choices = (options: readonly (readonly [string, string])[]) =>
  options.map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)
