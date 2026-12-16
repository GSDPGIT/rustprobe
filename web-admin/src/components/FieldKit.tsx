import { cn } from "@/lib/mergeClasses"
import { FlexItem, Flow, Stack, flow } from "@/components/ui/layout"
import { Choice, SelectItem } from "@/components/ui/ChoiceMenu"
import { Button, Card, Input, Label, Switch, panelCard } from "@/components/ui"
import { HintBubble } from "@/components/ui/HintBubble"
import { DialogFooter, Modal, type Dismiss } from "@/components/ui/ModalFrame"
import { useRef, useId, useState, type ComponentProps, type ReactNode } from "react"
import { ChevronRight, CircleQuestionMark } from "lucide-react"
import { Segments, type SegmentProps, type SinglePick } from "./QuickControls"
export { copy, Segments } from "./QuickControls"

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

type SettingsProps = React.PropsWithChildren<{
  title: ReactNode
  description?: ReactNode
  caption?: ReactNode
  icon?: ReactNode
  adornment?: ReactNode
  tight?: boolean
  relaxed?: boolean
  numeric?: boolean
  width?: "shrink" | "grow"
  actions?: ReactNode
  summary?: ReactNode
}>

function panelHeading({
  title, description, relaxed, numeric, icon, adornment, tight, caption, width, actions, summary,
}: SettingsProps) {
  const heading = <h3 className="text-sm font-medium">{title}</h3>
  if (summary !== undefined) return <Flow wrap split>{heading}{summary}</Flow>
  const detail = cn("mt-1 text-xs text-muted-foreground", relaxed && "leading-relaxed", numeric && "tnum")
  const label = icon || adornment != null
    ? <Flow gap={tight ? 1.5 : 2}>{icon}{heading}{adornment}</Flow>
    : heading
  const classes = width === "grow" ? "min-w-0 flex-1" : width && "min-w-0"
  const intro = <div className={classes}>{label}{caption ?? <p className={detail}>{description}</p>}</div>
  return actions === undefined ? intro : <Flow wrap split align="start" gap={3}>{intro}{actions}</Flow>
}

export const SettingsPanel = (props: SettingsProps) => settingsPanel(props, props.children)

export const settingsPanel = (props: SettingsProps, ...slots: ReactNode[]) =>
  panelCard({ variant: "panel" }, panelHeading(props), ...slots)

type Caption = { label: string; hint?: string; help?: ReactNode; helpWidth?: string }
type FieldOptions = Caption & { action?: ReactNode; className?: string }
const helpFor = ({ help, helpWidth }: Caption) => help && <Help width={helpWidth}>{help}</Help>
const hintFor = ({ hint }: Caption) => hint && (
  <p className="text-xs leading-relaxed text-muted-foreground break-keep wrap-anywhere">{hint}</p>
)

// Share the label, action slot, control and hint across all field kinds.
// A composed field renders its control directly without a second component.
export function fieldBody({ action, className, ...caption }: FieldOptions, control: ReactNode, key?: string) {
  const heading = <Flow gap={1.5}><Label className="text-sm font-medium">{caption.label}</Label>{helpFor(caption)}</Flow>
  return <Stack key={key} space={2} className={className}>
    {action ? <Flow split gap={0}>{heading}{action}</Flow> : heading}
    {control}
    {hintFor(caption)}
  </Stack>
}

type MultilineProps = Pick<TextFieldProps, "action" | "onValue" | "className" | "placeholder" | "spellCheck">
  & Caption & { value: string; rows: number }

export const MultilineField = ({
  value, onValue, rows, placeholder, spellCheck, className = TEXTAREA, ...caption
}: MultilineProps) => fieldBody(
  caption,
  <textarea {...{ rows, placeholder, spellCheck, className, value }} onChange={e => onValue(e.target.value)} />,
)

export const SegmentField = <K extends string>({
  groupLabel, options, value, onPick, ...caption
}: FieldOptions & SegmentProps<K> & { groupLabel?: string }) => fieldBody(
  caption,
  <Segments label={groupLabel ?? caption.label} {...{ options, value, onPick }} />,
)

type TextFieldProps = Caption & Omit<ComponentProps<typeof Input>, "children" | "onChange" | "value"> & {
  action?: ReactNode
  fieldClassName?: string
  value: string | number
  onValue: (value: string) => void
}

export const TextField = ({
  label, hint, help, helpWidth, action, fieldClassName, onValue, ...input
}: TextFieldProps) => fieldBody(
  { label, hint, help, helpWidth, action, className: fieldClassName },
  <Input {...input} onChange={event => onValue(event.target.value)} />,
)

type PasswordProps = Omit<TextFieldProps, "type" | "autoComplete"> & { token?: boolean }
export const PasswordField = ({ token, ...input }: PasswordProps) =>
  <TextField type="password" autoComplete={token ? "off" : "new-password"} {...input} />

// Identifiers are literal values, not prose. Keep case styling separate from
// normalization: controlled inputs must preserve the user's in-progress text.
const literalStyles = {
  plain: undefined,
  code: "font-mono text-xs",
  lower: "font-mono text-xs lowercase",
  upper: "uppercase",
}
export const LiteralField = ({ styleKey = "plain", ...props }: TextFieldProps & { styleKey?: keyof typeof literalStyles }) =>
  <TextField spellCheck={false} className={literalStyles[styleKey]} {...props} />

type ChoiceFieldProps = Omit<ComponentProps<typeof Choice>, "label"> & Caption & { triggerLabel?: string }

export const ChoiceField = ({ label, hint, help, helpWidth, triggerLabel, ...choice }: ChoiceFieldProps) =>
  fieldBody({ label, hint, help, helpWidth }, <Choice {...choice} label={triggerLabel} />)

type Catalog<K extends string> = SinglePick<K> & { catalog: Record<K, { label: string }> }

export const CatalogField = <K extends string>({ catalog, value, onPick, ...caption }: Catalog<K> & Caption) =>
  fieldBody(caption, <Choice value={value} onValueChange={key => onPick(key as K)}>
    {(Object.keys(catalog) as K[]).map(key => <SelectItem key={key} value={key}>{catalog[key].label}</SelectItem>)}
  </Choice>)

type SwitchValue = { checked: boolean; onChange: (on: boolean) => void; disabled?: boolean }

export function SwitchRow({ extra, checked, onChange, disabled, ...caption }: Caption & SwitchValue & { extra?: ReactNode }) {
  const labelId = useId()
  return flow({ align: "start" },
    <Switch aria-labelledby={labelId} {...{ checked, disabled }} onCheckedChange={onChange} className="mt-0.5" />,
    <Stack space={1}>
      <div className="text-sm leading-snug text-balance">
        <span id={labelId}>{caption.label}</span>
        {caption.help && <span className="ml-1.5 inline-flex align-middle">{helpFor(caption)}</span>}
      </div>
      {hintFor(caption)}
      {extra}
    </Stack>,
  )
}

type DeploymentOption = {
  title: string
  hint: ReactNode
  state: { on: boolean; setOn: (on: boolean) => void }
  children: ReactNode
}

export const DeploymentToggle = ({ state, children, ...caption }: DeploymentOption) =>
  <OptionRow {...caption} checked={state.on} onChange={state.setOn} below={state.on && children} />

type OptionProps = { title: ReactNode; hint?: ReactNode; below?: ReactNode } & (SwitchValue | { children: ReactNode })

export function OptionRow(props: OptionProps) {
  const { title, hint, below } = props
  const toggle = "checked" in props
  const Wrap = toggle ? "label" : "div"
  const control = toggle
    ? <Switch checked={props.checked} disabled={props.disabled} onCheckedChange={props.onChange} />
    : props.children
  return flow({ column: true, align: "stretch", gap: 0, className: "rounded-lg border bg-muted/30 text-sm" },
    <Wrap className={`flex flex-1 items-center justify-between gap-4 px-3 py-2.5 ${toggle ? "cursor-pointer" : ""}`}>
      <span><span className="block font-medium">{title}</span>{hint && <span className="mt-0.5 block text-xs text-muted-foreground">{hint}</span>}</span>
      {control}
    </Wrap>,
    below && <div className="border-t px-3 pt-3 pb-3.5">{below}</div>,
  )
}

// A native submit keeps Enter and constraint validation, but client
// actions never navigate, including on a rejected or cancelled request.
type ActionFormProps = React.PropsWithChildren<{ className: string; submit: () => void }>
export const ActionForm = ({ submit, ...form }: ActionFormProps) =>
  <form {...form} onSubmit={event => {
    event.preventDefault()
    submit()
  }} />

type Actions = Dismiss & {
  tools?: ReactNode
  primary: ReactNode
  inset?: boolean
}

function actions({ onClose, locked, inset, tools, primary }: Actions) {
  const layout = tools ? "flex-row flex-wrap items-center gap-1.5 border-t pt-4" : inset ? "border-t px-6 py-4" : "border-t pt-4"
  return <DialogFooter className={layout}>
    {tools}
    <Button type="button" variant="ghost" disabled={locked} onClick={onClose}>取消</Button>
    {primary}
  </DialogFooter>
}

export const EditorForm = ({ onClose, locked, inset, tools, primary, children, ...form }: Actions & Omit<ComponentProps<"form">, keyof Actions>) =>
  <form {...form}>
    {children}
    {actions({ onClose, locked, inset, tools, primary })}
  </form>

// Pass the submit lock and handler together, including for edits where
// closing the dialog and committing the batch have different callbacks.
type EditorProps = Dismiss & {
  title: ReactNode; description?: ReactNode; descriptionClass?: string
  width?: "md" | "lg" | "xl" | "2xl"; scroll?: boolean; manual?: boolean
  save: ReturnType<typeof import("@/lib/useDialogSave").useFormSave>
  savingLabel?: string; submitLabel?: string; submitDisabled?: boolean; submitContent?: ReactNode
}
const dialogWidths = { md: "sm:max-w-md", lg: "sm:max-w-lg", xl: "sm:max-w-xl", "2xl": "sm:max-w-2xl" }

// Keep the modal's editor policy separate from its page-specific controls.
// This renderer owns no state: hooks stay in the individual editors.
export function editorDialog({
  width = "md", scroll, manual, descriptionClass = "tnum leading-relaxed", save: [pending, submit],
  savingLabel, submitLabel, submitDisabled, submitContent, ...modal
}: EditorProps, controls: ReactNode) {
  const size = dialogWidths[width]
  const primary = <Button type="submit" disabled={pending || submitDisabled} className={submitContent ? "max-w-full gap-0" : undefined}>
    {pending && savingLabel ? savingLabel : submitContent ?? submitLabel}
  </Button>
  return <Modal {...modal} preventAutoFocus={manual} descriptionClass={descriptionClass}
    className={scroll ? `max-h-[calc(100dvh-2rem)] overflow-y-auto ${size}` : size}>
    <EditorForm noValidate={manual} className="space-y-4" onSubmit={submit}
      onClose={modal.onClose} locked={modal.locked} primary={primary}>{controls}</EditorForm>
  </Modal>
}

type ConfirmProps = Dismiss & React.PropsWithChildren<{
  title: string; description: string; confirmLabel: string; busy?: boolean; onConfirm: () => void
}>
export const ConfirmDialog = ({ confirmLabel, busy, onConfirm, children, ...modal }: ConfirmProps) => (
  <Modal {...modal} className="sm:max-w-md" descriptionClass="leading-relaxed">
    {children}
    {actions({
      onClose: modal.onClose, locked: modal.locked,
      primary: <Button variant="destructive" onClick={onConfirm} disabled={busy}>{confirmLabel}</Button>,
    })}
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

type FoldSection = {
  title: ReactNode; summary?: ReactNode; badge?: ReactNode
  defaultOpen?: boolean; variant?: "card" | "inline"; onOpen?: () => void; className?: string
}

export function foldSection({
  title, summary, badge, defaultOpen = false, variant = "card", onOpen, className = ""
}: FoldSection, content: ReactNode) {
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
      <Stack className="mt-4 border-t pt-4">{content}</Stack>
    </Disclosure>
  )
  return variant === "inline" ? <div className={`rounded-xl border bg-muted/25 px-4 py-3 ${className}`}>{inner}</div> : <Card className={`p-5 ${className}`}>{inner}</Card>
}
