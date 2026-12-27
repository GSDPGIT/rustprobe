# 06. 告警通知、多用户 RBAC、轻运维与加密异地灾备

> 对应后台页面：`通知 (/admin/notify)` · `安全 (/admin/security)` · `数据 (/admin/data)` · `设置 (/admin/settings)`

---

## 1. 告警通知通道（`/admin/notify`）

支持多通道并行推送与静默时段控制：

- **支持通道**：Telegram Bot、自定义 Webhook（兼容飞书 / 钉钉 / 企业微信 / Bark / Server酱）、SMTP 邮件、浏览器 VAPID Web Push。
- **触发事件**：
  - 节点离线 / 恢复上线（支持设置连续宽限期避免抖动误报）
  - 关键链路 / 被动心跳超时下线（可单独设置 `连续失败 N 次后告警`，默认 3 次）
  - 节点月流量达到预警阈值 / 到期续费前提醒
  - 跨境阻断三态告警（疑似被墙 / 端口阻断 / 真宕机）
  - 陌生 IP 登录 `root`、内核 OOM Kill、TLS 证书临期、域名 RDAP 临期

> **小技巧**：配置完通道后务必点一次 **「发送测试通知」** 确认链路通畅。

### 告警日志与重试

首次启动此版 Hub 会把 SQLite 数据库升级到版本 27。升级前请备份数据库及其配套密钥。旧版 Hub 无法直接打开升级后的数据库，需要回退时请使用升级前的备份。

新日志会保存投递配置的校验值。重试只发往原通道，使用日志中的历史正文。接收地址、密钥、请求头、模板或通道分组变化时，服务会拒绝重投。仅更改通道显示名称、调整分组顺序不影响重试。通道还须处于启用状态且接收该事件。

旧日志仍可查看。由于缺少原接收方的校验记录，无法重试。超时也可能意味着对方已收到通知，请先核对再手动重投。

同一台 Hub 正在重试某条记录时，其他页面无法同时重试这条记录。离开页面不会撤回已交给 Hub 的投递请求。清空操作只删除本次加载的日志，包括未选中的筛选分类。确认期间新到的记录会保留。

独立客户端先读取 `GET /api/notify-logs`，保留响应中的 `revision` 和相应记录编号。调用 `POST /api/notify-logs/{id}/retry` 时，在查询参数中带上 `revision`。调用 `DELETE /api/notify-logs` 时还需提交用户确认范围内最早和最晚的编号 `oldest` 与 `through`。Hub 重启或恢复数据库后请刷新列表，重新确认操作。

---

## 2. 安全中心与多用户 RBAC 分权（`/admin/security`）

- **二步验证（TOTP）与 Passkey（WebAuthn）**：支持指纹 / FaceID / YubiKey 无密码登录后台。
- **多用户分权（RBAC）**：
  - `Admin`：全站完全控制权限。
  - `Operator`：可管理授权分组内的节点与探测任务，不可修改系统安全与备份配置。
  - `Viewer`：只读查看授权分组的内部面板与历史数据。
- **只读 / 自动化 API Key**：供外部脚本、CI 或第三方仪表盘调用，遵循最小权限原则。
- **Ed25519 签名轻运维**：管理员在本机用私钥签署运维指令（进程快照 / 白名单服务重启），Agent 验证公钥签名后才执行，杜绝主控被攻破导致全网被控的风险。详见 [README 本地签名器说明](../../README.md#使用本地签名器)。

---

## 3. GitOps 配置导入导出与加密异地灾备（`/admin/data`）

### GitOps YAML / JSON 声明式配置
支持将全部节点、分组、探测任务和设置导出为结构化 YAML/JSON，方便版本管理或一键迁移到新主控。

### 自动加密异地备份
- **支持目标**：S3 兼容存储、Cloudflare R2、WebDAV、Telegram 频道。
- **零锁表安全快照**：底层使用 SQLite `VACUUM INTO` 热快照，并用独立口令进行 `ChaCha20-Poly1305` 流式加密打包（自动包含数据库与 `.key` 信封密钥）。
- **验证与灾难恢复命令**：

```bash
export RUSTPROBE_BACKUP_PASSPHRASE='你的备份口令'

# 1. 校验备份归档完整性与 SHA-256
/opt/rustprobe/rustprobe-hub --verify-backup backup-2026-xx-xx.rpbk

# 2. 解密还原到新路径（同时自动还原配套 .key）
/opt/rustprobe/rustprobe-hub --unseal-backup backup-2026-xx-xx.rpbk --db /opt/rustprobe/data/rustprobe-restored.db
```

完整切换与演练步骤见 [异地备份和恢复手册](../recovery.md)。

---

[← 上一章：05. 主题外观与 SLA](./themes-and-sla.md) · [下一章：07. 常见问题 FAQ →](./faq.md)
