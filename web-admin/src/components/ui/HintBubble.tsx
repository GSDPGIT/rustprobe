import type { ComponentProps } from "react"
import { Tooltip as RadixTooltip } from "radix-ui"
import { cn, slideMotion, closeMotion } from "@/lib/mergeClasses"

const TOOLTIP_CLS = [
  "z-50 w-fit origin-(--radix-tooltip-content-transform-origin) rounded-md bg-foreground px-3 py-1.5 text-xs text-balance text-background",
  "animate-in fade-in-0 zoom-in-95",
  closeMotion,
  slideMotion,
]

const ARROW_CLS = "z-50 size-2.5 translate-y-[calc(-50%_-_2px)] rotate-45 rounded-[2px] bg-foreground fill-foreground"

export const TooltipProvider = ({ delayDuration = 0, ...rest }: ComponentProps<typeof RadixTooltip.Provider>) =>
  <RadixTooltip.Provider data-slot="tooltip-provider" delayDuration={delayDuration} {...rest} />

type HintProps = Pick<ComponentProps<typeof RadixTooltip.Root>, "open" | "onOpenChange" | "disableHoverableContent"> & {
  trigger: ComponentProps<typeof RadixTooltip.Trigger>
  content: ComponentProps<typeof RadixTooltip.Content>
}

export const HintBubble = ({ trigger, content, ...state }: HintProps) => (
  <RadixTooltip.Root data-slot="tooltip" {...state}>
    <RadixTooltip.Trigger data-slot="tooltip-trigger" {...trigger} />
    <RadixTooltip.Portal>
      <RadixTooltip.Content data-slot="tooltip-content" sideOffset={0} {...content} className={cn(TOOLTIP_CLS, content.className)}>
        {content.children}
        <RadixTooltip.Arrow className={ARROW_CLS} />
      </RadixTooltip.Content>
    </RadixTooltip.Portal>
  </RadixTooltip.Root>
)
