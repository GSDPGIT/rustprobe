import { Button } from "./ActionButton"
import { Flow } from "./layout"
import type { ComponentProps, ReactNode } from "react"
import { XIcon } from "lucide-react"
import { Dialog as RadixDialog } from "radix-ui"
import { iconRules, zoomMotion, cn } from "@/lib/mergeClasses"

const OVERLAY_CLS = [
  "fixed inset-0 z-50 bg-black/50",
  "data-[state=open]:animate-in data-[state=open]:fade-in-0",
  "data-[state=closed]:animate-out data-[state=closed]:fade-out-0",
]

const CONTENT_CLS = [
  "fixed top-[50%] left-[50%] z-50 grid w-full max-w-[calc(100%-2rem)] sm:max-w-lg",
  "max-h-[calc(100dvh-2rem)] overflow-y-auto translate-x-[-50%] translate-y-[-50%]",
  "gap-4 rounded-lg border bg-background p-6 shadow-lg duration-200 outline-none",
  ...zoomMotion,
]

const CLOSE_BTN_CLS = [
  "absolute top-4 right-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100",
  "focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none",
  "data-[state=open]:bg-accent data-[state=open]:text-muted-foreground",
  iconRules,
]

export type Dismiss = { onClose: () => void; locked?: boolean }

type ModalProps = Dismiss & {
  className: string
  title: ReactNode
  titleClass?: string
  description?: ReactNode
  descriptionClass?: string
  tabs?: ReactNode
  children: ComponentProps<typeof RadixDialog.Content>["children"]
  nestedDialog?: ComponentProps<typeof RadixDialog.Root>["children"]
  preventAutoFocus?: boolean
}

type FrameProps = Dismiss & Pick<ModalProps, "preventAutoFocus" | "nestedDialog" | "className" | "children"> & { drawer?: boolean }

export const DialogFrame = ({
  className, nestedDialog, onClose, locked, preventAutoFocus, drawer, ...content
}: FrameProps) => (
  <RadixDialog.Root data-slot={drawer ? undefined : "dialog"} open onOpenChange={open => { if (!open && !locked) onClose() }}>
    <RadixDialog.Portal data-slot={drawer ? undefined : "dialog-portal"}>
      <RadixDialog.Overlay data-slot={drawer ? undefined : "dialog-overlay"} className={cn(OVERLAY_CLS, drawer && "backdrop-blur-[1px]")} />
      <RadixDialog.Content
        data-slot={drawer ? undefined : "dialog-content"}
        className={drawer ? className : cn(CONTENT_CLS, className)}
        onOpenAutoFocus={preventAutoFocus ? (event) => event.preventDefault() : undefined}
        {...content}
      />
    </RadixDialog.Portal>
    {nestedDialog}
  </RadixDialog.Root>
)

export const Modal = ({ children, title, titleClass, description, descriptionClass, tabs, ...frame }: ModalProps) => (
  <DialogFrame {...frame}>
    <Flow data-slot="dialog-header" column align="stretch" gap={tabs ? 3 : 2}
      className={cn("text-center sm:text-left", tabs && "border-b px-6 pt-6 pb-4")}>
      <RadixDialog.Title data-slot="dialog-title" className={cn("text-lg leading-none font-semibold", titleClass)}>
        {title}
      </RadixDialog.Title>
      {description && (
        <RadixDialog.Description data-slot="dialog-description" className={cn("text-sm text-muted-foreground", descriptionClass)}>
          {description}
        </RadixDialog.Description>
      )}
      {tabs}
    </Flow>
    {children}
    <RadixDialog.Close data-slot="dialog-close" className={cn(CLOSE_BTN_CLS)}>
      <XIcon />
      <span className="sr-only">关闭</span>
    </RadixDialog.Close>
  </DialogFrame>
)

export const DialogFooter = ({ className, ...props }: ComponentProps<"div">) => (
  <div
    data-slot="dialog-footer"
    className={cn("flex flex-col-reverse gap-2 sm:flex-row sm:justify-end", className)}
    {...props}
  />
)

type CloseActions = React.PropsWithChildren<Dismiss & {
  variant: "operations" | "deployment" | "editor" | "inset"
  tools?: ReactNode
}>

const footers = {
  operations: "border-t pt-3",
  deployment: undefined,
  editor: "border-t pt-4",
  inset: "border-t px-6 py-4",
}

export const CloseFooter = ({ onClose, locked, variant, tools, children }: CloseActions) => (
  <DialogFooter className={tools ? "flex-row flex-wrap items-center gap-1.5 border-t pt-4" : footers[variant]}>
    {tools}
    <Button type={variant === "deployment" ? undefined : "button"} variant="ghost" disabled={locked} onClick={onClose}>
      {variant === "editor" || variant === "inset" ? "取消" : "关闭"}
    </Button>
    {children}
  </DialogFooter>
)
