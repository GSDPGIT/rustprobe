<h1 align="center">RustProbe</h1>

> **v0.1.0 新通道**：全新 RustProbe 发行线，支持离线 Ed25519 签名校验、防降级保护与 CycloneDX SBOM 供应链清单。从 5.x 迁移或同版本切换前请先阅读[备份、迁移与回退说明](docs/releases/v0.1.0.md)。

<p align="center">
  <strong>轻到无感，天生只读。</strong><br />
  Rust 静态单文件服务器探针 · 零 WebShell 无终端 · 原生只读 MCP · 19 套明暗双配色皮肤
</p>

<p align="center">
  <a href="https://rustprobe.com"><strong>官网</strong></a> ·
  <a href="https://demo.rustprobe.com"><strong>在线演示</strong></a> ·
  <a href="https://rustprobe.com/themes"><strong>主题商店</strong></a> ·
  <a href="https://rustprobe.com/docs"><strong>完整文档</strong></a> ·
  <a href="https://rustprobe.com/compare"><strong>性能对比</strong></a> ·
  <a href="https://rustprobe.com/en/"><strong>English</strong></a>
</p>

<p align="center">
  <img alt="Release" src="https://img.shields.io/github/v/release/GSDPGIT/rustprobe?style=flat-square&color=0071e3" />
  <img alt="Hub" src="https://img.shields.io/badge/Hub-8.0_MiB_%7C_6.73_MiB_RAM-10b981?style=flat-square" />
  <img alt="Agent" src="https://img.shields.io/badge/Agent-2.5_MiB_%7C_~4.5_MiB_RAM-0284c7?style=flat-square" />
  <img alt="Security" src="https://img.shields.io/badge/WebShell-0_RCE_%7C_Ed25519_%7C_SBOM-0f172a?style=flat-square" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-64748b?style=flat-square" />
</p>

<p align="center">
  <a href="https://demo.rustprobe.com">
    <img src="docs/screenshots/dashboard-light.png" alt="RustProbe Flagship Light Dashboard (s317)" width="100%" />
  </a>
</p>

---

## 界面预览（v0.1.0 旗舰面板）

内置 **5 种视图**（卡片 / 表格 / 紧凑列表 / 延迟矩阵 / 全球地图）与 **19 套明暗双配色布局皮肤 × 6 套配色方案**；卡片、表格与紧凑视图均支持视口虚拟化（500 节点稳态流畅滚动，支持 `Ctrl+F` 与打印自动展开）。

| Flighty 航电（暗色 · `s516`） | Matrix 终端（暗色 · `s94`） |
| :---: | :---: |
| ![Flighty Dark](docs/screenshots/dashboard-dark-flighty.png) | ![Matrix Terminal Dark](docs/screenshots/dashboard-dark-terminal.png) |
| **延迟矩阵视图（多区域探测与抖动）** | **节点详情（实时曲线 · 三网回程 · 解锁 · 容器）** |
| ![Matrix View](docs/screenshots/matrix-view.png) | ![Node Detail](docs/screenshots/node-detail-ping.png) |

---

## 核心特性

- **极轻单文件与高效存储**：Hub `8.0 MiB`（12 节点在线实测 `6.73 MiB RAM`，端到端回归峰值 `28.2 MiB`）、Agent `2.5 MiB`（常态 `~4.5 MiB RAM`，E2E 峰值 `10.6 MiB`）；内嵌 SQLite + Gorilla 时序压缩 + CBOR 字典编码，零外部数据库依赖。
- **天生只读与纵深安全**：
  - 架构级零 WebShell / 零任意命令执行（`0 RCE`），支持 OAuth / Passkey / TOTP 无密码后台登录与细粒度会话隔离。
  - 第三方主题强制 `null-origin` CSP 浏览器沙箱隔离；内置默认主题配置经严格白名单与 CSS/URL 安全清洗（磁盘替换默认主题时保留 manifest 合法声明的扩展键）。
  - 全平台制品离线 **Ed25519** 签名 + ChaCha20 静态敏感字段加密 + 共享 `net-policy` SSRF 边界 + CycloneDX SBOM 供应链清单（`scripts/generate-sbom.py`）。
- **全平台探测与 Homelab 观测**：
  - 支持 TCP / HTTP(S) / TLS 证书到期 / DNS / 三网回程 / AI 与流媒体解锁 / 链路路径探测（Path Probe）；Linux（`SOCK_DGRAM`）与 Windows（`IcmpSendEcho`/`Icmp6SendEcho2`，独立并发限流防池饿死）均支持**原生无特权 ICMP**。
  - 原生采集 Docker、PVE（LXC/QEMU）、ZFS、NVMe SMART、GPU（NVIDIA/DRM）与 UPS（NUT/apcupsd），支持 GitOps 声明式 YAML/JSON 导入导出、状态页、WebPush 与多通道告警。
- **原生只读 MCP（AI 运维直连）**：按需开启 `POST /mcp` 暴露 5 个只读工具（自动剥离节点 IP 与凭据），30 秒接入 Claude Code / Codex / OpenCode。

---

## 同类轻量探针横评

> 注：下表按默认部署形态与架构特性对比；RustProbe 资源数据来自本仓库线上 12 节点常态与 `scripts/fleet-roundtrip.sh` 自动化端到端实测，竞品仅列出公开架构与默认能力特征。

| 对比维度 | **RustProbe `v0.1.0`** | **哪吒监控 (Nezha)** | **Komari** | **Beszel** |
| :--- | :--- | :--- | :--- | :--- |
| **核心语言与形态** | Rust 静态单文件（Hub + Agent） | Go 单文件（Dashboard + Agent） | Go 单文件（Server + Agent） | Go（PocketBase + Agent） |
| **实测内存占用** | Hub `6.7–28 MiB` / Agent `4.5–10.6 MiB` | 轻量级（随连接/插件增长） | 轻量级 | 轻量级 |
| **外置数据库依赖** | 零依赖（内嵌 SQLite + Gorilla TSDB） | SQLite（默认） | SQLite / MySQL | PocketBase (SQLite) |
| **WebShell / 远程终端** | **架构级禁止（`0 RCE` 暴露面）** | 支持 WebSSH / 批量命令 | 支持终端 | 仅只读监控 |
| **离线签名自更新 & SBOM** | **Ed25519 强制验签 + 防降级 + CycloneDX SBOM** | GitHub Release 常规下载 | GitHub Release 常规下载 | GitHub Release 常规下载 |
| **第三方主题隔离** | **`null-origin` CSP 沙箱 + 19 套内置明暗皮肤** | 社区自定义主题 | 社区自定义主题 | 固定简洁界面 |
| **无特权原生 ICMP** | **Linux `SOCK_DGRAM` + Windows IPHelper 原生** | 依赖系统能力 / Ping | 依赖系统能力 / Ping | 侧重系统与容器指标 |
| **AI 原生只读 MCP** | **内置 `POST /mcp`（5 只读工具、自动脱敏）** | 需外部桥接 | 需外部桥接 | 需外部桥接 |
| **大规模节点前端性能** | **卡片 / 表格 / 紧凑三视图视口虚拟化（500+ 节点）** | 常规列表渲染 | 常规列表渲染 | 常规表格渲染 |

---

## 一分钟部署

```bash
curl -fsSL https://rustprobe.com/install.sh | sudo sh -s -- --site https://status.example.com
```

引导脚本自动下载官方安装包并校验离线 Ed25519 签名（Windows Agent 使用 `install.ps1` 事务安装器）。Docker Compose、Agent 全平台接入、反向代理与本地源码构建请见[安装指南](docs/guide/install.md)。

### 生产无损灰度升级与一键回滚

推荐在生产环境遵循「**留旧 → 演练 → 灰度 → 可秒回**」流程（详见 [docs/releases/v0.1.0.md](docs/releases/v0.1.0.md) 与 [docs/recovery.md](docs/recovery.md)）：

1. **停写并完整留底**：备份原数据目录、数据库与密钥副本（默认 `/opt/rustprobe/data/rustprobe.db` 与 `rustprobe.db.key`），固定旧版二进制与服务文件，**切勿直接覆盖旧目录**。
2. **隔离副本演练恢复**：在独立目录或隔离卷部署新版 Hub，仅导入备份副本，验证管理员登录、历史曲线、账期流量、通知策略与主题配置无误（演练期关闭真实外部通知）。
3. **单节点灰度验证**：先停 1 台测试节点的旧 Agent，切换至新版签名 Agent，确认实时上报、探测与告警正常后再逐台推进全量节点。
4. **一键无损回滚**：若验收不通过，停止新版服务，将反代切回旧服务并使用维护窗口留底的同时间点原始数据库与密钥恢复（勿将新版已升级结构的库直接交回旧版）。

---

## 官方文档与入口

所有详细配置、部署方式、安全说明与排障指南同步维护在 **[rustprobe.com](https://rustprobe.com)** 与本仓库 `docs/` 目录：

| 栏目 | 仓库文档 / 在线入口 |
| :--- | :--- |
| 快速安装 / Docker / 源码构建 | [docs/guide/install.md](docs/guide/install.md) · [rustprobe.com/docs/quick-start](https://rustprobe.com/docs/quick-start) |
| Agent 全平台接入与高级采集 | [docs/guide/nodes.md](docs/guide/nodes.md) · [docs/guide/probe-extra.md](docs/guide/probe-extra.md) |
| 网络探测、三网回程与 Path Probe | [docs/guide/network-probes.md](docs/guide/network-probes.md) · [docs/path-probe.md](docs/path-probe.md) |
| 零 WebShell 安全架构、告警与灾备恢复 | [docs/guide/notify-security-backup.md](docs/guide/notify-security-backup.md) · [docs/recovery.md](docs/recovery.md) |
| 19 套明暗双配色皮肤、SLA 与沙箱主题 | [docs/guide/themes-and-sla.md](docs/guide/themes-and-sla.md) · [rustprobe.com/themes](https://rustprobe.com/themes) |
| 原生只读 MCP 配置器（Claude Code / Codex） | [rustprobe.com/docs/mcp-ai-ops](https://rustprobe.com/docs/mcp-ai-ops) |
| 迁移说明与常见问题 FAQ | [docs/releases/v0.1.0.md](docs/releases/v0.1.0.md) · [docs/guide/faq.md](docs/guide/faq.md) |

## 致谢与协议

感谢 原上游作者 stqfdyr 及贡献者（见 [MIT 许可](LICENSE)）、[Beszel](https://github.com/henrygd/beszel)、[哪吒监控](https://github.com/nezhahq/nezha)、Komari 与 [ServerStatus-Rust](https://github.com/zdz/ServerStatus-Rust) 的灵感启发。

本项目采用 [MIT License](LICENSE) 开源。
