// RustProbe Null-Origin Sandboxed Theme Starter
// Works both inside RustProbe Hub (live /api/nodes) and standalone locally (mock fallback).
const MOCK_NODES = [
  { id: 1, name: "US-LAX · CN2 GIA", group: "North America", country: "US", online: true, metrics: { cpu: 18.4, mem_used: 1.4e9, mem_total: 4e9, disk_used: 12e9, disk_total: 40e9 } },
  { id: 2, name: "JP-TYO · IIJ Edge", group: "APAC", country: "JP", online: true, metrics: { cpu: 26.2, mem_used: 2.1e9, mem_total: 4e9, disk_used: 18e9, disk_total: 50e9 } },
  { id: 3, name: "HK-HKG · CMI Direct", group: "APAC", country: "HK", online: true, metrics: { cpu: 31.0, mem_used: 1.8e9, mem_total: 2e9, disk_used: 9e9, disk_total: 20e9 } },
];

function pct(used, total) {
  if (!total || total <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((used / total) * 100)));
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = String(text);
  return node;
}

function render(nodes, isLive) {
  const grid = document.getElementById("grid");
  const stats = document.getElementById("fleet-stats");
  const badge = document.getElementById("mode-badge");
  badge.textContent = isLive ? "LIVE" : "LOCAL MOCK";
  const online = nodes.filter((n) => n.online).length;
  stats.textContent = `${online}/${nodes.length} ONLINE`;
  grid.textContent = "";

  nodes.forEach((n) => {
    const m = n.metrics || {};
    const cpu = Math.round(Number(m.cpu || 0));
    const mem = pct(Number(m.mem_used || 0), Number(m.mem_total || n.mem_total || 0));
    const disk = pct(Number(m.disk_used || 0), Number(m.disk_total || n.disk_total || 0));

    const card = el("article", "card");
    const head = el("div", "card-head");
    const titleWrap = el("div");
    titleWrap.appendChild(el("span", `dot ${n.online ? "on" : "off"}`));
    titleWrap.appendChild(el("strong", "", n.name || "Unnamed"));
    head.appendChild(titleWrap);
    head.appendChild(el("span", "meta", n.country || "--"));
    card.appendChild(head);
    card.appendChild(el("div", "meta", n.group || "default"));

    for (const [label, value] of [["CPU", cpu], ["RAM", mem], ["DISK", disk]]) {
      const meter = el("div", "meter");
      const row = el("div", "meter-row");
      row.appendChild(el("span", "", label));
      row.appendChild(el("span", "", `${value}%`));
      const track = el("div", "track");
      const fill = el("div", "fill");
      fill.style.width = `${value}%`;
      track.appendChild(fill);
      meter.appendChild(row);
      meter.appendChild(track);
      card.appendChild(meter);
    }
    grid.appendChild(card);
  });
}

let pollInFlight = false;
let hasLiveHub = false;
let pollTimer = null;

async function poll() {
  if (pollInFlight || document.visibilityState === "hidden") return;
  pollInFlight = true;
  try {
    const res = await fetch("/api/nodes", { cache: "no-store" });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = await res.json();
    const list = Array.isArray(data.nodes) ? data.nodes : [];
    hasLiveHub = true;
    render(list.length > 0 ? list : (location.protocol === "file:" ? MOCK_NODES : []), true);
  } catch (_err) {
    const localPreview = !hasLiveHub && (location.protocol === "file:" || location.hostname === "localhost" || location.hostname === "127.0.0.1");
    if (localPreview) render(MOCK_NODES, false);
    else {
      const badge = document.getElementById("mode-badge");
      if (badge) badge.textContent = "OFFLINE";
    }
  } finally { pollInFlight = false; }
}

function syncPolling() {
  if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
  if (document.visibilityState !== "hidden") {
    poll();
    pollTimer = setInterval(poll, 5000);
  }
}

document.addEventListener("visibilitychange", syncPolling);
syncPolling();
