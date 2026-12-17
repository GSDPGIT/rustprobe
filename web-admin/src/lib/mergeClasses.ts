import { type ClassValue, clsx } from "clsx"
import { twMerge as mergeTw } from "tailwind-merge"

export const cn = (...inputs: ClassValue[]) => mergeTw(clsx(inputs))

// Variants share foreground/background pairs; interactive states are
// applied only by the button, never by static badges.
export const fill = {
  primary: "bg-primary text-primary-foreground",
  secondary: "bg-secondary text-secondary-foreground",
  accentHover: "hover:bg-accent hover:text-accent-foreground",
}

export const iconRules = "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"

export const focusOutline = "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50"
export const focusRing = [
  focusOutline,
  "aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 aria-invalid:border-destructive",
]

export const closeMotion =
  "data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95"
export const zoomMotion = [
  "data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95",
  closeMotion,
]

export const slideMotion =
  "data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2"
export const floatingMotion = [...zoomMotion, slideMotion]
