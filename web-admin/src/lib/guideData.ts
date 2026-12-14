export interface GuideAction {
  label: string
  path: string
  adminOnly?: boolean
  hint?: string
}

export type GuideBlock =
  | { type: "heading"; title: string; subtitle?: string }
  | { type: "paragraph"; text: string }
  | { type: "callout"; tone: "tip" | "warning" | "info"; title: string; text: string }
  | { type: "steps"; items: { title: string; detail: string; action?: GuideAction }[] }
  | { type: "table"; headers: string[]; rows: string[][] }
  | { type: "code"; title?: string; lang?: string; code: string }
  | { type: "shortcuts"; items: { feature: string; location: string; keySetting: string; path: string; adminOnly?: boolean }[] }

export interface GuideSection {
  id: string
  group: "快速上手" | "核心配置" | "运维与排障"
  title: string
  shortTitle: string
  summary: string
  githubFile: string
  entryBreadcrumbs?: string[]
  primaryActions?: GuideAction[]
  keywords: string[]
  blocks: GuideBlock[]
}

export const GITHUB_GUIDE_BASE = "https://github.com/GSDPGIT/rustprobe/blob/main/docs/guide"

export const GUIDE_SECTIONS: GuideSection[] = [
  {
    id: "overview",
    group: "快速上手",
    title: "指南总览与「藏得深的功能」速查地图",
    shortTitle: "总览与速查地图",
    summary: "把所有折叠面板与高级开关摊开在一张表里，点一下直达对应后台页面，不再满屏找入口。",
    githubFile: "README.md",
    keywords: [
      "总览",
      "地图",
      "入口",
      "隐藏",
      "在哪",
      "国旗",
      "地区",
      "三网回程",
      "流媒体",
      "解锁",
      "顶栏",
      "卡片监控",
      "DDNS",
      "RBL",
      "SLA",
      "悬浮",
    ],
    blocks: [
      {
        type: "callout",
        tone: "tip",
        title: "本指南已离线内置于管理后台",
        text: "你可以随时点击顶部或左侧「使用指南」离线查阅、搜索关键字，并直接点击页面内的跳转按钮前往对应配置项；文中的命令模板会自动填入你当前的面板域名。",
      },
      {
        type: "heading",
        title: "高频隐藏功能精准速查",
        subtitle: "为了保持默认页面清爽，部分高级功能收进了折叠面板或下拉模式里",
      },
      {
        type: "shortcuts",
        items: [
          {
            feature: "修改节点国旗（广播 IP / 地区识别不准）",
            location: "节点列表直接点节点旁的国旗图标（或 编辑节点 → 基本信息 → 国旗 / 国家地区）",
            keySetting: "支持中文搜索或代码（HK/JP/US/SG/TW/KR/CN），也可一键恢复按 IP 自动识别",
            path: "/admin/nodes",
          },
          {
            feature: "三网回程路由指纹",
            location: "节点 → 编辑节点 → 展开「安全审计、宿主机深采与原生 DDNS」",
            keySetting: "勾选「三网回程路由」（目标机需安装 traceroute）",
            path: "/admin/nodes",
          },
          {
            feature: "流媒体 / AI 解锁检测",
            location: "节点 → 编辑节点 → 展开「安全审计、宿主机深采与原生 DDNS」",
            keySetting: "勾选「流媒体/AI 解锁」（保存约 16 秒后自动首报）",
            path: "/admin/nodes",
          },
          {
            feature: "节点原生 DDNS / RBL 黑名单",
            location: "节点 → 编辑节点 → 展开「安全审计、宿主机深采与原生 DDNS」",
            keySetting: "底部「动态域名 (DDNS)」与「立即检测 RBL」",
            path: "/admin/nodes",
          },
          {
            feature: "节点卡片专属监控（不占顶栏）",
            location: "探测 → 展开「关键链路 / 被动心跳监控」→ 新增监控",
            keySetting: "首页展示位置选「仅节点卡片展示 (card)」并绑定节点",
            path: "/admin/ping",
          },
          {
            feature: "顶栏动态主出口 + 自动去重",
            location: "探测 → 展开「关键链路 / 被动心跳监控」→ 新增监控",
            keySetting: "主槽选 active，备用槽选 exit:<TAG>",
            path: "/admin/ping",
          },
          {
            feature: "零脚本节点互测同步到卡片",
            location: "探测 → 主动探测任务 → 线路说明 / 备注 (chain)",
            keySetting: "填写 push:<被动心跳ID>，只勾选源节点，自动隐藏于三网矩阵",
            path: "/admin/ping",
          },
          {
            feature: "卡片柱子数 / 30天 SLA 样式 / 悬浮预览开关",
            location: "主题 → 当前主题自定义配置",
            keySetting: "独立调整探针柱子数、SLA 柱子数、6 种样式与悬浮板块",
            path: "/admin/themes",
            adminOnly: true,
          },
          {
            feature: "多公开状态页与独立 CNAME 域名",
            location: "状态页与公告 → 新建状态页",
            keySetting: "自定义 /s/<slug> 路径与 Custom CNAME，支持脱敏与访客订阅",
            path: "/admin/status-pages",
            adminOnly: true,
          },
          {
            feature: "加密异地自动灾备 & GitOps 导入导出",
            location: "数据 → 自动加密备份 / GitOps",
            keySetting: "支持 S3 / R2 / WebDAV / Telegram，打包 DB 与 .key",
            path: "/admin/data",
            adminOnly: true,
          },
        ],
      },
    ],
  },
  {
    id: "install",
    group: "快速上手",
    title: "01. 安装部署、反向代理、升级与回滚",
    shortTitle: "01. 安装与升级",
    summary: "Linux systemd / Docker Compose 部署、WebSocket 反代配置、Agent 接入与一键回滚。",
    githubFile: "install.md",
    entryBreadcrumbs: ["后台 → 节点（生成 Agent 安装命令）", "后台 → 更新（查看最新发行版）"],
    primaryActions: [
      { label: "前往节点页接入 Agent", path: "/admin/nodes" },
      { label: "前往更新页检查版本", path: "/admin/update", adminOnly: true },
    ],
    keywords: ["安装", "部署", "systemd", "docker", "caddy", "nginx", "反代", "websocket", "升级", "回滚", "agent", "健康检查"],
    blocks: [
      {
        type: "heading",
        title: "Hub 目录结构与默认监听",
        subtitle: "确认核心文件路径，避免升级或备份时找错目录",
      },
      {
        type: "table",
        headers: ["路径 / 项", "默认位置", "说明"],
        rows: [
          ["主程序二进制", "/opt/rustprobe/rustprobe-hub", "systemd 服务启动入口"],
          ["SQLite 数据库", "/opt/rustprobe/data/rustprobe.db", "包含节点、监控与压缩时序块"],
          ["信封加密密钥", "/opt/rustprobe/data/rustprobe.db.key", "ChaCha20-Poly1305 密钥，迁移时必须连同 DB 一起备份"],
          ["默认监听地址", "127.0.0.1:28080", "仅本地回环监听，通过反代对外提供 HTTPS"],
        ],
      },
      {
        type: "heading",
        title: "HTTPS 反向代理示例（需开启 WebSocket）",
      },
      {
        type: "code",
        title: "Caddyfile（推荐，自动签发证书）",
        lang: "caddyfile",
        code: `{{HOST}} {\n    reverse_proxy 127.0.0.1:28080\n}`,
      },
      {
        type: "heading",
        title: "Hub 升级、回滚与健康检查",
      },
      {
        type: "code",
        title: "systemd 升级 / 回滚 / 验收命令",
        lang: "bash",
        code: `# 升级到指定签名版本（复用已有配置并自动建检查点）\nsudo sh ./install-hub.sh --version v0.1.0 --yes\n\n# 如需回滚到升级前的检查点（含数据库）\nsudo sh ./install-hub.sh --rollback --yes\n\n# 验收服务状态与健康检查（正常返回 204）\nsystemctl is-active rustprobe-hub\n/opt/rustprobe/rustprobe-hub --version\ncurl -s -o /dev/null -w '%{http_code}\\n' http://127.0.0.1:28080/healthz`,
      },
      {
        type: "callout",
        tone: "info",
        title: "如何接入新的被控机（Agent）",
        text: "前往「节点」页面点击「新增节点 / 一键安装命令」，选择 Linux / macOS / Windows 平台并复制带限时令牌的命令，在目标机器上以 root（或管理员 PowerShell）粘贴运行即可自动验签并上线。",
      },
    ],
  },
  {
    id: "nodes",
    group: "核心配置",
    title: "02. 节点管理、流量计费与资产残值统计",
    shortTitle: "02. 节点与流量计费",
    summary: "精准对齐商家月流量重置日、单/双向统计方式、续费价格残值与批量分组编辑。",
    githubFile: "nodes.md",
    entryBreadcrumbs: ["后台 → 节点 → 编辑节点"],
    primaryActions: [{ label: "打开节点管理", path: "/admin/nodes" }],
    keywords: ["节点", "流量", "单向", "双向", "重置日", "残值", "价格", "币种", "到期", "国旗", "标签", "批量编辑"],
    blocks: [
      {
        type: "heading",
        title: "关键配置项说明",
      },
      {
        type: "table",
        headers: ["配置项", "作用说明", "推荐写法 / 选项"],
        rows: [
          ["国旗 / 国家地区 (country_pin)", "广播 IP 或中转机地区识别不准时手动切换国旗（列表点国旗图标也能秒改）", "支持中文搜索或两位代码：HK / JP / US / SG / TW / KR / CN；留空恢复自动"],
          ["公开备注 / 标签", "在首页卡片顶部渲染为线路与配置胶囊标签", "如：CN2 GIA | 1000Mbps | 传家宝 | DMIT"],
          ["流量计算方式", "对齐商家单向或双向计费，避免统计偏差", "双向合计 (sum) / 仅出站 (out) / 仅入站 (in) / 取大值 (max)"],
          ["每月重置日", "对齐 VPS 账单日自动清零月流量进度环", "1–31（例如 4、18、28）"],
          ["价格 / 币种 / 到期日", "驱动顶部「资产与持有成本」卡与底部残值徽章", "支持 CNY/USD/EUR/JPY；买断或免费到期显示 ∞"],
        ],
      },
      {
        type: "callout",
        tone: "tip",
        title: "多台机器统一配置：使用「批量编辑」",
        text: "在「节点」页面勾选左侧多选框，点击顶部出现的「批量编辑」，可一次性为多台节点统一修改分组、公开可见性，或同时开启三网回程路由与流媒体解锁。",
      },
    ],
  },
  {
    id: "probe-extra",
    group: "核心配置",
    title: "03. 三网回程路由、流媒体/AI 解锁、安全审计与原生 DDNS",
    shortTitle: "03. 回程路由与解锁",
    summary: "解决「为什么卡片没有三网回程路由和流媒体解锁」——详解折叠区里的 4 项扩展开关与 traceroute 补装。",
    githubFile: "probe-extra.md",
    entryBreadcrumbs: ["后台 → 节点 → 编辑节点 → 展开「安全审计、宿主机深采与原生 DDNS」"],
    primaryActions: [{ label: "前往节点页开启扩展探针", path: "/admin/nodes" }],
    keywords: [
      "三网回程",
      "回程路由",
      "流媒体",
      "解锁",
      "netflix",
      "chatgpt",
      "claude",
      "youtube",
      "probe_extra",
      "traceroute",
      "ssh",
      "homelab",
      "proxmox",
      "zfs",
      "ups",
      "rbl",
      "ddns",
    ],
    blocks: [
      {
        type: "callout",
        tone: "warning",
        title: "默认全部关闭，需按需勾选开启",
        text: "为避免对国内入口机或低配小鸡产生额外外连请求，回程路由与流媒体解锁默认处于关闭状态。在「节点 → 编辑节点」底部展开「安全审计、宿主机深采与原生 DDNS」勾选保存，约 15–30 秒后首页卡片、悬浮预览卡和详情页就会自动亮出。",
      },
      {
        type: "heading",
        title: "四大扩展探针开关（probe_extra）",
      },
      {
        type: "table",
        headers: ["开关名称", "采集频率", "说明与展示位置"],
        rows: [
          ["三网回程路由", "首报 ~12s，每 12 小时刷新", "自动识别 CN2 GIA / CN2 GT / CU 9929 / CU 4837 / CMIN2 / CMI / 163 骨干（v5.3.9+ Linux 原生零依赖，免装 traceroute）"],
          ["流媒体 / AI 解锁", "首报 ~16s，每 12 小时刷新", "低流量并发检测 12 项：Netflix / Disney+ / YouTube / TikTok / Spotify / Prime Video / ChatGPT / Claude / Gemini / Grok / B站港澳台 / 动画疯"],
          ["SSH 爆破与登录审计", "实时", "统计爆破拦截数，陌生 IP 登录 root 时秒级触发告警"],
          ["宿主机遥测 (Homelab)", "随心跳上报", "采集 Proxmox VE (LXC/QEMU)、ZFS zpool、NUT/apcupsd UPS 指标"],
        ],
      },
      {
        type: "heading",
        title: "开了回程路由却显示「暂无回程路由数据」？",
        subtitle: "95% 是因为精简版 Debian / Ubuntu 镜像未预装 traceroute 命令",
      },
      {
        type: "code",
        title: "Debian / Ubuntu 一行补装并立刻触发首报",
        lang: "bash",
        code: `apt-get update -qq && apt-get install -y traceroute && systemctl restart rustprobe-agent`,
      },
      {
        type: "code",
        title: "CentOS / Rocky / AlmaLinux 或 Alpine",
        lang: "bash",
        code: `# CentOS / Rocky / AlmaLinux\nyum install -y traceroute && systemctl restart rustprobe-agent\n\n# Alpine Linux\napk add --no-cache traceroute && rc-service rustprobe-agent restart`,
      },
      {
        type: "heading",
        title: "同折叠区里的另外两项实用工具",
      },
      {
        type: "steps",
        items: [
          {
            title: "IP 信誉与 RBL 黑名单检测",
            detail: "点击「立即检测 RBL」即可核查当前节点公网 IP 是否进入主流垃圾邮件/反欺诈黑名单（DNSBL）。",
          },
          {
            title: "节点原生 DDNS（动态域名）",
            detail: "支持 Cloudflare / DNSPod / 阿里云 DNS。绑定后节点公网 IP 变更时由 Hub 秒级更新 A / AAAA 记录，无需在节点额外装 DDNS 客户端。",
          },
        ],
      },
    ],
  },
  {
    id: "network-checks",
    group: "核心配置",
    title: "04. 网络监控：三网延迟矩阵、顶部关键链路与卡片专属监控",
    shortTitle: "04. 顶栏与卡片监控",
    summary: "掌握主动探测、顶部 5 胶囊动态主出口去重、仅卡片展示 (card) 以及零脚本节点互测 (push:<ID>)。",
    githubFile: "network-probes.md",
    entryBreadcrumbs: ["后台 → 探测 → 主动探测 / 展开「关键链路 / 被动心跳监控」"],
    primaryActions: [{ label: "前往探测页配置监控", path: "/admin/ping" }],
    keywords: [
      "网络监控",
      "探测",
      "顶栏",
      "关键链路",
      "卡片监控",
      "card",
      "active",
      "exit",
      "push",
      "节点互测",
      "桥接",
      "软路由",
      "openwrt",
      "mihomo",
      "title",
      "node",
      "三网矩阵",
      "链路测速",
    ],
    blocks: [
      {
        type: "heading",
        title: "顶部关键链路 vs 节点卡片专属监控（4 种展示模式）",
        subtitle: "在「探测 → 关键链路 / 被动心跳监控 → 新增/编辑」里通过「首页展示位置与模式」一键控制",
      },
      {
        type: "table",
        headers: ["模式", "底层 group_name", "首页显示规则", "典型场景"],
        rows: [
          ["顶栏展示（标准）", "留空或自定义分组", "显示在顶部关键链路栏；如绑定节点也会同步显示在卡片", "家庭→OpenAI 等全局关键指标"],
          ["仅节点卡片展示", "card", "只显示在所绑定节点的卡片上，绝不占顶栏", "家庭→PO0-SH入口、PO0HK→WAP-SG出口等单机条"],
          ["顶栏动态主出口", "active", "固定置顶在顶栏第 1 位，支持 ?title= 动态改名", "家庭→当前出口(DMIT-MALIBU)"],
          ["顶栏备用出口", "exit:<TAG>", "当第 1 位主出口括号内正好是 <TAG> 时自动隐藏去重", "多条备用线路轮换，顶栏恒定清爽 5 胶囊"],
        ],
      },
      {
        type: "heading",
        title: "方法一：零脚本节点互测自动同步到目标卡片（推荐）",
        subtitle: "用一台探针（如 PO0-HK / KFC-JP）测另一台落地机，自动显示在落地机卡片上，且不污染三网矩阵",
      },
      {
        type: "steps",
        items: [
          {
            title: "第 1 步：新建一条「仅节点卡片展示」的被动心跳",
            detail: "在「探测 → 关键链路 / 被动心跳监控」点击新增：名称填如「PO0HK→WAP-SG出口」，展示位置选「仅节点卡片展示 (card)」，绑定节点选目标机（WAP-SG），勾选公开并保存。记下列表左侧的 #ID（例如 #12）。",
            action: { label: "去探测页新建", path: "/admin/ping" },
          },
          {
            title: "第 2 步：在上方「主动探测」建一条桥接任务",
            detail: "探测目标填目标机 IP（若目标禁 Ping 如甲骨文云，类型改 TCP 并填 IP:443 或 IP:80）；分配节点「只勾选发起测速的源节点（如 PO0-HK）」；在「线路说明 / 备注」填入 push:12；取消勾选自动加入与钉在卡片。保存后 60 秒内目标卡片自动变绿！",
          },
        ],
      },
      {
        type: "heading",
        title: "方法二：家庭软路由 / 外部脚本推送到顶栏或卡片",
        subtitle: "创建被动心跳后会得到专属 URL，支持 GET / POST 携带延迟、状态、动态标题与动态改绑卡片",
      },
      {
        type: "code",
        title: "软路由 / Cron 上报命令模板（已自动替换你的域名）",
        lang: "bash",
        code: `# 1. 推送普通或仅卡片监控\ncurl -fsS "{{SITE}}/api/push/<你的TOKEN>?status=ok&ping=53&msg=ICMP_OK"\n\n# 2. 推送动态主出口（带中文标题建议用 curl -G --data-urlencode）\ncurl -fsS -G \\\n  --data-urlencode "status=ok" \\\n  --data-urlencode "ping=88" \\\n  --data-urlencode "msg=E2E_PO0_HK" \\\n  --data-urlencode "title=家庭→当前出口(PO0-HK)" \\\n  "{{SITE}}/api/push/<你的TOKEN>"\n\n# 可选参数：&node=节点名（动态把该监控条改绑到指定卡片，传 none 解除绑定）`,
      },
      {
        type: "callout",
        tone: "tip",
        title: "如何把主动探测钉在所有卡片上（如 OpenAI 响应）？",
        text: "在「探测」上方新建或编辑主动探测任务，勾选「钉在节点卡片上 (card_pin)」即可让所有被分配该任务的节点卡片统一展示一条延迟进度条。",
      },
    ],
  },
  {
    id: "themes-sla",
    group: "核心配置",
    title: "05. 主题外观、卡片柱子数、30 天 SLA 与独立状态页",
    shortTitle: "05. 主题、SLA 与状态页",
    summary: "自定义 7 套独立皮肤（含 QUITAVIEW 黑曜石）、卡片探针与 SLA 柱子数、6 种在线率风格、悬浮全景卡开关与 CNAME 状态页。",
    githubFile: "themes-and-sla.md",
    entryBreadcrumbs: ["后台 → 主题 → 自定义配置", "后台 → 状态页与公告"],
    primaryActions: [
      { label: "前往主题外观配置", path: "/admin/themes", adminOnly: true },
      { label: "前往状态页与公告", path: "/admin/status-pages", adminOnly: true },
    ],
    keywords: ["主题", "皮肤", "壁纸", "毛玻璃", "柱子", "sla", "在线率", "悬浮", "全景", "状态页", "cname", "公告", "小组件", "海报"],
    blocks: [
      {
        type: "heading",
        title: "旗舰主题可视化自定义项（无需改代码）",
      },
      {
        type: "table",
        headers: ["配置项", "可调范围 / 选项", "效果"],
        rows: [
          ["卡片探针柱子数 (push_strip_bars)", "12 – 60", "独立控制卡片上专属出口条与 OpenAI 响应条的柱子密度"],
          ["30 天 SLA 柱子数 (sla_strip_bars)", "7 – 60（默认 30）", "独立控制卡片底部在线率历史条的展示天数"],
          ["SLA 展示样式", "6 种预设（与探针一致 / 经典 / 胶囊 / 圆点 / 热力图 / 仅徽章）", "可自由切换风格或彻底隐藏 SLA 条"],
          ["卡片显示回程 / 解锁胶囊", "开 / 关（默认关闭）", "独立控制首页节点卡片上是否平铺回程与流媒体胶囊，关闭后卡片更清爽，悬浮浮窗与详情页仍完整显示"],
          ["悬浮全景卡开关", "回程路由 / 流媒体解锁 / 延迟图表 / 硬件容器", "按需精简鼠标悬停预览窗口的内容"],
          ["默认首页视图", "卡片 / 紧凑 / 表格 / 矩阵 / 地图", "决定访客打开首页时默认看到的视图模式"],
        ],
      },
      {
        type: "heading",
        title: "独立状态页与自定义域名（Custom CNAME）",
      },
      {
        type: "steps",
        items: [
          {
            title: "创建对外状态页 (/s/<slug>)",
            detail: "可仅勾选部分节点分组展示，并开启脱敏模式隐藏真实 IP 与敏感宿主机信息，适合直接发给客户查看。",
            action: { label: "管理状态页", path: "/admin/status-pages", adminOnly: true },
          },
          {
            title: "绑定独立域名与访客订阅",
            detail: "填入独立域名并做 CNAME 指向主控域名，即可用专属域名直接打开该状态页；访客可自助订阅 RSS、Webhook 或浏览器锁屏 Web Push。",
          },
        ],
      },
    ],
  },
  {
    id: "notify-backup",
    group: "运维与排障",
    title: "06. 告警通知、多用户分权、轻运维与加密异地灾备",
    shortTitle: "06. 告警、安全与备份",
    summary: "配置多通道告警与防抖阈值、RBAC 子账号分组隔离、Ed25519 轻运维及自动加密备份恢复。",
    githubFile: "notify-security-backup.md",
    entryBreadcrumbs: ["后台 → 通知", "后台 → 安全", "后台 → 数据"],
    primaryActions: [
      { label: "配置告警通知", path: "/admin/notify", adminOnly: true },
      { label: "管理安全与分权", path: "/admin/security", adminOnly: true },
      { label: "配置加密异地备份", path: "/admin/data", adminOnly: true },
    ],
    keywords: ["告警", "通知", "telegram", "webhook", "邮件", "webpush", "安全", "totp", "passkey", "rbac", "子账号", "运维", "ed25519", "备份", "s3", "r2", "webdav", "gitops"],
    blocks: [
      {
        type: "heading",
        title: "告警通知与防误报技巧",
      },
      {
        type: "paragraph",
        text: "支持 Telegram Bot、通用 Webhook（飞书/钉钉/企业微信/Bark）、SMTP 邮件与原生 VAPID Web Push。针对家庭宽带等偶发波动链路，建议在被动心跳中保持「连续失败 3 次后告警」与 60 秒宽限期，能过滤绝大多数瞬时抖动。",
      },
      {
        type: "heading",
        title: "多用户 RBAC 角色分工",
      },
      {
        type: "table",
        headers: ["角色", "可访问范围", "适用对象"],
        rows: [
          ["Admin", "全部页面与系统级安全/备份设置", "站点主管理员"],
          ["Operator", "仅授权分组内的节点管理与探测配置", "协助运维的团队成员"],
          ["Viewer", "仅只读查看授权分组的监控数据与历史", "需要登录查看私密节点的客户"],
        ],
      },
      {
        type: "heading",
        title: "异地加密备份校验与恢复命令",
      },
      {
        type: "code",
        title: "本地校验与解封 .rpbk 加密备份（同时还原 rustprobe.db 与 .key）",
        lang: "bash",
        code: `export RUSTPROBE_BACKUP_PASSPHRASE='你的备份口令'\n\n# 校验归档完整性\n/opt/rustprobe/rustprobe-hub --verify-backup backup.rpbk\n\n# 解封恢复到新路径\n/opt/rustprobe/rustprobe-hub --unseal-backup backup.rpbk --db /opt/rustprobe/data/rustprobe-restored.db`,
      },
    ],
  },
  {
    id: "faq",
    group: "运维与排障",
    title: "07. 常见问题与高频排障 FAQ",
    shortTitle: "07. 常见问题 FAQ",
    summary: "汇总最常遇到的 6 个实战问题与一键排查方案。",
    githubFile: "faq.md",
    keywords: ["faq", "问题", "排障", "空白", "暂无", "甲骨文", "oracle", "禁ping", "超时", "下线", "迁移", "key", "矩阵"],
    blocks: [
      {
        type: "steps",
        items: [
          {
            title: "Q1：开了三网回程路由，为什么还是显示「暂无回程路由数据」？",
            detail: "首先确认已在「节点 → 编辑 → 安全审计、宿主机深采与原生 DDNS」勾选了三网回程路由；若已勾选，95% 是该 VPS 精简系统未安装 traceroute。在目标机运行 apt-get update -qq && apt-get install -y traceroute && systemctl restart rustprobe-agent，等 15–30 秒即可恢复。",
            action: { label: "查看补装命令", path: "/admin/guide#probe-extra" },
          },
          {
            title: "Q2：如何让某条监控只显示在节点卡片，绝不挤占顶栏？",
            detail: "编辑该被动心跳监控，将「首页展示位置与模式」选为「仅节点卡片展示 (card)」，并在「绑定到节点卡片」里选中目标机器即可。",
            action: { label: "前往探测页调整", path: "/admin/ping" },
          },
          {
            title: "Q3：甲骨文云（Oracle）等禁 Ping 机器怎么做节点互测？",
            detail: "新建用于 push:<ID> 桥接的主动探测时，把探测类型从 ICMP 改为 TCP，目标填写目标机开放的端口（如 144.24.69.137:443 或 146.56.104.108:80）即可稳定测通。",
          },
          {
            title: "Q4：节点互测任务为什么不会出现在三网延迟矩阵里？",
            detail: "v5.3.6 起，凡是「线路说明 / 备注」以 push:<ID> 开头的主动探测任务，都会被 Hub 识别为卡片专属互测桥接——结果直写对应卡片，自动排除在三网延迟矩阵与源节点自身延迟图之外。",
          },
          {
            title: "Q5：软路由推送为什么偶尔报「超时下线」？",
            detail: "确保定时周期 ≤ 监控周期（如都是 60 秒）并保留 60 秒宽限期；脚本里给每个 curl/测速加 6–10 秒超时并用后台并行 (& + wait) + flock 防重入，避免单条超时拖慢整轮上报。",
          },
          {
            title: "Q6：迁移主控时只拷贝了 rustprobe.db，为什么所有令牌都失效了？",
            detail: "敏感令牌使用 ChaCha20-Poly1305 独立信封加密，密钥存放在 /opt/rustprobe/data/rustprobe.db.key。迁移或备份时必须同时保留 rustprobe.db 与 rustprobe.db.key（或直接使用后台加密备份归档）。",
          },
        ],
      },
    ],
  },
]

export const GUIDE_GROUPS: GuideSection["group"][] = ["快速上手", "核心配置", "运维与排障"]

export function renderGuideCode(template: string, site: string): string {
  const cleanSite = (site || "https://status.example.com").replace(/\/+$/, "")
  const host = cleanSite.replace(/^https?:\/\//i, "")
  return template.replaceAll("{{SITE}}", cleanSite).replaceAll("{{HOST}}", host)
}

export function filterGuideSections(query: string): GuideSection[] {
  const q = query.trim().toLowerCase()
  if (!q) return GUIDE_SECTIONS
  return GUIDE_SECTIONS.filter((s) => {
    if (
      s.title.toLowerCase().includes(q)
      || s.shortTitle.toLowerCase().includes(q)
      || s.summary.toLowerCase().includes(q)
      || s.keywords.some((k) => k.toLowerCase().includes(q))
    ) {
      return true
    }
    return s.blocks.some((b) => {
      switch (b.type) {
        case "heading":
          return b.title.toLowerCase().includes(q) || (b.subtitle?.toLowerCase().includes(q) ?? false)
        case "paragraph":
          return b.text.toLowerCase().includes(q)
        case "callout":
          return b.title.toLowerCase().includes(q) || b.text.toLowerCase().includes(q)
        case "steps":
          return b.items.some((i) => i.title.toLowerCase().includes(q) || i.detail.toLowerCase().includes(q))
        case "table":
          return b.headers.some((h) => h.toLowerCase().includes(q)) || b.rows.some((r) => r.some((c) => c.toLowerCase().includes(q)))
        case "code":
          return (b.title?.toLowerCase().includes(q) ?? false) || b.code.toLowerCase().includes(q)
        case "shortcuts":
          return b.items.some(
            (i) =>
              i.feature.toLowerCase().includes(q)
              || i.location.toLowerCase().includes(q)
              || i.keySetting.toLowerCase().includes(q),
          )
      }
    })
  })
}
