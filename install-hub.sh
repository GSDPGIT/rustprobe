#!/bin/sh
# RustProbe Hub transactional systemd installer (signed releases, rollback checkpoints).
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
trap 'exit 1' HUP INT TERM

REPO="${RUSTPROBE_REPO:-${LEE_PROBE_REPO:-GSDPGIT/rustprobe}}"
PINNED_PUBKEY="MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U="
SVC_NAME="rustprobe-hub"
UNIT_PATH="/etc/systemd/system/rustprobe-hub.service"
HUB_ROOT="/opt/rustprobe"
HUB_BIN="$HUB_ROOT/rustprobe-hub"
VER_RECORD="$HUB_ROOT/hub.release-version"
ROLLBACK_DIR="$HUB_ROOT/.hub-rollback"
DATA_DIR="$HUB_ROOT/data"
SVC_USER="rustprobe"

OPT_VERSION="" OPT_BUNDLE="" OPT_PORT="28080" OPT_PORT_SET=""
OPT_SITE="" OPT_SITE_SET="" OPT_YES="" OPT_PURGE="" OPT_ACTION=""

CH_NL='
'
CH_CR=$(printf '\r')
CH_TAB=$(printf '\t')

if [ -t 1 ] && [ -z "${NO_COLOR-}" ]; then
	C_BOLD="$(printf '\033[1m')" C_DIM="$(printf '\033[2m')" C_RST="$(printf '\033[0m')"
	C_GRN="$(printf '\033[32m')" C_RED="$(printf '\033[31m')" C_YLW="$(printf '\033[33m')"
else
	C_BOLD="" C_DIM="" C_RST="" C_GRN="" C_RED="" C_YLW=""
fi

hr() { printf '  %s────────────────────────────────────────────%s\n' "$C_DIM" "$C_RST"; }
show_banner() {
	[ ! -t 1 ] || printf '\033[H\033[2J'
	printf '\n  %sRustProbe Hub%s  %s·%s  安装器\n' "$C_BOLD" "$C_RST" "$C_DIM" "$C_RST"
	hr
	printf '\n'
}
log_ok() { printf '  %s✓%s  %s    %s%s%s\n' "$C_GRN" "$C_RST" "$1" "$C_DIM" "${2-}" "$C_RST"; }
log_kv() { printf '  %s%s%s    %s\n' "$C_DIM" "$1" "$C_RST" "$2"; }
log_warn() { printf '  %s!%s  %s\n' "$C_YLW" "$C_RST" "$1"; }
abort() { printf '  %s✗%s  %s\n' "$C_RED" "$C_RST" "$1" >&2; exit 1; }

prompt_val() {
	if [ ! -t 0 ]; then printf '%s' "$2"; return; fi
	printf '  %s?%s  %s %s[%s]%s ' "$C_YLW" "$C_RST" "$1" "$C_DIM" "$2" "$C_RST" >&2
	read -r ans || ans=""
	printf '%s' "${ans:-$2}"
}

ask_yes() {
	[ -z "$OPT_YES" ] || return 0
	[ -t 0 ] || abort "$1（非交互模式请加 --yes）"
	printf '  %s?%s  %s  %s[y/N]%s ' "$C_YLW" "$C_RST" "$1" "$C_DIM" "$C_RST"
	read -r ans || ans=""
	case "$ans" in y | Y | yes) return 0 ;; *) printf '  已取消\n'; return 1 ;; esac
}

wait_enter() {
	[ ! -t 0 ] || { printf '\n  %s回车返回菜单%s ' "$C_DIM" "$C_RST"; read -r _ || true; }
}

is_semver_tag() {
	printf '%s\n' "$1" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
}

semver_ge() {
	awk -v nxt="$1" -v cur="$2" 'BEGIN {
		split(substr(nxt, 2), a, "."); split(substr(cur, 2), b, ".");
		for (i = 1; i <= 3; i++) {
			if ((a[i] + 0) > (b[i] + 0)) exit 0;
			if ((a[i] + 0) < (b[i] + 0)) exit 1;
		}
		exit 0;
	}'
}

fetch_https() {
	curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 "$1" -o "$2"
}

acquire_hub_lock() {
	for dir in /opt "$HUB_ROOT"; do
		[ ! -L "$dir" ] || abort "安装目录不能是符号链接：$dir"
		[ -d "$dir" ] || install -d -m 0755 "$dir"
		[ "$(stat -c '%u' "$dir")" = 0 ] || abort "安装目录必须由 root 拥有：$dir"
		case "$(stat -c '%a' "$dir")" in
		*[2367]? | *[2367]) abort "安装目录不能允许组或其他用户写入：$dir" ;;
		esac
	done
	lock="$HUB_ROOT/.hub-install.lock"
	[ ! -L "$lock" ] && { [ ! -e "$lock" ] || [ -f "$lock" ]; } || abort "安装锁路径不安全"
	exec 9>"$lock"
	flock -n 9 || abort "另一个 Hub 安装、恢复或卸载正在运行"
}

verify_sig() {
	openssl pkeyutl -verify -rawin -pubin -inkey "$tx_stage/release.pem" -in "$1" -sigfile "$2" >/dev/null
}

verify_sha256() {
	want=$(awk -v f="$1" '$2 == f { print $1 }' "$tx_stage/sha256sums.txt")
	got=$(sha256sum "$tx_stage/$1" | cut -d' ' -f1)
	[ "$got" = "$want" ] || abort "发行清单哈希校验失败：$1"
}

validate_port() {
	case "$1" in "" | *[!0-9]*) abort "端口必须是 1-65535 的整数：$1" ;; esac
	[ "$1" -ge 1 ] && [ "$1" -le 65535 ] || abort "端口必须是 1-65535 的整数：$1"
}

validate_site() {
	case "$1" in
	*[[:space:][:cntrl:]]* | *" "* | *"$CH_TAB"* | *"$CH_NL"* | *"$CH_CR"* | \
	*\'* | *\"* | *\$* | *\`* | *\;* | *\&* | *\|* | *\(* | *\)* | *\<* | *\>* | *\%* | *\?* | *\#* | *\\*)
		abort "--site 不能包含空白、引号或控制字符：$1" ;;
	esac
	clean="${1%/}"
	[ -n "$clean" ] || return 0
	case "$clean" in https://*) ;; *) abort "--site 必须以 https:// 开头：$1" ;; esac
	hostport="${clean#https://}"
	case "$hostport" in
	*/*) abort "--site 不能包含路径，仅允许 https://域名[:端口]：$1" ;;
	*@*) abort "--site 不能包含用户名：$1" ;;
	"["*) abort "--site 必须是域名，不能是 IP：$1" ;;
	esac
	case "${hostport%%:*}" in
	"" | localhost | *.localhost) abort "--site 必须是有效域名：$1" ;;
	*[!0-9.]*) ;;
	*) abort "--site 必须是域名而非 IP：$1" ;;
	esac
}

read_unit_exec() {
	sed -n '/^ExecStart=/{:a;/\\$/{N;s/\\\n[[:space:]]*/ /;ba;};s/^ExecStart=//p;}' "$UNIT_PATH" 2>/dev/null | tail -n 1
}

read_unit_flag() {
	flag_name="$1"
	set -f
	# shellcheck disable=SC2046
	set -- $(read_unit_exec)
	set +f
	while [ $# -ge 2 ]; do
		if [ "$1" = "$flag_name" ]; then
			printf '%s' "$2"
			return 0
		fi
		shift
	done
}

read_prev_port() {
	listen_val=$(read_unit_flag --listen)
	case "$listen_val" in *:[0-9]*) printf '%s' "${listen_val##*:}" ;; esac
}

find_dropped_flags() {
	set -f
	# shellcheck disable=SC2046
	set -- $(read_unit_exec)
	set +f
	[ $# -gt 0 ] || return 0
	shift
	kept=""
	while [ $# -gt 0 ]; do
		if [ $# -ge 2 ] && { [ "$1" = --site ] ||
			{ [ "$1" = --listen ] && case "$2" in 127.0.0.1:*) true ;; *) false ;; esac; } ||
			{ [ "$1" = --db ] && [ "$2" = "$DATA_DIR/rustprobe.db" ]; }; }; then
			shift 2
		else
			kept="$kept $1"
			shift
		fi
	done
	printf '%s' "${kept# }"
}

copy_or_remove() {
	if [ -f "$1" ]; then rm -f "$2" && cp -p "$1" "$2"; else rm -f "$2"; fi
}

apply_snapshot() {
	snap="$1"
	for db_item in rustprobe.db rustprobe.db-wal rustprobe.db-shm rustprobe.db.key; do
		copy_or_remove "$snap/$db_item" "$DATA_DIR/$db_item" || return 1
	done
	copy_or_remove "$snap/rustprobe-hub" "$HUB_BIN" || return 1
	copy_or_remove "$snap/unit" "$UNIT_PATH" || return 1
	copy_or_remove "$snap/release-version" "$VER_RECORD" || return 1
	systemctl daemon-reload
}

wait_hub_ready() {
	chk_port="${1:-$OPT_PORT}"
	tries=0
	while [ "$tries" -lt 20 ]; do
		if systemctl is-active --quiet "$SVC_NAME"; then
			base_url="http://127.0.0.1:$chk_port"
			if [ -f "$VER_RECORD" ] || [ -n "${tx_has_healthz:-}" ]; then
				code=$(curl --noproxy '*' -sS --max-time 2 -o /dev/null -w '%{http_code}' "$base_url/healthz" 2>/dev/null) || code=""
				[ "$code" != 204 ] || return 0
			elif curl --noproxy '*' -fsS --max-time 2 "$base_url/api/me" >/dev/null 2>&1; then
				return 0
			fi
		fi
		tries=$((tries + 1))
		sleep 1
	done
	return 1
}

restore_from_snapshot() {
	if [ -f "$UNIT_PATH" ]; then systemctl stop "$SVC_NAME" || return 1; fi
	if [ -n "$tx_enabled" ]; then systemctl disable "$SVC_NAME" >/dev/null || return 1; fi
	apply_snapshot "$1" || return 1
	tx_has_healthz=""
	if [ -n "$tx_was_active" ]; then
		systemctl reset-failed "$SVC_NAME" 2>/dev/null || true
		systemctl start "$SVC_NAME" && wait_hub_ready "$tx_prev_port" || return 1
	fi
	log_warn "操作失败，已自动回滚原程序、服务定义与数据库"
}

on_tx_exit() {
	rc=$?
	trap - EXIT HUP INT TERM
	if [ -n "$tx_swapped" ]; then
		if ! restore_from_snapshot "$tx_stage/previous"; then
			log_warn "自动回滚失败，快照保留在 $tx_stage/previous"
			exit 1
		fi
	elif [ -n "$tx_stopped" ] && [ -n "$tx_was_active" ]; then
		systemctl start "$SVC_NAME" || { log_warn "原服务未能重启，快照在 $tx_stage/previous"; exit 1; }
	fi
	if [ -d "$tx_stage/older" ] && [ ! -e "$ROLLBACK_DIR" ]; then
		mv "$tx_stage/older" "$ROLLBACK_DIR" || exit 1
	fi
	rm -rf "$tx_stage"
	[ -z "$tx_unit_tmp" ] || rm -f "$tx_unit_tmp"
	exit "$rc"
}

begin_tx() {
	tx_stage=$(mktemp -d "$HUB_ROOT/.hub-install-XXXXXX")
	tx_unit_tmp="" tx_swapped="" tx_stopped="" tx_was_active="" tx_had_unit="" tx_enabled="" tx_has_healthz=""
	tx_prev_port=$(read_prev_port)
	trap 'on_tx_exit' EXIT
}

snapshot_current() {
	mkdir -m 0700 "$tx_stage/previous"
	for path in "$HUB_BIN" "$UNIT_PATH" "$VER_RECORD"; do
		[ ! -L "$path" ] || abort "安装文件不能是符号链接：$path"
		[ ! -e "$path" ] || [ -f "$path" ] || abort "安装文件不是普通文件：$path"
	done
	[ ! -f "$HUB_BIN" ] || cp -p "$HUB_BIN" "$tx_stage/previous/rustprobe-hub"
	if [ -f "$UNIT_PATH" ]; then
		tx_had_unit=1
		cp -p "$UNIT_PATH" "$tx_stage/previous/unit"
	fi
	[ ! -f "$VER_RECORD" ] || cp -p "$VER_RECORD" "$tx_stage/previous/release-version"
	if [ -n "$tx_had_unit" ]; then
		case "$(systemctl show -p ActiveState --value "$SVC_NAME")" in
		active | activating | reloading) tx_was_active=1 ;;
		esac
		tx_stopped=1
		systemctl stop "$SVC_NAME"
	fi
	for db_item in rustprobe.db rustprobe.db-wal rustprobe.db-shm rustprobe.db.key; do
		[ ! -L "$DATA_DIR/$db_item" ] || abort "数据库路径不能是符号链接：$DATA_DIR/$db_item"
		[ ! -e "$DATA_DIR/$db_item" ] || [ -f "$DATA_DIR/$db_item" ] || abort "数据库路径不是普通文件：$DATA_DIR/$db_item"
		[ ! -f "$DATA_DIR/$db_item" ] || cp -p "$DATA_DIR/$db_item" "$tx_stage/previous/$db_item"
	done
}

finish_tx() {
	if [ -f "$tx_stage/previous/rustprobe-hub" ] && [ -f "$tx_stage/previous/unit" ]; then
		trap '' HUP INT TERM
		[ ! -e "$ROLLBACK_DIR" ] || mv "$ROLLBACK_DIR" "$tx_stage/older"
		mv "$tx_stage/previous" "$ROLLBACK_DIR"
	fi
	tx_swapped="" tx_stopped=""
	trap - EXIT
	trap 'exit 1' HUP INT TERM
	rm -rf "$tx_stage"
	exec 9>&-
}

issue_emergency_pw() {
	command -v runuser >/dev/null 2>&1 || abort "需要 runuser（请安装 util-linux）"
	out=$(runuser -u "$SVC_USER" -- "$HUB_BIN" --db "$DATA_DIR/rustprobe.db" --reset-password) || return 1
	printf '%s\n' "$out" | sed -n 's/^Emergency password: //p'
}

do_install() {
	case "$(uname -m)" in
	x86_64 | amd64) arch=x86_64 ;;
	aarch64 | arm64) arch=aarch64 ;;
	*) abort "不支持的架构：$(uname -m)" ;;
	esac
	asset="rustprobe-hub-$arch-unknown-linux-musl"
	acquire_hub_lock
	log_ok "架构" "$arch"

	if [ -z "$OPT_PORT_SET" ]; then
		prev_p=$(read_prev_port)
		[ -z "$prev_p" ] || OPT_PORT="$prev_p"
	fi
	if [ -z "$OPT_SITE_SET" ]; then
		prev_s=$(read_unit_flag --site)
		[ -z "$prev_s" ] || OPT_SITE="$prev_s"
	fi
	validate_port "$OPT_PORT"
	if [ -n "$OPT_SITE" ]; then
		validate_site "$OPT_SITE"
		OPT_SITE="${OPT_SITE%/}"
	fi

	prev_db=$(read_unit_flag --db)
	[ -z "$prev_db" ] || [ "$prev_db" = "$DATA_DIR/rustprobe.db" ] ||
		abort "当前单元使用 $prev_db，与 $DATA_DIR/rustprobe.db 不一致，请先迁移数据库"
	extra=$(find_dropped_flags)
	[ -z "$extra" ] || log_warn "旧单元中的 $extra 不会保留，如需自定义请使用 systemctl edit $SVC_NAME"
	for dropin in "$UNIT_PATH.d"/*.conf; do
		if [ -f "$dropin" ] && grep -q '^ExecStart=' "$dropin"; then
			abort "$dropin 覆盖了 ExecStart，请先移除或迁移该覆盖配置"
		fi
	done

	if command -v ss >/dev/null 2>&1; then
		owner_pid=$(ss -ltnpH "sport = :$OPT_PORT" 2>/dev/null | sed -n 's/.*pid=\([0-9]*\).*/\1/p' | head -1)
		if [ -n "$owner_pid" ] && [ "$owner_pid" != "$(systemctl show -p MainPID --value "$SVC_NAME" 2>/dev/null)" ]; then
			abort "端口 $OPT_PORT 已被其它进程占用，请使用 --port 指定新端口"
		fi
	fi

	id -u "$SVC_USER" >/dev/null 2>&1 ||
		useradd --system --no-create-home --shell /usr/sbin/nologin "$SVC_USER" ||
		abort "无法创建系统用户 $SVC_USER"

	[ ! -L "$DATA_DIR" ] || abort "数据目录不能是符号链接：$DATA_DIR"
	install -d -m 0700 -o "$SVC_USER" "$DATA_DIR"
	is_fresh=""
	[ -f "$DATA_DIR/rustprobe.db" ] || is_fresh=1

	begin_tx
	printf '%s\n' '-----BEGIN PUBLIC KEY-----' "$PINNED_PUBKEY" '-----END PUBLIC KEY-----' >"$tx_stage/release.pem"

	req_tag="$OPT_VERSION"
	if [ -n "$OPT_BUNDLE" ]; then
		for item in "$asset" sha256sums.txt sha256sums.txt.sig release-version.txt; do
			[ -f "$OPT_BUNDLE/$item" ] || abort "发行目录缺少文件：$item"
			cp "$OPT_BUNDLE/$item" "$tx_stage/$item"
		done
	else
		if [ -z "$req_tag" ]; then
			redir=$(curl -fsSI --proto '=https' --max-time 30 -o /dev/null -w '%{redirect_url}' \
				"https://github.com/$REPO/releases/latest/download/$asset") || abort "无法解析最新发布版"
			req_tag=$(printf '%s\n' "$redir" | sed -n 's#.*/download/\([^/]*\)/.*#\1#p')
		fi
		is_semver_tag "$req_tag" || abort "发行标签格式无效：$req_tag"
		dl_base="https://github.com/$REPO/releases/download/$req_tag"
		for item in "$asset" sha256sums.txt sha256sums.txt.sig release-version.txt; do
			fetch_https "$dl_base/$item" "$tx_stage/$item" || abort "下载失败：$item"
		done
	fi

	verify_sig "$tx_stage/sha256sums.txt" "$tx_stage/sha256sums.txt.sig" || abort "发行清单签名无效"
	verify_sha256 "$asset"
	verify_sha256 release-version.txt
	signed_ver=$(cat "$tx_stage/release-version.txt")
	is_semver_tag "$signed_ver" || abort "已签名版本号格式无效"
	[ -z "$req_tag" ] || [ "$signed_ver" = "$req_tag" ] || abort "已签名版本与请求版本不一致"
	log_ok "版本" "$signed_ver"

	installed_ver=$(cat "$VER_RECORD" 2>/dev/null || true)
	if [ -n "$installed_ver" ] && ! semver_ge "$signed_ver" "$installed_ver"; then
		abort "拒绝从 $installed_ver 降级到 $signed_ver，请使用 --rollback"
	fi
	log_ok "校验" "签名、版本和 SHA-256 全部通过"

	exec_args="--listen 127.0.0.1:$OPT_PORT --db $DATA_DIR/rustprobe.db"
	[ -z "$OPT_SITE" ] || exec_args="$exec_args --site $OPT_SITE"
	tx_unit_tmp=$(mktemp "$UNIT_PATH.install-XXXXXX")
	cat >"$tx_unit_tmp" <<UNIT
[Unit]
Description=RustProbe Hub
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=$HUB_BIN $exec_args
Restart=on-failure
RestartSec=5
User=$SVC_USER
WorkingDirectory=$HUB_ROOT
ReadWritePaths=$DATA_DIR
NoNewPrivileges=yes
RestrictSUIDSGID=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
LockPersonality=yes
UMask=0077
LimitNOFILE=65536
MemoryMax=256M

[Install]
WantedBy=multi-user.target
UNIT
	chmod 0644 "$tx_unit_tmp"
	chmod 0755 "$tx_stage/$asset"

	snapshot_current
	tx_swapped=1
	mv -f "$tx_stage/$asset" "$HUB_BIN"
	mv -f "$tx_unit_tmp" "$UNIT_PATH"

	if [ -f "$DATA_DIR/rustprobe.db.key" ]; then
		chown "$SVC_USER" "$DATA_DIR/rustprobe.db.key"
		chmod 0600 "$DATA_DIR/rustprobe.db.key"
	fi
	init_pw=""
	if [ -n "$is_fresh" ]; then
		install -m 0600 -o "$SVC_USER" /dev/null "$DATA_DIR/rustprobe.db"
		init_pw=$(issue_emergency_pw)
		[ -n "$init_pw" ] || abort "无法初始化管理员密码"
	fi

	systemctl daemon-reload
	systemctl restart "$SVC_NAME"
	tx_has_healthz=1
	wait_hub_ready "$OPT_PORT" || abort "新版本启动超时，请检查 journalctl -u $SVC_NAME -n 50"
	tx_has_healthz=""
	if ! systemctl is-enabled --quiet "$SVC_NAME"; then
		tx_enabled=1
		systemctl enable "$SVC_NAME" >/dev/null
	fi
	mv -f "$tx_stage/release-version.txt" "$VER_RECORD"
	finish_tx
	rm -f "$HUB_BIN.old"
	log_ok "服务" "已启动并启用开机自启"

	title="升级完成"
	[ -z "$is_fresh" ] || title="安装完成"
	printf '\n  %s%s%s\n' "$C_BOLD" "$title" "$C_RST"
	hr
	printf '\n'
	log_kv "面板" "${OPT_SITE:-http://127.0.0.1:$OPT_PORT}/admin"
	if [ -n "$is_fresh" ]; then
		log_kv "密码" "$init_pw"
		log_kv "    " "${C_DIM}请妥善保存，登录后在「安全」页修改${C_RST}"
	fi
	log_kv "数据" "$DATA_DIR/rustprobe.db"
	log_kv "服务" "systemctl status $SVC_NAME"
	log_kv "日志" "journalctl -u $SVC_NAME -f"
	printf '\n  面板仅监听 127.0.0.1:%s，请通过反向代理启用 TLS 与 WebSocket 转发。\n' "$OPT_PORT"
}

do_rollback() {
	ask_yes "回滚到上一份检查点？当前数据库会被替换，当前版本将保留为新的回滚点" || return 0
	acquire_hub_lock
	[ -d "$ROLLBACK_DIR" ] && [ ! -L "$ROLLBACK_DIR" ] && [ -f "$ROLLBACK_DIR/rustprobe-hub" ] &&
		[ -f "$ROLLBACK_DIR/unit" ] && [ -f "$ROLLBACK_DIR/rustprobe.db" ] || abort "没有可用的回滚检查点"
	[ -d "$DATA_DIR" ] && [ ! -L "$DATA_DIR" ] || abort "数据目录异常：$DATA_DIR"
	[ -f "$HUB_BIN" ] && [ -f "$UNIT_PATH" ] || abort "未检测到当前 Hub 安装"
	begin_tx
	snapshot_current
	tx_swapped=1
	apply_snapshot "$ROLLBACK_DIR"
	rb_port=$(read_prev_port)
	validate_port "$rb_port"
	systemctl start "$SVC_NAME"
	wait_hub_ready "$rb_port" || abort "回滚版本未就绪，已恢复原状态"
	finish_tx
	log_ok "回滚完成" "服务已就绪，原版本保存在 $ROLLBACK_DIR"
}

do_reset_pw() {
	[ -f "$HUB_BIN" ] && [ -f "$DATA_DIR/rustprobe.db" ] || abort "本机尚未安装 RustProbe Hub"
	ask_yes "重置面板密码？所有已登录会话都将失效" || return 0
	pw=$(issue_emergency_pw)
	[ -n "$pw" ] || abort "重置失败，请先升级到最新版 Hub"
	log_kv "密码" "$pw"
}

do_uninstall() {
	if [ ! -f "$HUB_BIN" ] && [ ! -f "$UNIT_PATH" ]; then
		if [ -n "$OPT_PURGE" ] && [ -e "$DATA_DIR" ]; then
			ask_yes "服务已卸载，确认永久删除 $DATA_DIR 数据？" || return 0
			rm -rf "$DATA_DIR" "$ROLLBACK_DIR"
			rmdir "$HUB_ROOT" 2>/dev/null || true
			log_ok "数据" "已清理"
			return 0
		fi
		[ ! -e "$DATA_DIR" ] || abort "服务已卸载，数据保留在 $DATA_DIR（追加 --purge 可一并删除）"
		abort "本机未安装 RustProbe Hub"
	fi
	if [ -n "$OPT_PURGE" ]; then
		ask_yes "卸载 RustProbe Hub 并永久删除 $DATA_DIR 数据？" || return 0
	else
		ask_yes "卸载 RustProbe Hub？（保留 $DATA_DIR 数据）" || return 0
	fi
	if [ -f "$UNIT_PATH" ]; then
		systemctl stop "$SVC_NAME"
		! systemctl is-enabled --quiet "$SVC_NAME" || systemctl disable "$SVC_NAME"
	fi
	rm -f "$UNIT_PATH" "$HUB_BIN" "$HUB_BIN.old" "$VER_RECORD" "$UNIT_PATH".install-*
	systemctl daemon-reload
	log_ok "服务" "已移除"
	if [ -n "$OPT_PURGE" ]; then
		rm -rf "$DATA_DIR" "$ROLLBACK_DIR"
		rmdir "$HUB_ROOT" 2>/dev/null || true
		log_ok "数据" "已删除"
	else
		log_kv "数据" "保留在 $DATA_DIR"
	fi
}

interactive_menu() {
	while :; do
		show_banner
		printf '    1  安装 / 升级\n    2  卸载\n    3  状态\n    4  日志\n    5  重置密码\n    6  回滚检查点\n    q  退出\n\n  %s›%s ' "$C_BOLD" "$C_RST"
		read -r pick || exit 0
		printf '\n'
		case "$pick" in
		1)
			prev_p=$(read_prev_port)
			OPT_PORT=$(prompt_val "监听端口" "${prev_p:-$OPT_PORT}")
			validate_port "$OPT_PORT"
			OPT_PORT_SET=1
			printf '\n'
			do_install
			wait_enter ;;
		2) (acquire_hub_lock; do_uninstall); wait_enter ;;
		3) systemctl status "$SVC_NAME" --no-pager || true; wait_enter ;;
		4) journalctl -u "$SVC_NAME" -f --no-pager ;;
		5) (acquire_hub_lock; do_reset_pw); wait_enter ;;
		6) do_rollback; wait_enter ;;
		q | Q | exit | "") exit 0 ;;
		esac
	done
}

show_usage() {
	cat <<USAGE
RustProbe Hub 安装器

  sudo ./install-hub.sh                          交互菜单或默认安装
  sudo ./install-hub.sh --port 8443              指定监听端口
  sudo ./install-hub.sh --version vX.Y.Z --yes   安装指定签名版本
  sudo ./install-hub.sh --bundle DIR --yes       从本地签名目录安装
  sudo ./install-hub.sh --rollback --yes         回滚至上一版本检查点
  sudo ./install-hub.sh --uninstall / --purge    卸载（保留或清除数据）
  sudo ./install-hub.sh --reset-password         重置管理员密码
  --site <https://domain>  固定外部面板域名   --yes, -y  跳过确认
USAGE
}

while [ $# -gt 0 ]; do
	case "$1" in
	--port) [ $# -ge 2 ] || abort "--port 需要端口号"; OPT_PORT="$2"; OPT_PORT_SET=1; shift 2 ;;
	--site) [ $# -ge 2 ] || abort "--site 需要域名地址"; OPT_SITE="$2"; OPT_SITE_SET=1; shift 2 ;;
	--version) [ $# -ge 2 ] && is_semver_tag "$2" || abort "--version 需要 vX.Y.Z 格式"; OPT_VERSION="$2"; shift 2 ;;
	--bundle) [ $# -ge 2 ] && [ -d "$2" ] || abort "--bundle 需要有效目录"; OPT_BUNDLE="$2"; shift 2 ;;
	--rollback) OPT_ACTION=rollback; shift ;;
	--uninstall) OPT_ACTION=uninstall; shift ;;
	--purge) OPT_ACTION=uninstall; OPT_PURGE=1; shift ;;
	--reset-password) OPT_ACTION=reset; shift ;;
	--yes | -y) OPT_YES=1; shift ;;
	-h | --help) show_usage; exit 0 ;;
	*) abort "未知参数：$1（使用 --help 查看用法）" ;;
	esac
done

validate_port "$OPT_PORT"
if [ -n "$OPT_SITE" ]; then
	validate_site "$OPT_SITE"
	OPT_SITE="${OPT_SITE%/}"
fi
[ "$(id -u)" = 0 ] || abort "需要 root 权限：sudo sh $0"
for tool in curl sha256sum flock; do
	command -v "$tool" >/dev/null 2>&1 || abort "缺少必要工具：$tool"
done

require_systemd() {
	[ ! -d /run/systemd/system ] || return 0
	! command -v systemctl >/dev/null 2>&1 || log_warn "systemd 已安装但未运行"
	abort "此安装器仅支持运行中的 systemd 环境"
}

case "$OPT_ACTION" in
uninstall) require_systemd; show_banner; (acquire_hub_lock; do_uninstall) ;;
reset) show_banner; (acquire_hub_lock; do_reset_pw) ;;
rollback) require_systemd; show_banner; do_rollback ;;
*)
	require_systemd
	command -v openssl >/dev/null 2>&1 || abort "需要 OpenSSL 3+ 以验证发行签名"
	if [ -t 0 ] && [ -z "$OPT_YES$OPT_VERSION$OPT_BUNDLE" ]; then
		interactive_menu
	else
		show_banner
		do_install
	fi ;;
esac
