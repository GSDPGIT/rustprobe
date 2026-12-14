# 01. 安装、反向代理、升级与回滚

> 对应后台页面：`节点 (/admin/nodes)` · `更新 (/admin/update)`

---

## 1. 部署 Hub 服务端

> v0.1.0 是独立发行通道。5.x 用户请先按[迁移说明](../releases/v0.1.0.md)备份，在独立环境验证后切换；下列命令面向新装或同通道升级。

> 已使用 v0.1.0 首发包的用户也请先看迁移说明。重新签名后的版本使用新的程序名和数据目录，旧服务需手动停用和迁移，避免重复上报或误用空数据库。

### 方式 A：Linux `systemd` 签名一键安装（推荐）

准备 `systemd`、`curl`、`openssl`（OpenSSL 3）、`coreutils`、`util-linux`，保存官方发行公钥 `rustprobe-release.pem` 后执行（将 `VERSION` 替换为 [GitHub Releases](https://github.com/GSDPGIT/rustprobe/releases) 最新版本号）：

```bash
VERSION=v0.1.0
BASE="https://github.com/GSDPGIT/rustprobe/releases/download/$VERSION"
cat >rustprobe-release.pem <<'PEM'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U=
-----END PUBLIC KEY-----
PEM
curl -fSL --proto '=https' --proto-redir '=https' "$BASE/install-hub.sh" -o install-hub.sh &&
curl -fSL --proto '=https' --proto-redir '=https' "$BASE/install-hub.sh.sig" -o install-hub.sh.sig &&
openssl pkeyutl -verify -rawin -pubin -inkey rustprobe-release.pem -in install-hub.sh -sigfile install-hub.sh.sig &&
sudo sh ./install-hub.sh --version "$VERSION" --yes --site https://status.example.com
```

> **重要路径说明**：默认安装目录为 `/opt/rustprobe/`：
> - 主程序：`/opt/rustprobe/rustprobe-hub`
> - 数据库：`/opt/rustprobe/data/rustprobe.db`
> - 信封加密密钥：`/opt/rustprobe/data/rustprobe.db.key`（**务必与数据库一起妥善备份**）
> - 默认监听：`127.0.0.1:28080`

### 方式 B：Docker Compose 部署

```bash
ARCH=amd64  # ARM64 主机改为 arm64
IMAGE_ARCHIVE="rustprobe-container-linux-$ARCH.tar.gz"
for file in compose.yaml "$IMAGE_ARCHIVE"; do
  openssl pkeyutl -verify -rawin -pubin -inkey rustprobe-release.pem -in "$file" -sigfile "$file.sig" || exit 1
done
docker load -i "$IMAGE_ARCHIVE" &&
RUSTPROBE_SITE=https://status.example.com docker compose up --pull never -d --wait
docker compose logs hub   # 首次启动从日志查看初始管理员密码
```

---

## 2. 配置 HTTPS 反向代理（必须支持 WebSocket）

### Caddy（最简，自动签发 HTTPS 证书）

```caddyfile
status.example.com {
    reverse_proxy 127.0.0.1:28080
}
```

### Nginx

```nginx
server {
    listen 443 ssl http2;
    server_name status.example.com;

    location / {
        proxy_pass http://127.0.0.1:28080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 86400s;
    }
}
```

> **提示**：登录地址为 `https://你的域名/admin`。首次登录后建议立刻到 **后台 → 安全** 修改密码并绑定 TOTP 二步验证或 Passkey。

---

## 3. 接入被控节点（Agent）

1. 打开 **后台 → 节点 (`/admin/nodes`)**，点击右上角 **「新增节点」** 或 **「一键安装命令」**。
2. 选择平台（Linux / macOS / Windows），复制带临时注册令牌的安装命令。
3. 在目标服务器以 `root`（或 Windows 管理员 PowerShell）粘贴运行即可自动完成验签、安装系统服务并回连上线。

支持的架构与服务管理器：
- **Linux**：`x86_64` / `aarch64` / `armv7`，支持 `systemd`、`OpenRC`、`OpenWrt procd`
- **Windows**：`x86_64` / `aarch64`，原生 SCM 后台服务
- **macOS**：`x86_64` / `arm64`，原生 `launchd` 服务

---

## 4. Hub 升级与一键回滚

### 升级 Hub

验证目标版本的 `install-hub.sh` 签名后执行：

```bash
sudo sh ./install-hub.sh --version v0.1.0 --yes
```

安装器会自动复用已有端口与站点配置、创建检查点并等待健康检查通过。若启动失败会自动还原。

### 回滚到上一个检查点

```bash
sudo sh ./install-hub.sh --rollback --yes
```

> **注意**：`--rollback` 会同时把程序与 SQLite 数据库恢复到升级前的检查点时刻。

### 健康检查命令

```bash
systemctl status rustprobe-hub
curl -i http://127.0.0.1:28080/healthz   # 正常返回 HTTP 204
/opt/rustprobe/rustprobe-hub --version
```

---

[← 返回指南总览](./README.md) · [下一章：02. 节点管理与流量计费 →](./nodes.md)
