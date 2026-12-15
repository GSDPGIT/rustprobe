import { useId, useState, type ComponentProps, type ReactNode } from "react"
import {
  Choice,
  SelectItem,
  FlexItem,
  Flow,
  Button,
  Card,
  DialogFooter,
  Input,
  Label,
  Modal,
  Stack,
  Switch,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui"
import { ChevronRight, CircleQuestionMark } from "lucide-react"
import { toast } from "sonner"

export const TEXT_BOX = "w-full min-w-0 rounded-md border border-input bg-transparent px-3 py-2 shadow-xs outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 dark:bg-input/30"
export const TEXTAREA = `${TEXT_BOX} font-mono text-xs`

function clipboardFallback(text: string) {
  const write = (event: ClipboardEvent) => {
    event.clipboardData?.setData("text/plain", text)
    event.preventDefault()
  }
  document.addEventListener("copy", write)
  try {
    return document.execCommand("copy")
  } finally {
    document.removeEventListener("copy", write)
  }
}

export function copy(text: string, done = "已复制") {
  const notify = (ok: boolean) => ok ? toast.success(done) : toast.error("复制失败")
  if (!navigator.clipboard) return notify(clipboardFallback(text))
  void navigator.clipboard.writeText(text).then(() => notify(true), () => notify(false))
}

export function Segments<K extends string>({ label, options, value, onPick }: { label: string; options: { key: K; label: ReactNode }[]; value: K; onPick: (key: K) => void }) {
  return (
    <Flow wrap role="group" aria-label={label} align="stretch" gap={0.5} className="w-fit max-w-full rounded-lg bg-muted p-0.5">
      {options.map(({ key, label: caption }) => {
        const selected = value === key
        return (
          <button key={key} type="button" aria-pressed={selected} onClick={() => onPick(key)} className={`rounded-md px-3 py-1 text-sm transition-colors ${selected ? "bg-background font-medium shadow-sm" : "text-foreground/65 hover:text-foreground"}`}>
            {caption}
          </button>
        )
      })}
    </Flow>
  )
}

export const Command = ({ className = "", children }: { className?: string; children: ReactNode }) => (
  <pre className={`overflow-auto whitespace-pre-wrap break-all rounded-lg border bg-muted/40 p-3 text-xs leading-relaxed select-all ${className}`}>{children}</pre>
)

export function Help({ children, width = "max-w-64" }: { children: ReactNode; width?: string }) {
  const [shown, setShown] = useState(false)
  return (
    <Tooltip open={shown} onOpenChange={setShown}>
      <TooltipTrigger asChild>
        <button type="button" aria-label="说明" className="text-muted-foreground hover:text-foreground" onPointerDown={(ev) => ev.preventDefault()} onClick={(ev) => { ev.preventDefault(); setShown(true) }}>
          <CircleQuestionMark className="size-3.5" />
        </button>
      </TooltipTrigger>
      <TooltipContent collisionPadding={16} className={`${width} space-y-1 text-left text-wrap break-keep wrap-anywhere`}>{children}</TooltipContent>
    </Tooltip>
  )
}

type Caption = {
  label: string
  hint?: string
  help?: ReactNode
  helpWidth?: string
}

type FieldProps = Caption & { action?: ReactNode; className?: string; children: ReactNode }
const helpFor = ({ help, helpWidth }: Caption) => help && <Help width={helpWidth}>{help}</Help>
const hintFor = ({ hint }: Caption) => hint && (
  <p className="text-xs leading-relaxed text-muted-foreground break-keep wrap-anywhere">{hint}</p>
)

export function Field({ action, className = "", children, ...caption }: FieldProps) {
  const heading = <Flow gap={1.5}><Label className="text-sm font-medium">{caption.label}</Label>{helpFor(caption)}</Flow>
  return (
    <div className={`space-y-2 ${className}`}>
      {action ? <Flow split gap={0}>{heading}{action}</Flow> : heading}
      {children}
      {hintFor(caption)}
    </div>
  )
}

type TextFieldProps = Caption & Omit<ComponentProps<typeof Input>, "children" | "onChange" | "value"> & {
  action?: ReactNode
  fieldClassName?: string
  value: string | number
  onValue: (value: string) => void
}

export const TextField = ({
  label, hint, help, helpWidth, action, fieldClassName, onValue, ...input
}: TextFieldProps) => (
  <Field {...{ label, hint, help, helpWidth, action }} className={fieldClassName}>
    <Input {...input} onChange={event => onValue(event.target.value)} />
  </Field>
)

// Identifiers are literal values, not prose. Keep case styling separate from
// normalization: controlled inputs must preserve the user's in-progress text.
const literalStyles = {
  plain: undefined,
  code: "font-mono text-xs",
  lower: "font-mono text-xs lowercase",
  upper: "uppercase",
}
export function LiteralField({ styleKey = "plain", ...props }: TextFieldProps & { styleKey?: keyof typeof literalStyles }) {
  return <TextField spellCheck={false} className={literalStyles[styleKey]} {...props} />
}

type ChoiceFieldProps = Omit<ComponentProps<typeof Choice>, "label"> & Pick<Caption, "label" | "hint"> & {
  triggerLabel?: string
}

export const ChoiceField = ({ label, hint, triggerLabel, ...choice }: ChoiceFieldProps) => (
  <Field label={label} hint={hint}>
    <Choice {...choice} label={triggerLabel} />
  </Field>
)

type Catalog<K extends string> = {
  catalog: Record<K, { label: string }>
  value: K
  onPick: (key: K) => void
}

export const CatalogField = <K extends string>({ catalog, value, onPick, ...caption }: Catalog<K> & Caption) => (
  <Field {...caption}>
    <Choice value={value} onValueChange={key => onPick(key as K)}>
      {(Object.keys(catalog) as K[]).map(key => <SelectItem key={key} value={key}>{catalog[key].label}</SelectItem>)}
    </Choice>
  </Field>
)

type SwitchValue = { checked: boolean; onChange: (on: boolean) => void; disabled?: boolean }

export function SwitchRow({ extra, checked, onChange, disabled, ...caption }: Caption & SwitchValue & { extra?: ReactNode }) {
  const labelId = useId()
  return (
    <Flow align="start">
      <Switch aria-labelledby={labelId} {...{ checked, disabled }} onCheckedChange={onChange} className="mt-0.5" />
      <Stack space={1}>
        <div className="text-sm leading-snug text-balance">
          <span id={labelId}>{caption.label}</span>
          {caption.help && <span className="ml-1.5 inline-flex align-middle">{helpFor(caption)}</span>}
        </div>
        {hintFor(caption)}
        {extra}
      </Stack>
    </Flow>
  )
}

type OptionProps = { title: ReactNode; hint?: ReactNode; below?: ReactNode } & (SwitchValue | { children: ReactNode })

export function OptionRow(props: OptionProps) {
  const { title, hint, below } = props
  const toggle = "checked" in props
  const Wrap = toggle ? "label" : "div"
  const control = toggle
    ? <Switch checked={props.checked} disabled={props.disabled} onCheckedChange={props.onChange} />
    : props.children
  return (
    <Flow column align="stretch" gap={0} className="rounded-lg border bg-muted/30 text-sm">
      <Wrap className={`flex flex-1 items-center justify-between gap-4 px-3 py-2.5 ${toggle ? "cursor-pointer" : ""}`}>
        <span><span className="block font-medium">{title}</span>{hint && <span className="mt-0.5 block text-xs text-muted-foreground">{hint}</span>}</span>
        {control}
      </Wrap>
      {below && <div className="border-t px-3 pt-3 pb-3.5">{below}</div>}
    </Flow>
  )
}

export function FormActions({ onClose, locked, inset, children }: {
  onClose: () => void; locked?: boolean; inset?: boolean; children: ReactNode
}) {
  return (
    <DialogFooter className={inset ? "border-t px-6 py-4" : "border-t pt-4"}>
      <Button type="button" variant="ghost" disabled={locked} onClick={onClose}>取消</Button>
      {children}
    </DialogFooter>
  )
}

export const DialogFormShell = ({
  title, description, maxWidth = "sm:max-w-md", locked = false, noValidate = false, preventAutoFocus = false,
  descriptionClass = "tnum leading-relaxed", saving = false,
  onClose, onSubmit, submitLabel, submitDisabled = false, submitContent, children,
}: {
  title: ReactNode; description?: ReactNode; maxWidth?: string; locked?: boolean; noValidate?: boolean; preventAutoFocus?: boolean
  descriptionClass?: string; saving?: boolean
  onClose: () => void; onSubmit: (e: React.FormEvent) => void; submitLabel?: string; submitDisabled?: boolean; submitContent?: ReactNode; children: ReactNode
}) => (
  <Modal
    onClose={onClose} locked={locked} preventAutoFocus={preventAutoFocus} className={maxWidth}
    title={title}
    description={description}
    descriptionClass={descriptionClass}
  >
    <form noValidate={noValidate} className="space-y-4" onSubmit={onSubmit}>
      {children}
      <FormActions onClose={onClose} locked={locked}>
        <Button type="submit" disabled={saving || submitDisabled} className={submitContent ? "max-w-full gap-0" : undefined}>{saving ? "保存中…" : submitContent ?? submitLabel}</Button>
      </FormActions>
    </form>
  </Modal>
)

export function ConfirmDialog({ title, description, confirmLabel, busy = false, locked = false, onClose, onConfirm, children }: { title: string; description: string; confirmLabel: string; busy?: boolean; locked?: boolean; onClose: () => void; onConfirm: () => void; children?: ReactNode }) {
  return (
    <Modal
      onClose={onClose} locked={locked} className="sm:max-w-md"
      title={title}
      description={description}
      descriptionClass="leading-relaxed"
    >
      {children}
      <FormActions onClose={onClose} locked={locked}>
        <Button variant="destructive" onClick={onConfirm} disabled={busy}>{confirmLabel}</Button>
      </FormActions>
    </Modal>
  )
}

export function AdvancedFold({ title, summary, badge, defaultOpen = false, variant = "card", onOpen, className = "", children }: { title: ReactNode; summary?: ReactNode; badge?: ReactNode; defaultOpen?: boolean; variant?: "card" | "inline"; onOpen?: () => void; className?: string; children: ReactNode }) {
  const inner = (
    <details open={defaultOpen} onToggle={(ev) => (ev.currentTarget as HTMLDetailsElement).open && onOpen?.()} className="group">
      <summary className="flex cursor-pointer list-none items-center justify-between gap-3 rounded-md select-none outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 [&::-webkit-details-marker]:hidden">
        <FlexItem grow>
          <Flow className="text-sm font-medium">
            <ChevronRight className="size-4 shrink-0 text-muted-foreground transition-transform duration-150 group-open:rotate-90" />
            <span className="truncate">{title}</span>
          </Flow>
          {summary && <p className="mt-1 pl-6 text-xs leading-relaxed text-muted-foreground">{summary}</p>}
        </FlexItem>
        {badge && <div className="shrink-0">{badge}</div>}
      </summary>
      <Stack className="mt-4 border-t pt-4">{children}</Stack>
    </details>
  )
  return variant === "inline" ? <div className={`rounded-xl border bg-muted/25 px-4 py-3 ${className}`}>{inner}</div> : <Card className={`p-5 ${className}`}>{inner}</Card>
}
