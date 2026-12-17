// Browser-local mock backend for RustProbe theme previews.
// Answers public REST, SSE/SVG, and delta/gzip WebSocket reads deterministically.
void (function previewHub() {
  const DAYS_CAP = 365
  window.__RUSTPROBE_PREVIEW_HUB__ = true
  const KB = 1024
  const MB = 1 << 20
  const GB = 1 << 30
  const DOWN_SEC = 5 * 3600

  const prng = (...parts) => {
    let acc = 0x811c9dc5
    for (const v of parts) acc = Math.imul(acc ^ (v | 0), 0x01000193) ^ (acc >>> 13)
    return ((acc >>> 0) % 100000) / 100000
  }

  const xmlSafe = (raw) =>
    String(raw).replace(/[&<>"]/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[ch])

  const rateText = (bps) =>
    !bps || bps < KB ? "0 KB/s" : bps < MB ? `${(bps / KB).toFixed(1)} KB/s` : `${(bps / MB).toFixed(1)} MB/s`

  const isoDate = (offsetDays = 0) => new Date(Date.now() + offsetDays * 86400e3).toISOString().slice(0, 10)
  const unixNow = () => Math.floor(Date.now() / 1000)
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v))

  const machine = (os, kernel, arch = "x86_64", virt = "kvm") => ({ os, kernel, arch, virt })
  const OS_PROFILES = [
    machine("Debian GNU/Linux 13 (trixie)", "6.12.6-amd64"),
    machine("Ubuntu 24.04.2 LTS (Noble Numbat)", "6.8.0-51-generic"),
    machine("Alpine Linux v3.21", "6.12.4-lts", "aarch64", "lxc"),
    machine("Rocky Linux 9.5 (Blue Onyx)", "5.14.0-503.el9"),
    machine("Arch Linux", "6.12.7-arch1-1"),
    machine("AlmaLinux 9.5 (Teal Serval)", "5.14.0-503.el9", "x86_64", "dedicated"),
  ]

  const site = (name, country, group, cycle, currency, price, expires, remark, state = "ok") =>
    ({ name, country, group, cycle, currency, price, expires, remark, state })
  const FLEET_BLUEPRINT = [
    site("东京 · 软银 AI 旗舰", "JP", "亚太主力", "monthly", "CNY", 89.9, 18, "SoftBank | RTX 4090 · 2.5Gbps"),
    site("香港 · CMI 直连", "HK", "亚太主力", "quarterly", "HKD", 120, 3, "CMI 优化 | BGP · 即将到期"),
    site("新加坡 · BGP", "SG", "亚太主力", "yearly", "USD", 49.99, -3, "Equinix SG1 | 三网直连", "offline"),
    site("首尔 · KT 原生", "KR", "亚太主力", "60m", "KRW", 150000, 900, "KT 独享 | 原生解锁"),
    site("洛杉矶 · CN2 GIA", "US", "北美核心", "yearly", "USD", 39.9, 285, "CN2 GIA | DMIT · 晚高峰零丢包"),
    site("圣何塞 · 9929", "US", "北美核心", "once", "USD", 120, null, "CUII 9929 | 买断传家宝"),
    site("达拉斯 · GPU 存储节点", "US", "北美核心", "monthly", "USD", 24, 22, "Dual T4 | RAID10 · 10Gbps"),
    site("法兰克福 · 欧洲互联", "DE", "欧洲互联", "biennial", "EUR", 79, 500, "9929 回程 | DE-CIX · 维护演练", "maint"),
    site("阿姆斯特丹 · 新上架", "NL", "欧洲互联", "semiannual", "EUR", 18, 160, "AMS-IX | 待接入", "fresh"),
    site("伦敦 · 金融专线", "GB", "欧洲互联", "triennial", "GBP", 99, 820, "LINX | 超低抖动"),
    site("悉尼 · 南太节点", "AU", "", "monthly", "AUD", 8.5, 20, "Telstra 直连"),
    site("家里 NAS 存储池", "CN", "", "once", "CNY", 0, null, "ZFS 存储池 | Docker 全家桶"),
  ]

  const PROBES = [
    { id: 1, name: "上海电信", kind: "tcp", cert_days: null, last_status: null, last_jitter: 2 },
    { id: 2, name: "北京联通", kind: "tcp", cert_days: null, last_status: null, last_jitter: 3 },
    { id: 3, name: "广州移动", kind: "icmp", cert_days: null, last_status: null, last_jitter: 2 },
    { id: 4, name: "主站 HTTPS", kind: "http", cert_days: 58, last_status: 200, last_jitter: 4 },
    { id: 5, name: "API 网关", kind: "http", cert_days: 9, last_status: 200, last_jitter: 5 },
  ]

  const CONTAINER_PRESETS = {
    1: [
      ["vllm-qwen-engine", "vllm/vllm-openai:latest", "running", "Up 9 days", 24.5, 4200],
      ["caddy-gateway", "caddy:2-alpine", "running", "Up 28 days", 0.8, 42],
      ["node-exporter", "prom/node-exporter:latest", "running", "Up 28 days", 0.3, 24],
    ],
    2: [
      ["nginx-proxy", "nginx:1.27-alpine", "running", "Up 16 days", 1.4, 36],
      ["postgres-16", "postgres:16-alpine", "running", "Up 16 days", 3.2, 312],
      ["redis-cache", "redis:7-alpine", "running", "Up 16 days", 0.5, 28],
      ["uptime-agent", "alpine:3.21", "running", "Up 5 days", 0.2, 14],
    ],
    12: [
      ["immich-server", "ghcr.io/immich-app/immich:release", "running", "Up 41 days", 6.8, 1180],
      ["jellyfin-media", "jellyfin/jellyfin:latest", "running", "Up 41 days", 12.4, 860],
      ["qbittorrent-nox", "linuxserver/qbittorrent:latest", "running", "Up 19 days", 4.1, 540],
      ["home-assistant", "ghcr.io/home-assistant/home-assistant:stable", "running", "Up 41 days", 2.3, 490],
      ["vaultwarden", "vaultwarden/server:latest", "running", "Up 41 days", 0.2, 48],
      ["backup-restic", "restic/restic:latest", "exited", "Exited (0) 3 hours ago", 0, 0],
    ],
  }

  const ROUTE_PRESETS = {
    1: [["CT", "221.111.* SoftBank Direct", "SoftBank", 46], ["CU", "221.111.* SoftBank Direct", "SoftBank", 51], ["CM", "223.120.* HK-TYO CMI", "CMI", 58]],
    2: [["CT", "223.120.* CMI Direct", "CMI", 32], ["CU", "219.158.* AS4837 Direct", "4837", 38], ["CM", "223.120.* AS58453 Direct", "CMI", 19]],
    4: [["CT", "112.174.* KT Kornet", "KT Direct", 44], ["CU", "218.105.* AS9929", "9929", 49]],
    5: [["CT", "59.43.* AS4809 Direct", "CN2 GIA", 132], ["CU", "218.105.* AS9929 Direct", "9929", 139], ["CM", "223.120.* AS58807 Direct", "CMIN2", 144]],
    6: [["CT", "59.43.* AS4809 Direct", "9929", 141], ["CU", "218.105.* AS9929 Direct", "9929", 136], ["CM", "223.120.* AS58807", "CMIN2", 151]],
    10: [["CT", "59.43.* AS4809 Direct", "CN2 GIA", 158], ["CU", "218.105.* AS9929 Direct", "9929", 162], ["CM", "223.120.* AS58807", "CMIN2", 168]],
  }

  const UNLOCK_PRESETS = {
    1: ["JP", [["Netflix", "ok"], ["ChatGPT", "ok"], ["Claude", "ok"], ["Disney+", "ok"], ["YouTube", "ok"], ["TikTok", "ok"]]],
    2: ["HK", [["Netflix", "org"], ["Disney+", "ok"], ["YouTube", "ok"], ["ChatGPT", "no", ""]]],
    4: ["KR", [["Netflix", "ok"], ["ChatGPT", "ok"], ["Claude", "ok"], ["YouTube", "ok"]]],
    5: ["US", [["Netflix", "ok"], ["ChatGPT", "ok"], ["Claude", "ok"], ["Disney+", "ok"], ["YouTube", "ok"], ["TikTok", "ok"]]],
    6: ["US", [["Netflix", "ok"], ["ChatGPT", "ok"], ["Claude", "ok"], ["Disney+", "org"], ["YouTube", "ok"], ["TikTok", "ok"]]],
    10: ["GB", [["Netflix", "ok"], ["ChatGPT", "ok"], ["Claude", "ok"], ["Disney+", "ok"], ["YouTube", "ok"], ["TikTok", "ok"]]],
  }

  const SVC_PRESETS = {
    1: [0, [["systemd", "vllm", "active", true], ["systemd", "caddy", "active", true], ["port", "443", "listening", true]]],
    2: [0, [["systemd", "nginx", "active", true], ["proc", "xray", "running", true], ["port", "443", "listening", true]]],
    7: [2, [["systemd", "docker", "active", true], ["proc", "nvidia-persistenced", "running", true], ["port", "9100", "closed", false]]],
    10: [0, [["systemd", "haproxy", "active", true], ["systemd", "keepalived", "active", true]]],
  }

  const synthSample = (id, ts) => {
    const wave = Math.max(
      0.1,
      1 + 0.65 * Math.sin(((ts % 86400) / 86400) * 6.283185) + 0.45 * Math.cos(((ts % 604800) / 604800) * 6.283185) + 0.35 * Math.sin(((ts % 7776000) / 7776000) * 6.283185),
    )
    const tick = Math.floor(ts / 2)
    const jitter = (k) => prng(id, k, tick)
    const cpu = +Math.min(100, 5 + 18 * wave * prng(id, 1) + 14 * jitter(2)).toFixed(2)
    const steal = +Math.min(35, id % 7 === 0 ? 6.2 + 4.5 * jitter(21) : 0.1 + 0.8 * jitter(21)).toFixed(2)
    const rx = Math.round((2e5 + 3.2e6 * prng(id, 3) * wave) * (0.5 + jitter(4)))
    const sample = {
      cpu,
      cpu_steal: steal,
      cpu_iowait: +(0.15 + 2.8 * jitter(22)).toFixed(2),
      temp: +(36 + cpu * 0.38 + 6 * prng(id, 23) + 2 * jitter(24)).toFixed(2),
      rx,
      tx: Math.round(rx * (0.35 + prng(id, 5))),
      disk_read: Math.round(4096 + 8e5 * prng(id, 25) * jitter(26)),
      disk_write: Math.round(8192 + 1.4e6 * prng(id, 27) * jitter(28)),
    }
    return sample
  }

  const capacityOf = (id) => ({
    memCap: (2 + Math.floor(prng(id, 6) * 30)) * GB,
    diskCap: (40 + Math.floor(prng(id, 7) * 460)) * GB,
  })

  const slaSeriesOf = (id, state) => {
    const blankDays = id === 4 || id === 16 ? 8 : 0
    const bars = Array.from({ length: 30 }, (_, d) => {
      if (d < blankDays) return 255
      if (state === "offline" && d === 29) return 68
      const roll = prng(id, 90, d)
      return roll < 0.04 ? 86 + Math.floor(roll * 200) : roll < 0.14 ? 97 + Math.floor(roll * 20) : 100
    })
    const active = bars.filter((v) => v !== 255)
    const mean = active.reduce((s, v) => s + v, 0) / Math.max(active.length, 1)
    return { sla_30d: +Math.min(100, mean - prng(id, 91) * 0.06).toFixed(2), uptime_bars: bars }
  }

  // Stable metadata and uptime bars are shared by history, matrix and live frames.
  const blueprint = idx => {
    const id = idx + 1
    const spec = FLEET_BLUEPRINT[idx % FLEET_BLUEPRINT.length]
    const wave = Math.floor(idx / FLEET_BLUEPRINT.length) + 1
    const name = wave === 1 ? spec.name : `${spec.name} #${wave}`
    const maint = spec.state === "maint" && id === 8
    const up = spec.state === "ok" || (spec.state === "maint" && !maint)
    const sla = spec.state === "fresh" ? { sla_30d: null, uptime_bars: null } : slaSeriesOf(id, spec.state)
    return { ...spec, id, name, maint, up, sla, host: OS_PROFILES[idx % OS_PROFILES.length], ...capacityOf(id) }
  }

  const servicesFor = id => SVC_PRESETS[id === 5 ? 2 : id]
  const gpuCards = [
    { name: "NVIDIA GeForce RTX 4090", seed: 201, idle: 62, span: 26, used: 18.4, vram: 24, temp: 56, slope: 0.22 },
    { name: "NVIDIA Tesla T4 #0", seed: 202, idle: 45, span: 35, used: 11.2, vram: 16, temp: 52, slope: 0.2, power: 58 },
    { name: "NVIDIA Tesla T4 #1", seed: 203, idle: 38, span: 30, used: 9.6, vram: 16, temp: 49, slope: 0.2, power: 52 },
  ]
  const gpuSampler = id => {
    const cards = id === 7 ? gpuCards.slice(1) : id === 1 || id === 13 ? [gpuCards[0]] : undefined
    return now => cards?.map(({ name, seed, idle, span, used, vram, temp, slope, power }) => {
      const util = +(idle + span * prng(id, seed, Math.floor(now / 2))).toFixed(1)
      return { name, util, mem_used: Math.round(used * GB), mem_total: vram * GB,
        temp: +(temp + util * slope).toFixed(1), power_w: power ?? +(265 + util * 1.1).toFixed(0) }
    })
  }

  // Inventory is static in the preview. Only GPU readings depend on the clock.
  const inventory = id => {
    const inv = {}
    const cRows = CONTAINER_PRESETS[id === 5 ? 2 : id]
    if (cRows) {
      inv.containers = cRows.map(([name, image, state, status, cpu, memMb]) => ({ name, image, state, status, cpu, mem: memMb * MB }))
      inv.containers_total = inv.containers.length
      inv.containers_running = inv.containers.filter((c) => c.state === "running").length
    }
    if (id === 1 || id === 5 || id === 10) {
      inv.smart = [{ device: "nvme0n1", model: "Samsung SSD 990 PRO 2TB", health: "ok", temp: 41, wear_pct: 3, power_hours: 4280 + id * 120 }]
    } else if (id === 7 || id === 12) {
      inv.smart = [
        { device: "nvme0n1", model: "WD Black SN850X 2TB", health: "ok", temp: 39, wear_pct: 6, power_hours: 9420 },
        { device: "sda", model: "Seagate Exos X18 16TB", health: id === 12 ? "warn" : "ok", temp: 44, wear_pct: id === 12 ? 84 : 18, power_hours: 36850 },
      ]
    }
    const rRows = ROUTE_PRESETS[id === 17 ? 5 : id]
    if (rRows) inv.routes = rRows.map(([carrier, detail, line, rtt_ms]) => ({ carrier, detail, line, rtt_ms }))
    const uRow = UNLOCK_PRESETS[id]
    if (uRow) inv.unlocks = uRow[1].map(([service, status, reg]) => ({ region: reg ?? uRow[0], service, status }))
    const sRow = servicesFor(id)
    if (sRow) {
      inv.oom_kills = sRow[0]
      inv.services = sRow[1].map(([kind, name, detail, ok]) => ({ detail, kind, name, ok, target: `${kind}:${name}` }))
    }
    if (id === 2) inv.ssh_failed = 386
    if (id === 12) {
      inv.ssh_failed = 1428
      inv.pve = { lxc_running: 6, lxc_total: 7, qemu_running: 2, qemu_total: 2 }
      inv.ups = { charge_pct: 100, load_pct: 22, power_w: 96, runtime_secs: 2640, status: "OL" }
      inv.zfs = [
        { alloc: Math.round(3.4 * 1024 * GB), health: "ONLINE", name: "tank", size: 8 * 1024 * GB },
        { alloc: 620 * GB, health: "ONLINE", name: "nvme-vm", size: 1024 * GB },
      ]
    }
    return inv
  }

  const baseRtt = (cc, tid) => {
    if (tid >= 4) return cc === "US" ? 45 : cc === "HK" || cc === "JP" || cc === "SG" ? 78 : 110
    if (cc === "CN" || cc === "HK") return 18 + tid * 8
    if (cc === "JP" || cc === "KR" || cc === "SG") return 42 + tid * 12
    if (cc === "US") return 138 + tid * 14
    return cc === "AU" ? 155 + tid * 15 : 195 + tid * 18
  }

  // One projection per wire shape; never copy slow hardware into the two-second frame.
  const project = (...keys) => row => {
    const fields = {}
    for (const key of keys) fields[key] = row[key]
    return fields
  }
  const readings = project("uptime", "cpu", "cpu_steal", "cpu_iowait", "load", "mem_used", "mem_cached",
    "net_rx", "net_tx", "disk_used", "disk_read", "disk_write", "swap_used", "tcp", "udp", "procs", "temp", "oom_kills")
  const transfer = project("day_rx", "day_tx", "month_rx", "month_tx", "month_used", "total_rx", "total_tx")

  const FLEET = Array.from({ length: 30 }, (_, index) => {
    const entry = blueprint(index)
    const { country, group, cycle, currency, price, expires, remark, state, up, maint, sla, memCap, diskCap } = entry
    const base = entry.id % 3 === 0 ? 1000 : 1024
    const monthRx = 2 * Math.round(prng(entry.id, 8) * 400) * GB
    const totalRx = monthRx * 6
    const memUsed = Math.round(memCap * (0.22 + 0.48 * prng(entry.id, 9)))
    const memCached = Math.round((memCap - memUsed) * (0.35 + 0.35 * prng(entry.id, 31)))
    const diskUsed = Math.round(diskCap * (0.14 + 0.78 * prng(entry.id, 10)))
    const disks = up && (diskCap >= 200 * GB
        ? [
            { mount: "/", fs: "ext4", total: 40 * GB, used: Math.round(40 * GB * (0.25 + 0.35 * prng(entry.id, 32))) },
            { mount: country === "CN" ? "/mnt/zfs-pool" : "/data", fs: country === "CN" ? "zfs" : "xfs", total: diskCap - 40 * GB, used: Math.max(0, diskUsed - Math.round(12 * GB)) },
          ]
        : [{ mount: "/", fs: "ext4", total: diskCap, used: diskUsed }])

    const gpuSample = gpuSampler(entry.id)
    const devices = up ? inventory(entry.id) : null
    const quick = { oom_kills: devices?.oom_kills }
    const metrics = (now, fast, smp = synthSample(entry.id, now)) => ({
      cpu: smp.cpu, cpu_steal: smp.cpu_steal, cpu_iowait: smp.cpu_iowait,
      disk_read: smp.disk_read, disk_write: smp.disk_write, disk_total: diskCap, disk_used: diskUsed, disks,
      load: [+(smp.cpu / 45).toFixed(2), +(smp.cpu / 55).toFixed(2), +(smp.cpu / 65).toFixed(2)],
      mem_cached: memCached, mem_total: memCap, mem_used: memUsed,
      month_rx: monthRx, month_tx: monthRx / 2, net_rx: smp.rx, net_tx: smp.tx,
      procs: 90 + entry.id, swap_total: GB, swap_used: Math.round(GB * 0.12),
      tcp: 24 + entry.id * 2, temp: smp.temp, total_rx: totalRx, total_tx: totalRx / 2,
      udp: 6 + (entry.id % 9), uptime: 86400 * (12 + entry.id) + (now % 86400),
      ...(fast ? quick : { gpus: gpuSample(now), ...devices }),
    })

    const mute = now => maint ? now + 7200 : 0
    const age = state === "fresh" ? null : up ? 0 : DOWN_SEC
    const seen = now => ({ last_seen: age == null ? 0 : now - age, last_seen_ago: age })
    const traffic = {
      month_rx: monthRx, month_tx: monthRx / 2, month_used: monthRx * 1.5,
      day_rx: Math.round(monthRx / 20), day_tx: Math.round(monthRx / 40), total_rx: totalRx, total_tx: totalRx / 2,
    }
    const totals = transfer(traffic)
    const render = now => ({
      id: entry.id, name: entry.name, sort: entry.id, public: true, online: up, mute_until: mute(now),
      ...(entry.id === 2 ? { net_diag: "port_blocked", rbl_hits: ["bl.spamcop.net"] } : {}),
      ...(entry.id === 3 ? { net_diag: "ip_blocked" } : {}),
      metrics: up ? metrics(now, false) : null, country, group, public_remark: remark, ...sla, ...entry.host,
      cpu_name: entry.id % 2 === 0 ? "AMD EPYC 9654 96-Core Processor" : "Intel(R) Xeon(R) Gold 6430",
      cpu_cores: 2 + (entry.id % 8), mem_total: memCap, swap_total: GB, disk_total: diskCap, agent_version: "0.1.0",
      ...seen(now),
      billing_cycle: cycle, currency, price, expires_at: expires === null ? null : isoDate(expires), expires_in: expires,
      traffic_limit: entry.id === 12 ? 0 : base === 1000 ? 1e12 : 1024 * GB,
      traffic_base: base, traffic_mode: "sum", traffic_reset_day: (entry.id % 28) + 1,
      month_start: `${isoDate(0).slice(0, 8)}01`,
      ...traffic,
    })
    const delta = (now, full) => {
      const patch = { id: entry.id, online: up, ...seen(now), mute_until: mute(now), ...totals }
      if (full) patch.node = render(now)
      else patch.fast = up ? readings(metrics(now, true)) : null
      return patch
    }
    return Object.assign(entry, { render, delta })
  })

  const incidentList = (now) => [
    {
      id: 2, title: "法兰克福可用区 (DE-CIX) 9929 回程路由演练观察", status: "watching", severity: "maintenance",
      message: "法兰克福节点正在执行例行 BGP / 9929 回程收敛优化演练，亚太与北美主力可用区流量零受影响。",
      created_at: now - 2400, updated_at: now - 480, resolved_at: null,
    },
    {
      id: 1, title: "新加坡 Equinix SG1 上游海缆波分倒换已恢复", status: "resolved", severity: "minor",
      message: "上游运营商已完成主备波分路由倒换，跨洲往返延迟与丢包率均已恢复基线水平。",
      created_at: now - 4 * 86400, updated_at: now - 4 * 86400 + 1950, resolved_at: now - 4 * 86400 + 1950,
    },
  ]

  const stripHardware = (row) => {
    const cleanMetrics = row.metrics ? { ...row.metrics, containers: undefined, containers_running: undefined, containers_total: undefined, gpus: undefined, smart: undefined, disks: undefined, pve: undefined, ups: undefined, zfs: undefined, ssh_failed: undefined } : null
    return { ...row, rbl_hits: undefined, price: 0, currency: "", expires_at: null, expires_in: null, billing_months: 0, cpu_name: "", os: "", kernel: "", virt: "", metrics: cleanMetrics }
  }

  const rangeHours = (params) => clamp(Number(params.get("hours")) || 24, 1, DAYS_CAP * 24)
  const matrixPayload = ({ searchParams }, roster = FLEET) => {
    const bucket = Math.floor(Date.now() / 10000)
    const nodes = roster.map(({ id, up, country }) => {
      const cells = Object.fromEntries(PROBES.map(p => {
        if (!up) return [p.id, { latest: -1, avg: null, loss: 100, jitter: null }]
        const base = baseRtt(country, p.id)
        const rawLoss = prng(id, p.id, 77)
        return [p.id, {
          latest: Math.max(4, Math.round(base + Math.round(16 * prng(id, p.id, bucket) - 5) + 20 * prng(id, p.id))),
          avg: Math.max(4, Math.round(base + 18 * prng(id, p.id))),
          loss: rawLoss > 0.84 ? +((rawLoss - 0.82) * 24).toFixed(1) : 0,
          jitter: 1 + Math.round(5 * prng(id, p.id, 66)),
        }]
      }))
      return { node_id: id, cells }
    })
    return { hours: rangeHours(searchParams), tasks: PROBES, nodes }
  }

  const meanSla = (rows, fallback) => {
    let sum = 0, count = 0
    for (const row of rows) {
      if (typeof row.sla_30d === "number") {
        sum += row.sla_30d
        count++
      }
    }
    return count ? (sum / count).toFixed(2) : fallback
  }

  const pageInfo = (slug, url) => ({
    id: 1, slug, title: slug === "prod-cloud" ? "RustProbe Cloud 全球核心基础设施状态" : `RustProbe Status · ${slug}`,
    subtitle: "核心生产可用区 SLA、三网连通性与实时服务事件追踪", logo_url: "",
    show_hardware: slug === "hw-lab" || url.searchParams.get("hw") === "1", show_matrix: true,
  })
  const statusPageData = (slug, url, now = unixNow(), roster = FLEET.slice(0, 10)) => {
    const page = pageInfo(slug, url)
    const nodes = roster.map(entry => {
      const row = entry.render(now)
      return page.show_hardware ? row : stripHardware(row)
    })
    return { page, fleet_sla_30d: +meanSla(nodes, 99.96), nodes, incidents: incidentList(now), matrix: matrixPayload(url, roster) }
  }

  const statusRss = (slug, url) => {
    const page = pageInfo(slug, url)
    const link = `${url.origin}/s/${encodeURIComponent(slug)}`
    const entries = incidentList(unixNow())
      .map((i) => `    <item><guid isPermaLink="false">${xmlSafe(slug)}-incident-${i.id}</guid><title>[${xmlSafe(i.status.toUpperCase())}] ${xmlSafe(i.title)}</title><link>${xmlSafe(link)}</link><pubDate>${new Date(i.created_at * 1000).toUTCString()}</pubDate><description>${xmlSafe(i.message || "")}</description></item>`).join("\n")
    return success("application/rss+xml; charset=utf-8",
      `<?xml version="1.0" encoding="UTF-8"?>\n<rss version="2.0"><channel><title>${xmlSafe(page.title)}</title><link>${xmlSafe(link)}</link><description>${xmlSafe(page.subtitle || "Service Status RSS Feed")}</description><lastBuildDate>${new Date().toUTCString()}</lastBuildDate>\n${entries}\n</channel></rss>`,
    )
  }

  const fleetSnapshot = () => {
    const now = unixNow()
    return { admin: false, nodes: FLEET.map((e) => e.render(now)), incidents: incidentList(now) }
  }

  const deltaPayload = fullSync => {
    const ts = unixNow()
    const upserts = FLEET.map(entry => entry.delta(ts, fullSync))
    return { type: "delta", ts, upserts, removed: [] }
  }

  const historyPayload = (entry, url) => {
    const qp = url.searchParams
    const seconds = rangeHours(qp) * 3600
    const budget = clamp(Number(qp.get("points")) || 1440, 60, 1440)
    const unit = seconds > 168 * 3600 ? 3600 : 60
    const step = unit * Math.max(1, Math.ceil(seconds / unit / budget))
    const now = unixNow()
    const since = Math.floor((now - seconds) / step) * step
    const { country, state, up, memCap, diskCap } = entry
    const until = up ? now : now - DOWN_SEC
    const count = state === "fresh" ? 0 : Math.max(0, Math.floor((until - since) / step) + 1)
    const series = qp.get("series")
    const result = { metrics: [], ping: [], step, probes: {}, probe_meta: {}, loss: {} }
    const includeMetrics = series !== "ping"
    if (includeMetrics) {
      const baseRatio = 0.14 + 0.78 * prng(entry.id, 10)
      result.metrics = Array.from({ length: count }, (_, index) => {
        const ts = since + index * step
        const smp = synthSample(entry.id, ts)
        const peak = 1 + 1.8 * prng(entry.id, ts, 11)
        const diskRatio = Math.max(0.05, baseRatio - Math.min(0.18, Math.max(0, (now - ts) / 86400) * 0.0004))
        const point = {
          ts, minutes: ts + step > until ? Math.max(1, Math.floor((until - ts) / 60)) : step / 60,
          cpu: smp.cpu, cpu_max: +Math.min(100, smp.cpu * peak).toFixed(2), cpu_steal: smp.cpu_steal,
          mem_used: Math.round(memCap * (0.3 + 0.22 * prng(entry.id, ts, 12))),
          disk_used: Math.round(diskCap * diskRatio), disk_read: smp.disk_read, disk_write: smp.disk_write,
          net_rx: smp.rx, net_tx: smp.tx, net_rx_max: Math.round(smp.rx * peak), net_tx_max: Math.round(smp.tx * peak),
          swap_used: Math.round(GB * (0.08 + 0.04 * prng(entry.id, ts, 13))),
          tcp: Math.round(18 + entry.id + 4 * prng(entry.id, ts, 14)),
          udp: Math.round(4 + 2 * prng(entry.id, ts, 15)),
          procs: Math.round(88 + entry.id + 4 * prng(entry.id, ts, 16)), temp: smp.temp,
        }
        return point
      })
    }
    if (series === "metrics") return result

    for (const { id, name, kind } of PROBES.slice(0, 4)) {
      result.probes[id] = name
      result.probe_meta[id] = {
        kind, interval: 60, card_pin: id === 4,
        chain: id === 4 ? "完整线路从节点发起，经核心骨干网探测主站 HTTPS 与 OpenAI API，每 60 秒采样并校验状态码。" : "",
      }
      let dropped = 0
      const baseline = baseRtt(country, id) + 22 * prng(entry.id, id)
      for (let i = 0; i < count; i++) {
        const ts = since + i * step
        const roll = prng(entry.id, ts, id)
        if (roll < 0.022) {
          dropped++
          result.ping.push({ ts, task_id: id, latency: null, loss: 100 })
        } else {
          const spike = roll > 0.988 ? 160 + Math.round(180 * prng(entry.id, ts, 99)) : 0
          const latency = Math.round(baseline + 12 * prng(entry.id, ts, id, 1) + spike)
          const row = { ts, task_id: id, latency }
          if (roll < 0.05) row.loss = Math.round(10 + 35 * prng(entry.id, ts, 71))
          if (step > 60) {
            const spread = Math.round(3 + 14 * prng(entry.id, ts, id, 2))
            row.band = [Math.max(2, latency - spread), latency + spread]
          }
          result.ping.push(row)
        }
      }
      if (dropped) result.loss[id] = +((100 * dropped) / count).toFixed(2)
    }
    return result
  }

  const failurePercent = (failures, count) => +((failures * 100) / Math.max(1, count)).toFixed(1)

  const statsFromSamples = (rows) => {
    let failures = 0, total = 0
    const times = []
    for (const { ok, ping_ms } of rows) {
      if (!ok) failures++
      else if (ping_ms != null) {
        total += ping_ms
        times.push(ping_ms)
      }
    }
    times.sort((a, b) => a - b)
    const n = times.length
    // The preview's historical latest_ms is the last sorted value.
    const max = times[n - 1] ?? null
    const p99 = times[Math.ceil(n * 0.99) - 1] ?? null
    const avg = n ? Math.round(total / n) : null
    return { min: times[0] ?? null, max, p99, avg, failRate: failurePercent(failures, rows.length) }
  }

  const pushSamples = (monId, count, stepSec, baseMs) => {
    const now = unixNow()
    return Array.from({ length: count }, (_, idx) => {
      const ts = now - (count - 1 - idx) * stepSec
      const ok = prng(monId, 501, Math.floor(ts / stepSec)) > 0.03
      const ping_ms = ok ? Math.round(baseMs + (prng(monId, 502, idx) - 0.5) * baseMs * 0.35) : null
      return { ts, ok, ping_ms, msg: ok ? "HTTP 200 OK" : "TLS handshake timeout" }
    })
  }

  const PINNED = [
    [1, 215, "OpenAI 响应", "东京软银 → 核心落地 → OpenAI API HTTPS 探测"],
    [2, 48, "主站 HTTPS", "香港 CMI → 主站 HTTPS TLS 探测"],
  ]
  const focusProbesData = (limit) => {
    const now = unixNow()
    const total = clamp(limit || 24, 12, 60)
    const probes = {}
    for (const [seed, baseMs, name, chain] of PINNED) {
      let failures = 0, latest = null
      const bars = Array.from({ length: total }, (_, idx) => {
        const ts = now - (total - 1 - idx) * 60
        const ok = prng(seed, 401, idx) > 0.04
        const ms = ok ? Math.round(baseMs + (prng(seed, 402, idx) - 0.5) * baseMs * 0.25) : null
        if (ok) latest = ms
        else failures++
        return { ts, ms, ok }
      })
      probes[seed] = {
        source: "ping", task_id: 4, name, kind: "http", chain, interval: 60,
        latest_ms: latest, fail_rate: failurePercent(failures, bars.length), bars,
      }
    }
    return { probes }
  }

  // Build just the requested check for history, rather than generating
  // three full series, sorting each one and discarding the other two.
  const PUSH_CHECKS = [
    [1, "SNI/TLS 握手", "", null, "家庭软路由 → 入口 SNI/TLS 1.3 + HTTP/2 探测", 60, 185, 15, 42, "SNI/TLS 1.3 + HTTP2 正常"],
    [2, "家庭→东京→OpenAI", "亚太主力", 1, "家中 Debian → 东京软银 Reality → WireGuard → OpenAI API", 60, 268, 12, null, "HTTPS 200 出口校验通过"],
    [3, "家庭→洛杉矶备用", "北美核心", 5, "家中 Debian → 洛杉矶 CN2 GIA 备用隧道", 40, 176, 240, 176, "上次心跳已超时"],
  ]
  const checkSummary = ([id, name, group_name, node_id, chain, count, baseMs, age, fixed, last_msg], now) => {
    const samples = pushSamples(id, count, 60, baseMs)
    const stale = age > 120
    const st = stale ? { failRate: 0, avg: 176, p99: 192 } : statsFromSamples(samples)
    const summary = {
      id, name, group_name, node_id, chain, interval_secs: 60, grace_secs: 60, alert_after: 3,
      fail_rate_1h: st.failRate, avg_ms_1h: st.avg, p99_ms_1h: st.p99, samples, bars: samples,
      last_push_at: now - age, last_status: "ok", last_ping_ms: fixed ?? samples[samples.length - 1]?.ping_ms ?? 265,
      last_msg, stale,
    }
    return summary
  }
  const publicPushData = (now = unixNow()) => ({ checks: PUSH_CHECKS.map(check => checkSummary(check, now)) })

  const pushHistoryData = (id, hours) => {
    const entry = PUSH_CHECKS.find(([key]) => key === id)
    if (!entry) return null
    const mon = checkSummary(entry, unixNow())
    const win = clamp(hours || 24, 1, 168)
    const stepSec = win <= 6 ? 60 : win <= 24 ? 300 : 1800
    const count = clamp(Math.floor((win * 3600) / stepSec), 24, 360)
    const samples = pushSamples(id, count, stepSec, id === 2 ? 268 : 176)
    const st = statsFromSamples(samples)
    const history = {
      check: mon, hours: win, samples,
      stats: {
        count: samples.length, latest_ms: st.max,
        avg_ms: st.avg, p99_ms: st.p99, min_ms: st.min, max_ms: st.max, fail_rate: st.failRate,
      },
    }
    return history
  }

  const svgPill = (left, right, dot, dark) => {
    const p = dark ? ["#161b26", "#0d1117", "#2d3748", "#e2e8f0", "#94a3b8"] : ["#f1f5f9", "#ffffff", "#cbd5e1", "#1e293b", "#475569"]
    const lw = Math.max(90, left.length * 8.2 + 28)
    const w = Math.round(lw + Math.max(160, right.length * 7.1 + 24))
    return `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="32" viewBox="0 0 ${w} 32"><rect x="0.5" y="0.5" width="${w - 1}" height="31" rx="7" fill="${p[1]}" stroke="${p[2]}"/><path d="M8 0.5H${lw}V31.5H8A7.5 7.5 0 0 1 0.5 24V8A7.5 7.5 0 0 1 8 0.5Z" fill="${p[0]}"/><circle cx="14" cy="16" r="4" fill="${dot}"/><text x="24" y="20" fill="${p[3]}" font-family="system-ui,-apple-system,sans-serif" font-size="12" font-weight="600">${xmlSafe(left)}</text><text x="${lw + 12}" y="20" fill="${p[4]}" font-family="ui-monospace,SFMono-Regular,monospace" font-size="11.5" font-weight="500">${xmlSafe(right)}</text></svg>`
  }

  const success = (type, body) => ({ status: 200, type, body })
  const respondJson = (data, type = "application/json") => success(type, JSON.stringify(data))
  const respondText = (status, body) => ({ status, type: "text/plain; charset=utf-8", body })

  const dispatchApi = (method, url) => {
    if (url.origin !== location.origin) return null
    const p = url.pathname
    const verb = method.toUpperCase()
    if (verb === "GET" && p === "/manifest.webmanifest") {
      return respondJson({ name: "RustProbe", short_name: "RustProbe", start_url: "/", display: "standalone", background_color: "#0b0f19", theme_color: "#2563eb", icons: [{ src: "/favicon.svg", sizes: "any", type: "image/svg+xml" }] }, "application/manifest+json; charset=utf-8")
    }
    if (verb === "GET" && p === "/sw.js") {
      return { status: 200, type: "application/javascript; charset=utf-8", body: "self.addEventListener('install',()=>self.skipWaiting());self.addEventListener('activate',e=>e.waitUntil(self.clients.claim()));" }
    }
    if (!p.startsWith("/api/")) return null
    if (verb === "POST" && (/^\/api\/status-pages\/([a-z0-9-]+)\/subscribe$/i.test(p) || p === "/api/webpush/subscribe")) return respondJson({ ok: true })
    if (verb !== "GET") return respondText(403, "这是主题预览站，不能修改设置")

    if (p === "/api/webpush/vapid-public-key") return respondJson({ public_key: "BEl62iUYgUivxIkv69yViEuiBIa-Ib9-SkvMeAtA3LFgDzkrxZJjSgSnfckjBJuBkr3qBUYIHBQFLXYp5Nksh8U" })
    if (p === "/api/me") return respondJson({ authed: false, github: false, history_days: DAYS_CAP, public_page: true, site: url.origin, site_name: "RustProbe · 预览站", totp_enabled: true, passkey_enabled: true, oidc_enabled: false, oidc_name: "" })
    if (p === "/api/nodes") return respondJson(fleetSnapshot())
    if (p === "/api/nodes/focus-probes") return respondJson(focusProbesData(+(url.searchParams.get("limit") || 24)))
    if (p === "/api/push-checks/public") return respondJson(publicPushData())
    if (p === "/api/rates") return respondJson({ base: "USD", updated_at: unixNow() - 1800, source: "live", rates: { USD: 1, CNY: 7.24, EUR: 0.922, HKD: 7.78, JPY: 153.6, GBP: 0.788 } })
    if (p === "/api/incidents") return respondJson({ incidents: incidentList(unixNow()) })
    if (p === "/api/latency-matrix") return respondJson(matrixPayload(url))
    if (p === "/api/ws") return respondText(426, "需要 WebSocket")
    if (p === "/api/badge/summary.svg") {
      const rows = fleetSnapshot().nodes
      const up = rows.filter((n) => n.online)
      const avg = meanSla(rows, "99.9")
      const rx = up.reduce((s, n) => s + (n.metrics?.net_rx || 0), 0)
      const tx = up.reduce((s, n) => s + (n.metrics?.net_tx || 0), 0)
      return success("image/svg+xml; charset=utf-8", svgPill(url.searchParams.get("label") || "RustProbe Fleet", `在线 ${up.length}/${rows.length} · SLA ${avg}% · ↓${rateText(rx)} ↑${rateText(tx)}`, "#10b981", url.searchParams.get("theme") !== "light"))
    }

    let hit
    if ((hit = /^\/api\/push-checks\/(\d+)\/history$/.exec(p))) {
      const body = pushHistoryData(+hit[1], +(url.searchParams.get("hours") || 24))
      return body ? respondJson(body) : respondText(404, "被动心跳监控不存在")
    }
    if ((hit = /^\/api\/status-pages\/([a-z0-9-]+)\/rss\.xml$/i.exec(p))) return statusRss(hit[1], url)
    if ((hit = /^\/api\/status-pages\/([a-z0-9-]+)$/i.exec(p))) return respondJson(statusPageData(hit[1], url))
    if ((hit = /^\/api\/badge\/node\/(\d+)\.svg$/.exec(p))) {
      const target = FLEET.find((x) => x.id === +hit[1])
      if (!target) return respondText(404, "节点不存在")
      const now = unixNow()
      const row = target.render(now)
      const maint = row.mute_until > now
      const dot = maint ? "#38bdf8" : row.online ? "#10b981" : "#f43f5e"
      const m = row.metrics
      const right = maint ? `维护中 · SLA ${row.sla_30d ?? "—"}%` : row.online && m ? `在线 · CPU ${m.cpu.toFixed(0)}% · MEM ${((m.mem_used / m.mem_total) * 100).toFixed(0)}% · SLA ${row.sla_30d ?? "—"}%` : `离线 · SLA ${row.sla_30d ?? "—"}%`
      return success("image/svg+xml; charset=utf-8", svgPill(`${row.country ? `[${row.country}] ` : ""}${row.name}`, right, dot, url.searchParams.get("theme") !== "light"))
    }
    if ((hit = /^\/api\/nodes\/(\d+)\/metrics$/.exec(p))) {
      const target = FLEET.find((x) => x.id === +hit[1])
      if (target) return respondJson(historyPayload(target, url))
    }
    if (/^\/api\/themes\/[^/]+\/config$/.test(p)) {
      return respondJson({ show_summary: true, default_view: "grid", show_billing: true, target_currency: "CNY", wallpaper_url: "", wallpaper_blur: 16, card_opacity: 0.82, notice: "RustProbe v0.1.0 旗舰预览：支持 Web Worker 独立流解码、三语动态切换 (中/EN/JP)、毛玻璃壁纸工坊、Homelab 宿主机深采 (PVE/UPS/ZFS)、跨境网络诊断/RBL 信誉与状态页故障通知订阅！" })
    }
    return respondText(404, "主题预览站没有这个接口")
  }

  const toUrl = (raw) => new URL(raw, document.baseURI)
  const rawFetch = window.fetch
  window.fetch = function previewFetch(input, init) {
    let reply = null
    try {
      const req = input instanceof Request ? input : null
      reply = dispatchApi(init?.method ?? req?.method ?? "GET", toUrl(req ? req.url : String(input)))
    } catch (_err) { reply = null }
    return reply ? Promise.resolve(new Response(reply.body, { status: reply.status, headers: { "content-type": reply.type } })) : rawFetch.call(this, input, init)
  }

  const RawXHR = window.XMLHttpRequest
  window.XMLHttpRequest = class XMLHttpRequest extends RawXHR {
    open(method, url, ...args) {
      const reply = dispatchApi(method, toUrl(url))
      if (!reply) return super.open(method, url, ...args)
      const objUrl = URL.createObjectURL(new Blob([reply.body], { type: reply.type }))
      super.open("GET", objUrl, ...args)
      URL.revokeObjectURL(objUrl)
    }
  }

  class MockStreamSocket extends EventTarget {
    constructor(url, gzip, delta) {
      super(); Object.assign(this, { url: url.href.replace(/^http/, "ws"), readyState: 0, binaryType: "blob", protocol: "", extensions: "", bufferedAmount: 0, onopen: null, onmessage: null, onerror: null, onclose: null })
      this._gz = gzip
      this._delta = delta
      this._seq = 0
      this._transition(this.CONNECTING, this.OPEN, new Event("open"), () => {
        this._tick()
        this._iv = setInterval(() => this._tick(), 2000)
      })
    }
    _transition(from, to, event, onReady) {
      window.setTimeout(() => {
        if (this.readyState !== from) return
        this.readyState = to
        this._fire(event)
        if (this.readyState === to) onReady?.()
      }, 0)
    }
    _fire(ev) {
      this.dispatchEvent(ev)
      this[`on${ev.type}`]?.call(this, ev)
    }
    async _tick() {
      const frame = this._delta
        ? this._seq++ === 0
          ? { type: "snapshot", ...fleetSnapshot() }
          : deltaPayload(this._seq % 15 === 0)
        : fleetSnapshot()
      let wire = JSON.stringify(frame)
      if (this._gz) {
        const gzRes = new Response(new Blob([wire]).stream().pipeThrough(new CompressionStream("gzip")))
        wire = this.binaryType === "arraybuffer" ? await gzRes.arrayBuffer() : await gzRes.blob()
      }
      if (this.readyState === this.OPEN) this._fire(new MessageEvent("message", { data: wire, origin: new URL(this.url).origin }))
    }
    send(_payload) {
      if (this.readyState === this.CONNECTING) {
        throw new DOMException("Still in CONNECTING state.", "InvalidStateError")
      }
    }
    close(closeCode = 1000, closeReason = "") {
      if (this.readyState >= this.CLOSING) return
      this.readyState = this.CLOSING
      clearInterval(this._iv)
      const event = new CloseEvent("close", { code: closeCode, reason: closeReason, wasClean: true })
      this._transition(this.CLOSING, this.CLOSED, event)
    }
  }
  ;["CONNECTING", "OPEN", "CLOSING", "CLOSED"].forEach((k, idx) => { MockStreamSocket.prototype[k] = idx })

  const NativeSocket = window.WebSocket
  window.WebSocket = new Proxy(NativeSocket, {
    get: (Orig, prop) => (prop === Symbol.hasInstance ? (val) => val instanceof MockStreamSocket || val instanceof Orig : Reflect.get(Orig, prop)),
    construct(Orig, args, target) {
      const u = toUrl(args[0])
      return u.host === location.host && u.pathname === "/api/ws"
        ? new MockStreamSocket(u, u.searchParams.has("gzip"), u.searchParams.get("delta") === "1")
        : Reflect.construct(Orig, args, target)
    },
  })

  if (location.pathname === "/admin" || location.pathname.startsWith("/admin/")) {
    window.stop(); document.documentElement.innerHTML = "<head><meta charset=utf-8><meta name=viewport content='width=device-width'></head><body style='font:15px/1.6 system-ui,sans-serif;padding:16px'>这是主题预览站，没有后台。把主题装到你自己的 hub 上，再在那里登录。</body>"
  }
})()
