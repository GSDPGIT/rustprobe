import { useI18n } from "@/lib/i18n"
import { mountCoverage } from "@/lib/readings"

export function MountCoverage({ shown, count }: { shown: number; count?: number }) {
  const { t } = useI18n()
  const coverage = mountCoverage(shown, count)
  if (!coverage) return null
  return (
    <div className="w-full text-[11px] leading-relaxed text-muted-foreground">
      <strong className="tnum text-foreground">{shown} / {coverage.count ?? "?"}</strong>
      {" · "}{t(coverage.sampled ? "diskSample" : coverage.count === null ? "diskLimit" : "diskPartial")}
    </div>
  )
}
