<h1 align="center">RustProbe</h1>

> **v0.1.0 新通道**：从 5.x 手动迁移，保留签名验证和防降级保护。切换前请阅读[备份、迁移与回退说明](docs/releases/v0.1.0.md)。

<p align="center">
  <strong>轻到无感，天生只读。</strong><br />
  Rust 静态单文件服务器探针 · 低内存无终端 · 原生只读 MCP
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
  <img alt="Security" src="https://img.shields.io/badge/WebShell-0_RCE_%7C_Ed25519-0f172a?style=flat-square" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-64748b?style=flat-square" />
</p>

<p align="center">
  <a href="https://demo.rustprobe.com">
    <img src="https://rustprobe.com/themes/s317.webp?v=591" alt="RustProbe Live Dashboard" width="100%" />
  </a>
</p>

---

## 核心特性

- **极轻单文件**：Hub `8.0 MiB`（12 节点在线实测 `6.73 MiB RAM`）、Agent `2.5 MiB`（`~4.5 MiB RAM`），内嵌 SQLite Gorilla 时序压缩，零外部数据库依赖。
- **天生只读安全**：架构级零 WebShell（`0 RCE`），第三方主题强制 `null-origin` CSP 浏览器沙箱隔离，全平台 49 个制品离线 Ed25519 签名 + ChaCha20 静态加密。
- **原生只读 MCP & 双色生态**：按需开启 `POST /mcp` 暴露 5 个只读工具（自动剥离节点 IP），30 秒接入 Claude Code / Codex；自带 8 套明暗双配色皮肤、三网回程、AI/流媒体解锁与 2x 分享海报。

## 一分钟部署

```bash
curl -fsSL https://rustprobe.com/install.sh | sudo sh -s -- --site https://status.example.com
```

引导脚本自动下载官方安装包并校验离线 Ed25519 签名。Docker Compose、Agent 接入、反向代理、升级回滚及本地源码构建均见官方文档。

## 官方文档与入口

所有详细配置、部署方式、安全说明与排障指南已统一维护在 **[rustprobe.com](https://rustprobe.com)**：

| 栏目 | 链接 |
| :--- | :--- |
| 快速安装 / Docker / 源码构建 | [rustprobe.com/docs/quick-start](https://rustprobe.com/docs/quick-start) |
| Agent 全平台接入（Linux / macOS / Win / BSD） | [rustprobe.com/docs/agent-install](https://rustprobe.com/docs/agent-install) |
| 零 WebShell 安全架构、离线签名与灾备恢复 | [rustprobe.com/docs/security-architecture](https://rustprobe.com/docs/security-architecture) |
| 原生只读 MCP 配置器（Claude Code / Codex） | [rustprobe.com/docs/mcp-ai-ops](https://rustprobe.com/docs/mcp-ai-ops) |
| 8 套明暗双配色皮肤与沙箱主题商店 | [rustprobe.com/themes](https://rustprobe.com/themes) |
| 哪吒 / Komari 实测对比与平滑迁移 | [rustprobe.com/compare](https://rustprobe.com/compare) · [迁移指南](https://rustprobe.com/docs/migration) |
| 告警 Webhook / 状态页 / 常见问题 FAQ | [告警与备份](https://rustprobe.com/docs/alerts-webhooks) · [FAQ](https://rustprobe.com/docs/faq) |

## 致谢与协议

感谢 [monitor-probe](https://github.com/monitor-probe/monitor)、[Beszel](https://github.com/henrygd/beszel)、[哪吒监控](https://github.com/nezhahq/nezha)、[Komari](https://github.com/komari-monitor/komari) 与 [ServerStatus-Rust](https://github.com/zdz/ServerStatus-Rust) 的灵感启发。

本项目采用 [MIT License](LICENSE) 开源。
