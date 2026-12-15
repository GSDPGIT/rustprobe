import { FlexItem, Flow, Stack } from "@/components/ui/layout"
import { Choice, SelectItem } from "@/components/ui/ChoiceMenu"
import { Button, Card, Input, Label, Switch } from "@/components/ui"
import { HintBubble } from "@/components/ui/HintBubble"
import { DialogFooter, Modal, type Dismiss } from "@/components/ui/ModalFrame"
import { useRef, useId, useState, type ComponentProps, type ReactNode } from "react"
import { ChevronRight, CircleQuestionMark } from "lucide-react"
import { savedNotice, showFailure } from "@/lib/useDialogSave"

// Clear the native input before dispatch: importing the same file again
// must raise another change event, including after a rejected import.
export function useFileChoice(accept: string) {
  const ref = useRef<HTMLInputElement>(null)
  const open = () => ref.current?.click()
  const input = (choose: (file: File) => void, cancel?: () => void) => (
    <input ref={ref} type="file" accept={accept} className="hidden" onChange={event => {
      const file = event.currentTarget.files?.[0]
      event.currentTarget.value = ""
      if (file) choose(file)
      else cancel?.()
    }} />
  )
  return { open, input }
}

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

export const copy = (text: string, done = "已复制", after?: () => void, failure = "复制失败") => {
  const success = () => savedNotice(done, after)
  const reject = () => showFailure(failure)
  if (navigator.clipboard) void navigator.clipboard.writeText(text).then(success, reject)
  else if (clipboardFallback(text)) success()
  else reject()
}

type SinglePick<K extends string> = { value: K; onPick: (key: K) => void }
type SegmentProps<K extends string> = SinglePick<K> & {
  label: string; options: readonly { key: K; label: ReactNode }[]
}

const segmentStyle = (active: boolean) => `rounded-md px-3 py-1 text-sm transition-colors ${active ? "bg-background font-medium shadow-sm" : "text-foreground/65 hover:text-foreground"}`
export const Segments = <K extends string>({ label, options, value, onPick }: SegmentProps<K>) => (
  <Flow wrap role="group" aria-label={label} align="stretch" gap={0.5} className="w-fit max-w-full rounded-lg bg-muted p-0.5">
    {options.map(({ key, label: caption }) => (
      <button key={key} type="button" aria-pressed={value === key} onClick={() => onPick(key)} className={segmentStyle(value === key)}>
        {caption}
      </button>
    ))}
  </Flow>
)

export const Command = ({ className = "", children }: { className?: string; children: ReactNode }) => (
  <pre className={`overflow-auto whitespace-pre-wrap break-all rounded-lg border bg-muted/40 p-3 text-xs leading-relaxed select-all ${className}`}>{children}</pre>
)

export function Help({ children, width = "max-w-64" }: { children: ReactNode; width?: string }) {
  const [shown, setShown] = useState(false)
  const trigger = (
    <button type="button" aria-label="说明" className="text-muted-foreground hover:text-foreground"
      onPointerDown={event => event.preventDefault()}
      onClick={event => { event.preventDefault(); setShown(true) }}>
      <CircleQuestionMark className="size-3.5" />
    </button>
  )
  const className = `${width} space-y-1 text-left text-wrap break-keep wrap-anywhere`
  return <HintBubble open={shown} onOpenChange={setShown}
    trigger={{ asChild: true, children: trigger }} content={{ collisionPadding: 16, className, children }}
  />
}

type Caption = { label: string; hint?: string; help?: ReactNode; helpWidth?: string }
type FieldOptions = Caption & { action?: ReactNode; className?: string }
const helpFor = ({ help, helpWidth }: Caption) => help && <Help width={helpWidth}>{help}</Help>
const hintFor = ({ hint }: Caption) => hint && (
  <p className="text-xs leading-relaxed text-muted-foreground break-keep wrap-anywhere">{hint}</p>
)

const fieldHeading = (caption: Caption, action?: ReactNode) => {
  const heading = <Flow gap={1.5}><Label className="text-sm font-medium">{caption.label}</Label>{helpFor(caption)}</Flow>
  return action ? <Flow split gap={0}>{heading}{action}</Flow> : heading
}

export const Field = ({ action, className, children, ...caption }: React.PropsWithChildren<FieldOptions>) => (
  <Stack space={2} className={className}>
    {fieldHeading(caption, action)}
    {children}
    {hintFor(caption)}
  </Stack>
)

export const SegmentField = <K extends string>({
  label, groupLabel = label, options, value, onPick, ...caption
}: FieldOptions & SegmentProps<K> & { groupLabel?: string }) => (
  <Field label={label} {...caption}>
    <Segments label={groupLabel} {...{ options, value, onPick }} />
  </Field>
)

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

type Catalog<K extends string> = SinglePick<K> & { catalog: Record<K, { label: string }> }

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

export const FormActions = ({ onClose, locked, inset, children }: React.PropsWithChildren<Dismiss & { inset?: boolean }>) => (
  <DialogFooter className={inset ? "border-t px-6 py-4" : "border-t pt-4"}>
    <Button type="button" variant="ghost" disabled={locked} onClick={onClose}>取消</Button>
    {children}
  </DialogFooter>
)

type EditorProps = Dismiss & React.PropsWithChildren<{
  title: ReactNode; description?: ReactNode; maxWidth?: string; preventAutoFocus?: boolean
  descriptionClass?: string; noValidate?: boolean; saving?: boolean
  onSubmit: (event: React.FormEvent) => void
  submitLabel?: string; submitDisabled?: boolean; submitContent?: ReactNode
}>

export const DialogFormShell = ({
  maxWidth = "sm:max-w-md", descriptionClass = "tnum leading-relaxed", noValidate, saving,
  onSubmit, submitLabel, submitDisabled, submitContent, children, ...modal
}: EditorProps) => (
  <Modal {...modal} className={maxWidth} descriptionClass={descriptionClass}>
    <form noValidate={noValidate} className="space-y-4" onSubmit={onSubmit}>
      {children}
      <FormActions onClose={modal.onClose} locked={modal.locked}>
        <Button type="submit" disabled={saving || submitDisabled} className={submitContent ? "max-w-full gap-0" : undefined}>{saving ? "保存中…" : submitContent ?? submitLabel}</Button>
      </FormActions>
    </form>
  </Modal>
)

type ConfirmProps = Dismiss & React.PropsWithChildren<{
  title: string; description: string; confirmLabel: string; busy?: boolean; onConfirm: () => void
}>
export const ConfirmDialog = ({ confirmLabel, busy, onConfirm, children, ...modal }: ConfirmProps) => (
  <Modal {...modal} className="sm:max-w-md" descriptionClass="leading-relaxed">
    {children}
    <FormActions onClose={modal.onClose} locked={modal.locked}>
      <Button variant="destructive" onClick={onConfirm} disabled={busy}>{confirmLabel}</Button>
    </FormActions>
  </Modal>
)

type FoldOptions = {
  defaultOpen?: boolean; onOpen?: () => void; muted?: boolean; selectable?: boolean
  heading: ReactNode; children: ReactNode
}
const summaryBase = "flex cursor-pointer list-none items-center justify-between gap-3 rounded-md outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 [&::-webkit-details-marker]:hidden"
export const Disclosure = ({ defaultOpen, onOpen, muted, selectable, heading, children }: FoldOptions) => (
  <details open={defaultOpen} onToggle={onOpen ? event => { if (event.currentTarget.open) onOpen() } : undefined}
    className={muted ? "group border-t pt-3" : "group"}>
    <summary className={`${summaryBase}${muted ? " text-xs text-muted-foreground" : selectable ? "" : " select-none"}`}>
      {heading}
    </summary>
    {children}
  </details>
)

export function AdvancedFold({ title, summary, badge, defaultOpen = false, variant = "card", onOpen, className = "", children }: { title: ReactNode; summary?: ReactNode; badge?: ReactNode; defaultOpen?: boolean; variant?: "card" | "inline"; onOpen?: () => void; className?: string; children: ReactNode }) {
  const inner = (
    <Disclosure {...{ defaultOpen, onOpen }} heading={<>
        <FlexItem grow>
          <Flow className="text-sm font-medium">
            <ChevronRight className="size-4 shrink-0 text-muted-foreground transition-transform duration-150 group-open:rotate-90" />
            <span className="truncate">{title}</span>
          </Flow>
          {summary && <p className="mt-1 pl-6 text-xs leading-relaxed text-muted-foreground">{summary}</p>}
        </FlexItem>
        {badge && <div className="shrink-0">{badge}</div>}
    </>}>
      <Stack className="mt-4 border-t pt-4">{children}</Stack>
    </Disclosure>
  )
  return variant === "inline" ? <div className={`rounded-xl border bg-muted/25 px-4 py-3 ${className}`}>{inner}</div> : <Card className={`p-5 ${className}`}>{inner}</Card>
}
