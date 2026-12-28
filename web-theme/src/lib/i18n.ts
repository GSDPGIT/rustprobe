import { observable } from "./lifetime"

export type LangCode = "zh-CN" | "en-US" | "ja-JP"

export const ZH_DICT = {
  // Header & Views
  viewGrid: "卡片",
  languageLoadFailed: "语言包加载失败，点击重试。若仍失败，请刷新页面。",
  viewCompact: "紧凑",
  viewTable: "表格",
  viewMatrix: "矩阵",
  viewMap: "地图",
  statusBadge: "状态徽章",
  console: "控制台",
  login: "登录",
  themeLight: "亮色模式",
  themeDark: "暗色模式",
  themeSystem: "跟随系统",
  skinTitle: "切换外观皮肤",
  skinReset: "恢复默认",
  skinRustProbe: "RustProbe 旗舰",
  skinRustProbeDesc: "Apple / Linear 纯净高定",
  skinCrystal: "琉璃幻境",
  skinCrystalDesc: "流体极光 · 磨砂玻璃",
  skinCyber: "赛博遥测",
  skinCyberDesc: "NOC 霓虹 · LED 格栅",
  skinTerminal: "极客终端",
  skinTerminalDesc: "Beszel / Grafana 等宽风",
  skinBento: "奶油便当",
  skinBentoDesc: "Notion 暖纸 · 护眼大圆角",
  skinObsidian: "曜石黑金",
  skinObsidianDesc: "Vercel / Raycast 奢华流金",
  skinLumina: "流光分段",
  skinLuminaDesc: "20段胶囊条 · 极简清爽",

  // Summary Bento
  healthTitle: "在线健康度",
  bandwidthTitle: "全网实时带宽",
  trafficTitle: "当月消耗流量",
  todayPrefix: "今日",
  totalPrefix: "累计",
  computeTitle: "算力与存储池",
  reportingNodes: "有读数的节点",
  noThroughput: "暂无带宽读数",
  waitingThroughput: "等待下一次采样",
  knownCapacity: "已知容量",
  coresUnit: "核",
  mem: "内存",
  storage: "存储",
  peakLoad: "峰值负载:",
  noOnlineLoad: "暂无在线节点上报负载",
  billingTitle: "资产与持有成本",
  remPrefix: "剩",
  monthlyPrefix: "月均",
  perMonth: "/月",
  expiringCountSuffix: "台将到期",

  // Toolbar & Filters
  all: "全部",
  ungrouped: "未分组",
  groupByGroup: "按分组",
  groupByRegion: "按地区",
  unknownRegion: "未知地区",
  searchPlaceholder: "搜索节点、线路、解锁…",
  online: "在线",
  offline: "离线",
  maint: "维护中",
  pending: "未接入",
  expiring: "将到期",
  sortDefault: "默认排序",
  sortName: "节点名称",
  sortUptime: "在线时长",
  sortSla: "30 天 SLA",
  sortSpeed: "实时网速",
  sortCpu: "CPU 负载",
  sortMem: "内存占用",
  sortTraffic: "流量使用率",
  sortExpiry: "到期时间",
  sortValue: "剩余价值",
  resetFilter: "重置筛选",
  noMatch: "没有匹配当前筛选条件的节点。",
  noNodes: "暂无监控节点，请前往管理后台添加服务器。",
  connecting: "正在连接监控中心…",
  retry: "重试连接",

  // Node Card / Rows / Detail
  monthTraffic: "月流量",
  loadLabel: "负载",
  nodeOffline: "节点已离线",
  scheduledMaint: "计划维护中",
  waitingReport: "等待首次上报…",
  backToList: "返回列表",
  sharePoster: "分享 / 出鸡海报",
  sla30dTitle: "近 30 天逐日可用性 (SLA)",
  cpuCard: "处理器与负载",
  memCard: "内存与交换空间",
  diskCard: "存储分区与实时 I/O",
  diskSample: "按名称列出前 15 个分区和其余分区中使用率最高的一个。总量包含未列出的分区。",
  diskLimit: "已达到上报上限，部分分区可能未列出。",
  diskPartial: "分区明细不完整。",
  netCard: "网络、连接与账单",
  homelabTitle: "Homelab 宿主机矩阵",
  netSecTitle: "网络安全与边界诊断",
  ipBlocked: "疑似被墙",
  portBlocked: "端口阻断",
  trueDown: "真实宕机",
  upsOnBattery: "UPS 电池供电",
  sshBlockedLabel: "SSH 累计拦截爆破",

  // WorldMap
  mapTitle: "全球边缘节点态势与跨洲脉冲拓扑",
  mapRankingTitle: "全球区域集群排行",
  mapAllRegions: "全部地区",

  // StatusPage & Subscribe Modal
  spLoading: "正在加载公开状态页…",
  spAllOk: "所有核心服务运行正常",
  spStale: "刷新失败，当前状态未知。下方为上次成功获取的数据。",
  spLastSuccess: "上次更新",
  spDegraded: "部分可用区性能降级或排查中",
  spMaint: "计划维护进行中 · 核心业务受控运行",
  spOutage: "核心服务中断抢修中",
  spExportReport: "导出月度 SLA 报告",
  spRss: "RSS 订阅",
  spSubscribe: "订阅通知",
  spTimeline: "服务事件与计划维护时间线",
  spNoActive: "当前无活跃故障",
  spNoIncidents: "过去 30 天内无服务中断或故障事件记录，所有可用区持续稳定运行。",
  spMatrixTitle: "多地域服务连通性与延迟矩阵 (24h)",
  spLoadFailed: "无法加载公开状态页：",
  spRetryLoad: "重试加载",
  viewLoadFailed: "组件加载失败。若重试仍失败，请刷新页面。",
  dismissNotice: "关闭提示",
  spRefreshTitle: "立即刷新状态数据",
  spRssTitle: "订阅状态事件 RSS 2.0 Feed",
  spSslSection: "HTTPS / SSL 拨测与证书监测",
  spSslHealthy: "正常",
  spOnlineCount: "在线",
  spMatrixNodeCol: "监控节点",
  spResolvedAt: "已恢复",
  spCoreGroup: "核心服务节点",
  spSvcDownSuffix: "服务异常",
  spSvcOkSuffix: "守护正常",
  nodeNotFound: "节点不存在或未公开显示。",
  backToFleet: "返回节点列表",
} as const

export type I18nKey = keyof typeof ZH_DICT
export type I18nDict = Record<I18nKey, string>

export function normalizeLang(raw?: string | null): LangCode {
  const v = (raw || "").trim().toLowerCase()
  if (v.startsWith("en")) return "en-US"
  if (v.startsWith("ja") || v === "jp") return "ja-JP"
  return "zh-CN"
}

// One immutable view per dictionary change, not one language object
// and two prefix checks for every visible node on every live sample.
function language(lang: LangCode, dict: I18nDict) {
  const view = { lang, en: lang === "en-US", ja: lang === "ja-JP", t, setLang }
  return { dict, view }
}
const locale = observable(language("zh-CN", ZH_DICT))
const dictCache: Partial<Record<LangCode, I18nDict>> = { "zh-CN": ZH_DICT }
export const getLang = () => locale.current().view.lang
export function t(key: I18nKey): string {
  return locale.current().dict[key] ?? ZH_DICT[key]
}

let loadSeq = 0
const languageError = observable<LangCode | null>(null)
export const useLanguageError = languageError.useSnapshot

async function activate(lang: LangCode, remember = false) {
  const seq = ++loadSeq
  if (languageError.current()) languageError.publish(null)
  let dict = dictCache[lang]
  if (!dict) {
    try {
      dict = lang === "en-US"
        ? (await import("./locales/en")).EN_DICT
        : (await import("./locales/ja")).JA_DICT
      dictCache[lang] = dict
    } catch {
      if (seq === loadSeq) languageError.publish(lang)
      return locale.current().dict
    }
  }
  if (seq !== loadSeq) return locale.current().dict
  // Commit all three only once the most recent selection is available.
  if (typeof document !== "undefined") document.documentElement.lang = lang
  if (remember) {
    try { localStorage.setItem("rustprobe_lang", lang) } catch { /* storage is optional */ }
  }
  locale.publish(language(lang, dict))
  return dict
}

export async function setLang(input: LangCode | "zh" | "en" | "ja" | "jp"): Promise<I18nDict> {
  return activate(normalizeLang(input), true)
}

// URL preferences last for this visit only.
function restoreLanguage() {
  try {
    const override = typeof location !== "undefined" && new URLSearchParams(location.search).get("lang")
    const lang = normalizeLang(override || localStorage.getItem("rustprobe_lang") || "zh-CN")
    if (lang !== "zh-CN") void activate(lang)
  } catch { /* storage is optional */ }
}
restoreLanguage()

export const useI18n = () => locale.useSnapshot().view
