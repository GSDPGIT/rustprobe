import { Action, Flow } from "./Layout"
import { useI18n } from "@/lib/i18n"

export function WidgetFailure({ retry, dismiss }: { retry: () => void; dismiss?: () => void }) {
  const { t } = useI18n()
  return (
    <Flow wrap role="alert" gap={2} className="rounded-xl border border-danger/30 bg-card p-3 text-sm text-danger">
      {t("viewLoadFailed")}
      <Action className="text-brand underline" onClick={retry}>{t("spRetryLoad")}</Action>
      {dismiss && <Action className="text-muted-foreground underline" onClick={dismiss}>{t("dismissNotice")}</Action>}
    </Flow>
  )
}
