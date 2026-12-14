# 03. 三网回程路由、流媒体解锁、安全审计与原生 DDNS

> 对应后台页面：`节点 (/admin/nodes)` → 点击目标节点 **「编辑」** → 展开底部折叠栏 **「安全审计、宿主机深采与原生 DDNS」**

这是 RustProbe 里**最容易被忽略的高级功能区**。为了保持探针默认零侵入、低流量，以下四项扩展采集（底层 `probe_extra` 位掩码）**默认全部关闭**，按需勾选即可实时下发给 Agent。

---

## 1. 四大扩展探针开关（`probe_extra`）

| 开关名称 | 位值 | 采集周期 | 功能说明 |
| :--- | :---: | :---: | :--- |
| **三网回程路由** | `1` | 开启后 ~12 秒首报，每 12 小时刷新 | 从该 VPS 并行反向追踪电信/联通/移动测试点，自动识别 `CN2 GIA`、`CN2 GT`、`CU 9929`、`CU 4837`、`CMIN2`、`CMI`、`163 骨干` 等线路指纹（**`v5.3.9+` Linux 原生 `IP_RECVERR` 零依赖实现，免装 `traceroute`**） |
| **流媒体 / AI 解锁** | `2` | 开启后 ~16 秒首报，每 12 小时刷新 | 低流量并发检测 **12 项**：`Netflix`、`Disney+`、`YouTube`、`TikTok`、`Spotify`、`Prime Video`、`ChatGPT`、`Claude`、`Gemini`、`Grok`、`Bilibili 港澳台`、`巴哈姆特动画疯` 及对应地区码 |
| **SSH 爆破与登录审计** | `4` | 实时 | 统计 SSH 失败尝试次数，并在陌生 IP 成功登录 `root` 时秒级触发安全告警 |
| **宿主机深度遥测（Homelab）** | `8` | 随指标上报 | 自动采集 Proxmox VE（LXC/QEMU 虚拟机列表）、ZFS `zpool` 健康状态、NUT/apcupsd UPS 电量与负载（无对应硬件时不渲染） |

### 开启后在哪里看到效果？

保存后约 **15–30 秒** 自动显示在以下 4 个位置：
1. **首页节点卡片**：自动渲染回程线路与流媒体解锁胶囊。
2. **悬浮全景预览卡**：鼠标悬停或点击预览按钮时，展示完整的 **「三网回程路由」** 与 **「流媒体 / AI 解锁」** 两个板块。
3. **节点完整详情页**：展示完整三网回程延迟、详细说明与全部流媒体/AI 检测条目。
4. **表格 / 紧凑视图 & 分享海报**：同步显示线路与解锁标签。

> **建议**：国内纯入口机（如国内腾讯云/阿里云 BGP 中转机）不需要开启三网回程与流媒体解锁，仅对海外中转机和落地机开启即可。

---

## 2. 为什么开了「三网回程路由」还是显示「暂无回程路由数据」？

> **最常见原因（95% 都是这个）**：目标 VPS 是最小化 Debian / Ubuntu 系统镜像，**系统里未预装 `traceroute` 命令行工具**。

Agent 执行三网回程探测时会调用系统的 `traceroute`（UDP 模式，普通非特权 `rustprobe-agent` 用户即可安全执行，无需 root 权限）。在缺失 `traceroute` 的机器上执行以下一行命令即可秒出结果：

### Debian / Ubuntu

```bash
apt-get update -qq && apt-get install -y traceroute && systemctl restart rustprobe-agent
```

### CentOS / Rocky / AlmaLinux / Fedora

```bash
yum install -y traceroute && systemctl restart rustprobe-agent
```

### Alpine Linux

```bash
apk add --no-cache traceroute && rc-service rustprobe-agent restart
```

执行后等待 **15–30 秒**刷新面板即可看到三网回程路由指纹。

---

## 3. IP 信誉与 RBL 黑名单检测

在同一折叠区 **「IP 信誉与邮件/反欺诈黑名单 (DNSBL / RBL)」** 中，点击 **「立即检测」** 即可核查该节点公网 IP 是否被 Spamhaus、SpamCop 等主流黑名单收录，非常适合排查发件拒信或 IP 脏污问题。

---

## 4. 节点原生 DDNS（自动同步公网 IP 变更）

在同一折叠区底部 **「动态域名 (DDNS)」** 中，可直接为动态 IP 家宽机、软路由或拨号 VPS 绑定域名：

- 支持服务商：**Cloudflare**、**DNSPod (腾讯云)**、**阿里云 DNS**
- 支持协议：IPv4 (`A`)、IPv6 (`AAAA`) 或双栈
- 触发机制：节点公网 IP 变化后由 Hub 秒级调用 API 自动更新 DNS 解析，无需在节点额外安装 DDNS 客户端。

> 若 Hub 前面挂了反向代理，请确认按 [README 中的 DDNS 安全来源说明](../../README.md#4-安全配置-ddns-地址来源) 配置 `RUSTPROBE_DDNS_PROXY_IPS`。

---

[← 上一章：02. 节点管理与流量计费](./nodes.md) · [下一章：04. 网络监控与关键链路 →](./network-probes.md)
