import { useState } from "react"
import { toast } from "sonner"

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
    try {
      await action()
    } catch (err) {
      onError?.()
      const message = (err as Error).message
      toast.error(!message && fallback ? fallback : message)
    } finally {
      onSettled?.()
      setPending(idle)
    }
  }
  return [pending, run] as const
}

// Validate before calling save; the dialog controls success messages and close order.
export function useDialogSave() {
  const [busy, run] = usePendingAction(false)
  const save = (action: Action, options?: SaveOptions) => run(true, action, options)
  return [busy, save] as const
}

// Keep the confirmation open on failure. Refresh only after the success toast and close.
export function useConfirmDelete<T extends { id: number }>(
  remove: (id: number) => Promise<unknown>,
  message: (target: T) => string,
  refresh: () => void,
) {
  const [target, setTarget] = useState<T | null>(null)
  const [busy, save] = useDialogSave()
  const confirm = () => {
    if (!target) return
    return save(async () => {
      await remove(target.id)
      toast.success(message(target))
      setTarget(null)
      refresh()
    })
  }
  return [target, setTarget, busy, confirm] as const
}
