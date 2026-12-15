import { drawing } from "./Layout"
import type { ComponentChildren } from "preact"
import type { EditionStyle } from "@/lib/collection"
import type { Node } from "@/lib/fleetClient"
import { CountryFlag, EdgeTelemetryPills, RemarkPills, TempBadge, WorkloadBadges } from "./NodeSignals"
import { compactBytes, distroShort, rate } from "@/lib/readings"
import "./edition.css"

type Metric = { label: string; value: number | null }
type PanelProps = {
  design: EditionStyle
  node: Node
  metrics: readonly Metric[]
  language: string
  activity: string
  stateColor: string
  monthly: number
  base: Parameters<typeof compactBytes>[1]
  dim: boolean
  share: ComponentChildren
  routes: ComponentChildren
  telemetry: ComponentChildren
  billing: ComponentChildren
  mask: ComponentChildren
}

// All decoration is independent of the data marks below it.
const strokes = Array.from({ length: 9 }, (_, index) => index)
const decoration = { fill: "none", "aria-hidden": "true" } as const
const Etching = ({ design }: { design: EditionStyle }) => design === "folio" ? null :
  drawing(200, 88, { ...decoration, className: "rp-etching" },
      <g stroke="currentColor" stroke-width=".85">
        {design === "estuary" && strokes.map(i =>
          <path key={i} transform={`translate(0 ${i * 5})`} d="M0 45C32 53 38 5 85 22S145 35 169 6Q185-11 208 4" />
        )}
        {design === "parallax" && <>
          <ellipse cx="129" cy="25" rx="80" ry="26" transform="rotate(-27 129 25)" />
          <circle cx="129" cy="25" r="36" />
          <circle cx="129" cy="25" r="56" stroke-dasharray="2 4" />
          <circle cx="75" cy="69" r="3" fill="currentColor" />
        </>}
        {design === "meridian" && <>
          {strokes.map(i => <circle key={i} cx="145" cy="73" r={19 + i * 5} />)}
          <path d="M24 66H200M145 4V77" />
        </>}
        {design === "canopy" && strokes.map(i =>
          <path key={i} transform={`rotate(${i * 9} 144 82)`} d="M144 82Q67 85 60 19Q124 14 144 82Z" />
        )}
      </g>
  )

function ratio(value: number | null) {
  return value == null ? "—" : Math.round(value) + "%"
}

function Dial({ value, arc }: { value: number; arc: boolean }) {
  const track = arc ? "M5 46 A41 41 0 0 1 87 46" : "M46 5 A41 41 0 1 1 45.99 5"
  return drawing(92, arc ? 51 : 92, { ...decoration, className: "rp-dial" }, <>
      <path d={track} stroke="var(--bar-track)" stroke-width="6" />
      <path d={track} stroke="currentColor" stroke-width="6" pathLength="100"
        stroke-dasharray={value + " 100"} stroke-linecap={value ? "round" : "butt"} />
      {arc && <path d="M12 46 A34 34 0 0 1 80 46" pathLength="100" stroke="currentColor" stroke-dasharray="1 9" stroke-width="3" />}
  </>)
}

function Readouts({ design, metrics }: Pick<PanelProps, "design" | "metrics">) {
  const curved = design === "meridian" || design === "parallax"
  return <dl className="rp-readouts">
    {metrics.map(({ label, value }) => {
      const amount = Math.max(0, Math.min(100, value ?? 0))
      return <div key={label} className="rp-reading">
        <dt>{label}</dt>
        <dd>
          {curved && <Dial arc={design === "meridian"} value={amount} />}
          <strong>{ratio(value)}</strong>
          {!curved && <span className="rp-scale" aria-hidden="true"><i style={{ width: amount + "%" }} /></span>}
        </dd>
      </div>
    })}
  </dl>
}

export function EditionPanel(props: PanelProps) {
  const { node, design, activity, language, stateColor, metrics } = props
  const live = node.metrics
  const ja = language.startsWith("ja")
  const en = language.startsWith("en")
  const system = node.os ? distroShort(node.os) : en ? "Pending" : ja ? "待機中" : "等待上报"
  const usage = compactBytes(props.monthly, props.base)
  return <>
    <header className="rp-identity">
      <Etching design={design} />
      <div className="rp-identity-line">
        <CountryFlag code={node.country} />
        <h3 title={node.name}>{node.name}</h3>
        {live?.temp && <TempBadge temp={live.temp} />}
        {props.share}
      </div>
      <div className="rp-meta">
        <span style={{ color: stateColor }} className="rp-activity">{activity}</span>
        <span>{system}</span>
        <span>{node.cpu_cores}C</span>
        {node.virt && node.virt !== "none" && <span>{node.virt.toUpperCase()}</span>}
      </div>
      <div className="rp-signals">
        <WorkloadBadges node={node} />
        <EdgeTelemetryPills node={node} />
        <RemarkPills node={node} />
        {props.routes}
      </div>
    </header>
    <section className={props.dim ? "rp-instruments opacity-35 blur-[2px]" : "rp-instruments"}>
      <Readouts design={design} metrics={metrics} />
      <div className="rp-transfer">
        <span><b>↓</b>{live ? rate(live.net_rx) : "—"}</span>
        <span><b>↑</b>{live ? rate(live.net_tx) : "—"}</span>
        <span>{en ? "Month" : ja ? "今月" : "本月"} {usage}</span>
      </div>
    </section>
    <section className={props.dim ? "rp-history opacity-35 blur-[2px]" : "rp-history"}>{props.telemetry}</section>
    {props.billing && <footer className="rp-invoice">{props.billing}</footer>}
    {props.mask}
  </>
}
