import { wholeIn } from "./textInput.ts"
import { api } from "./http.ts"
import { useState, useRef } from "react"
import { toast as notify } from "sonner"

// File readers, rejected network calls and form validators can all fail.
// Do not depend on every rejection being an Error with a nonempty message.
export function showFailure(reason: unknown, fallback = "操作失败") {
  const text = reason && typeof reason === "object" && "message" in reason ? reason.message : reason
  return notify.error(typeof text === "string" && text ? text : fallback)
}

// Keep notification before refresh, even if refresh unmounts the editor.
export function savedNotice(message: string, refresh?: () => void) {
  notify.success(message)
  refresh?.()
}

export function orderSaved(rank?: number) {
  const position = rank === undefined ? "" : `（第 ${rank} 位）`
  notify.success("默认排序已更新" + position, { id: "order-saved", duration: 2000 })
}

// All editor hooks expose fixed, read-only tuples to keep inference
// precise without widening busy flags, setters and submit callbacks.
const pair = <A, B>(value: A, action: B) => [value, action] as const
type Action = () => Promise<void>
type SaveOptions = {
  onError?: () => void
  fallback?: string
  onSettled?: () => void
}

// Keep unrelated actions independent (e.g. testing a channel vs editing it).
export function usePendingAction<T>(idle: T) {
  const [pending, setPending] = useState(idle)
  const run = async (value: T, action: Action, { onError, fallback, onSettled }: SaveOptions = {}) => {
    setPending(value)
    try { await action() }
    catch (failure) { onError?.(); showFailure(failure, fallback) }
    finally { onSettled?.(); setPending(idle) }
  }
  return pair(pending, run)
}

// Validate before calling save; the dialog controls success messages and close order.
export function useDialogSave() {
  const [busy, run] = usePendingAction(false)
  const save = (action: Action, options?: SaveOptions) => run(true, action, options)
  return pair(busy, save)
}

// Derive editable keys from the draft. A free-text control must not
// accept a numeric field or a restricted enum such as a protocol kind.
type TextKey<T> = {
  [K in keyof T]-?: string extends T[K] ? T[K] extends string | null | undefined ? K : never : never
}[keyof T]

export function useDraft<T extends object>(initial: () => T) {
  const [draft, replace] = useState(initial)
  const update = (patch: Partial<T>) => replace(current => ({ ...current, ...patch }))
  const set = <K extends keyof T>(key: K, value: T[K]) =>
    replace(current => Object.is(current[key], value) ? current : { ...current, [key]: value })
  function field(key: TextKey<T>) {
    const value = String(draft[key] ?? "")
    const onValue = (next: string) => set(key, next as T[typeof key])
    return { value, onValue }
  }
  function input(key: TextKey<T>) {
    const { value, onValue } = field(key)
    return { value, onChange: (ev: React.ChangeEvent<HTMLInputElement>) => onValue(ev.target.value) }
  }
  return { draft, update, replace, set, field, input }
}

// Keep raw editing text intact while exposing a trimmed payload for validation.
export function useTextField(label: string, initial?: string | null, maxLength?: number) {
  const [value, onValue] = useState(initial ?? "")
  return { text: value.trim(), input: { label, maxLength, value, onValue } }
}

// Keep editing text (including a blank input) separate from the validated
// numeric payload, with identical bounds in the control and on submit.
export function useIntegerField(initial: number, min: number, max: number, message: string) {
  const [value, onValue] = useState(String(initial))
  const number = Number(value)
  const error = wholeIn(number, { min, max }) ? "" : message
  return { number, error, input: { value, onValue, type: "number", className: "tnum", min, max } }
}

type Commit = <T>(
  write: () => Promise<T>,
  notice: string | ((result: T) => string),
  saved?: (result: T) => void,
  onError?: () => void,
) => Promise<void>

// Edit and delete confirmations share a lock and the same success order:
// notify, dismiss, then refresh. Failed writes leave the dialog intact.
function useCommit(close: () => void) {
  const [busy, save] = useDialogSave()
  // Two submit events can arrive before React commits the disabled button.
  // Lock only a validated write; each mounted editor has its own lock.
  const writing = useRef(false)
  const commit: Commit = (write, notice, saved, onError) => {
    writing.current = true
    return save(async () => {
      const result = await write()
      savedNotice(typeof notice === "string" ? notice : notice(result), close)
      saved?.(result)
    }, { onError, onSettled: () => { writing.current = false } })
  }
  return { busy, writing, commit }
}

export function useFormSave(close: () => void, prepare: (commit: Commit) => string | Promise<void>) {
  const { busy, writing, commit } = useCommit(close)
  const submit = (event: React.FormEvent) => {
    event.preventDefault()
    if (writing.current) return
    const outcome = prepare(commit)
    if (typeof outcome === "string") return void showFailure(outcome)
    return outcome
  }
  return pair(busy, submit)
}

// The draft lives exactly as long as its dialog; cancellation must not
// re-fetch the collection. Callers can override the success handler.
export type RowEditor<T> = {
  initial: Partial<T>; editing: boolean; onSaved: () => void; onClose: () => void
}

export function useRowEditor<T extends { id: number }>(onSaved: () => void) {
  const [initial, open] = useState<Partial<T> | null>(null)
  const dialog = initial && { initial, editing: typeof initial.id === "number", onSaved, onClose: () => open(null) }
  return pair(dialog, open)
}

// Keep the confirmation open on failure. Refresh only after the success toast and close.
type DeletePlan<T> = {
  remove: `/${string}` | ((id: number, target: T) => Promise<unknown>)
  message: string | ((target: T) => string)
  reload: () => void; afterRemove?: (target: T) => void
}
export function useConfirmDelete<T extends { id: number }>({ remove, message, reload, afterRemove }: DeletePlan<T>) {
  const [target, setTarget] = useState<T | null>(null)
  const { busy, writing, commit } = useCommit(() => {
    if (target) afterRemove?.(target)
    setTarget(null)
  })
  const confirm = () => {
    if (!target || writing.current) return
    const request = () => typeof remove === "string"
      ? api(`${remove}/${target.id}`, { method: "DELETE" })
      : remove(target.id, target)
    return commit(request, () => typeof message === "string" ? message : message(target), reload)
  }
  const dialog = { busy, onClose: () => setTarget(null), onConfirm: confirm }
  return [target, setTarget, dialog] as const
}
