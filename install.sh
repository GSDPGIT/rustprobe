#!/bin/sh
# RustProbe Agent installer (systemd, OpenRC, OpenWrt procd, macOS launchd, FreeBSD rc.d).
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

available() { command -v "$1" >/dev/null 2>&1; }

# Both installers also run from stdin. Keep this renderer embedded; the
# installer smoke test compares the copies so their policies cannot drift.
emit_unit() {
	printf '[Unit]\nDescription=RustProbe %s\n' "$1"
	shift
	printf '%s=network-online.target\n' After Wants
	printf '\n[Service]\nType=simple\nRestartSec=5\nProtectSystem=strict\n'
	printf '%s=yes\n' NoNewPrivileges RestrictSUIDSGID PrivateTmp PrivateDevices \
		ProtectKernelTunables ProtectKernelModules ProtectControlGroups LockPersonality
	printf '%s\n' "$@"
	printf '\n[Install]\nWantedBy=multi-user.target\n'
}

REPO="${RUSTPROBE_REPO:-GSDPGIT/rustprobe}"
PINNED_PUBKEY="MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U="
INSTALL_ROOT="/opt/rustprobe"
AGENT_BIN="$INSTALL_ROOT/rustprobe-agent"
ENV_PATH="$INSTALL_ROOT/agent.env"
STATE_PATH="$INSTALL_ROOT/state"
VER_FILE="$INSTALL_ROOT/agent.release-version"
SYSTEMD_UNIT="/etc/systemd/system/rustprobe-agent.service"
INITD_SCRIPT="/etc/init.d/rustprobe-agent"
MAC_PLIST="/Library/LaunchDaemons/com.rustprobe.agent.plist"
BSD_SCRIPT="/usr/local/etc/rc.d/rustprobe_agent"
AGENT_LOG="/var/log/rustprobe-agent.log"

OPT_SERVER="" OPT_TOKEN="" OPT_REGISTER="" OPT_NAME=""
OPT_IFACE="" OPT_IFACE_SET="" OPT_INTERVAL=""
OPT_INSECURE="" OPT_INSECURE_SET="" OPT_ALLOW_PRIV="" OPT_NO_CBOR=""
OPT_PUBKEY="" OPT_PUBKEY_SET="" OPT_UNINSTALL="" OPT_UPGRADE=""
OPT_BINARY="" OPT_BUNDLE=""
BIN_OPENSSL="openssl" BIN_OPENSSL_SET=""
BIN_CURL="curl" BIN_CURL_SET=""

CH_NL='
'
CH_CR=$(printf '\r')
CH_TAB=$(printf '\t')

fail() {
	printf '%s\n' "$1" >&2
	exit "${2:-1}"
}

# Keep the two wire alphabets separate. Only the optional admin key may be empty.
validate_key() {
	case "$1:$2" in
	token: | token:*"$CH_NL"* | token:*"$CH_CR"* | token:*[!A-Za-z0-9._~+/=-]*)
		fail "invalid token: must be non-empty and use only [A-Za-z0-9._~+/-=]" 2 ;;
	pubkey:*"$CH_NL"* | pubkey:*"$CH_CR"* | pubkey:*[!A-Za-z0-9+/=_-]*)
		fail "--admin-pubkey must be 64-char hex or Base64URL Ed25519 public key" 2 ;;
	esac
}

validate_server() {
	case "$1" in
	"" | *[[:space:][:cntrl:]]* | *" "* | *"$CH_TAB"* | *"$CH_NL"* | *"$CH_CR"* | \
	*\'* | *\"* | *\$* | *\`* | *\;* | *\&* | *\|* | *\(* | *\)* | *\<* | *\>* )
		fail "invalid server URL: whitespace, quotes, and shell metacharacters are forbidden" 2 ;;
	esac
}

validate_exec_flag() {
	case "$2" in /*) ;; *) fail "$1 must be an absolute executable path" 2 ;; esac
	[ -f "$2" ] && [ -x "$2" ] || fail "$1 is not an executable file: $2" 2
}

# Snapshot the old settings under the install lock. Last assignment wins;
# values (including any trailing '=') are data, not shell syntax.
load_settings() {
	saved_server="" saved_token="" saved_interval="" saved_iface="" saved_key=""
	saved_private="" saved_insecure="" saved_cbor="" SAVED_PATH_CFG="" SAVED_ALLOWLIST=""
	[ -f "$ENV_PATH" ] || return 0
	while IFS= read -r setting || [ -n "$setting" ]; do
		value=${setting#*=}
		case "$setting" in
		RUSTPROBE_SERVER=*) saved_server=$value ;;
		RUSTPROBE_TOKEN=*) saved_token=$value ;;
		RUSTPROBE_INTERVAL=*) saved_interval=$value ;;
		RUSTPROBE_IFACE=*) saved_iface=$value ;;
		RUSTPROBE_ADMIN_PUBKEY=*) saved_key=$value ;;
		RUSTPROBE_ALLOW_PRIVATE_PING=*) saved_private=$value ;;
		RUSTPROBE_INSECURE=*) saved_insecure=$value ;;
		RUSTPROBE_CBOR=*) saved_cbor=$value ;;
		RUSTPROBE_PATH_CONFIG=*) SAVED_PATH_CFG=$value ;;
		RUSTPROBE_OPS_RESTART_ALLOWLIST=*) SAVED_ALLOWLIST=$value ;;
		esac
	done <"$ENV_PATH"
	unset setting value
}

check_no_ctrl() {
	case "$2" in
	"") ;;
	*[[:cntrl:]]* | *"$CH_NL"* | *"$CH_CR"* | *[[:space:]]* | *\'* | *\"* | *\`* | *\$* | *\;* | *\&* | *\|* | *\(* | *\)* | *\<* | *\>* | *\\* | *\** | *\?* | *\[* | *\]*)
		fail "invalid $1 in $ENV_PATH: unsafe characters not allowed" 2 ;;
	esac
}

escape_xml() {
	printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"
}

normalize_scheme() {
	printf '%s://%s' "$(printf '%s' "${1%%://*}" | tr '[:upper:]' '[:lower:]')" "${1#*://}"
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

assert_root_safe_path() {
	path_kind="$1"
	target="$2"
	[ ! -L "$target" ] || fail "path must not be a symbolic link: $target"
	[ -e "$target" ] || return 0
	if [ "$path_kind" = "dir" ]; then
		[ -d "$target" ] || fail "expected directory: $target"
	else
		[ -f "$target" ] || fail "expected regular file: $target"
	fi
	uid=$(stat -c '%u' "$target" 2>/dev/null || stat -f '%u' "$target")
	perm=$(stat -c '%a' "$target" 2>/dev/null || stat -f '%Lp' "$target")
	[ "$uid" = 0 ] || fail "path must be owned by root: $target"
	case "$perm" in
	*[2367]? | *[2367]) fail "path must not be group/world writable: $target" ;;
	esac
}

print_help() {
	cat <<'HELP'
Install:   install.sh --server URL (--token TOKEN | --register KEY) [options]
Upgrade:   install.sh --upgrade [options]
Uninstall: install.sh --uninstall

  --bundle DIR       Verify and install from a local signed release directory
  --binary FILE      Install an operator-trusted local agent binary
  --openssl FILE     Absolute path to OpenSSL 3+ binary for signature verification
  --curl FILE        Absolute path to curl binary for downloads/registration
  --interval N       Reporting interval in seconds (1-3600)
  --iface LIST       Comma-separated interface allow/exclude list
  --name NAME        Node name when registering via --register
  --secure           Clear any previously saved insecure HTTP transport flag
  --admin-pubkey ''  Clear optional local remote-operations Ed25519 trust pin
HELP
}

while [ "$#" -ne 0 ]; do
	option=$1
	shift
	case "$option" in
	--insecure) OPT_INSECURE=1; OPT_INSECURE_SET=1; continue ;;
	--secure) OPT_INSECURE=""; OPT_INSECURE_SET=1; continue ;;
	--allow-private-ping) OPT_ALLOW_PRIV=1; continue ;;
	--no-cbor) OPT_NO_CBOR=1; continue ;;
	--uninstall) OPT_UNINSTALL=1; continue ;;
	--upgrade) OPT_UPGRADE=1; continue ;;
	-h | --help) print_help; exit 0 ;;
	esac
	value=${1-}
	case "$option" in
	--server) OPT_SERVER="$value" ;;
	--token) OPT_TOKEN="$value" ;;
	--register) OPT_REGISTER="$value" ;;
	--name) OPT_NAME="$value" ;;
	--iface) OPT_IFACE="$value"; OPT_IFACE_SET=1 ;;
	--interval) OPT_INTERVAL="$value" ;;
	--binary) OPT_BINARY="$value" ;;
	--bundle) OPT_BUNDLE="$value" ;;
	--openssl) BIN_OPENSSL="$value"; BIN_OPENSSL_SET=1 ;;
	--curl) BIN_CURL="$value"; BIN_CURL_SET=1 ;;
	--admin-pubkey) OPT_PUBKEY="$value"; OPT_PUBKEY_SET=1 ;;
	*) fail "unknown option: $option" 2 ;;
	esac
	[ "$#" -ne 0 ] || fail "$option requires a value" 2
	if [ "$option" = --token ]; then validate_key token "$OPT_TOKEN"; fi
	shift
done

[ -z "$BIN_OPENSSL_SET" ] || validate_exec_flag --openssl "$BIN_OPENSSL"
[ -z "$BIN_CURL_SET" ] || validate_exec_flag --curl "$BIN_CURL"
[ "$(id -u)" = 0 ] || fail "run as root"

assert_root_safe_path dir "${INSTALL_ROOT%/*}"
assert_root_safe_path dir "$INSTALL_ROOT"
mkdir -p "$INSTALL_ROOT"

STAGE_DIR="" NEW_SVC_FILE="" USED_MKDIR_LOCK=""
LOCK_DIR="$INSTALL_ROOT/.agent-install.lock"
if available flock; then
	LOCK_FD="$LOCK_DIR.fd"
	[ ! -L "$LOCK_FD" ] && { [ ! -e "$LOCK_FD" ] || [ -f "$LOCK_FD" ]; } || fail "unsafe lock file"
	exec 9>"$LOCK_FD"
	flock -n 9 || fail "another agent installation is in progress"
	[ ! -e "$LOCK_DIR" ] || fail "stale installer lock present at $LOCK_DIR"
else
	mkdir "$LOCK_DIR" 2>/dev/null || fail "another agent installation is in progress ($LOCK_DIR)"
	USED_MKDIR_LOCK=1
fi

release_lock() {
	[ -z "$USED_MKDIR_LOCK" ] || rmdir "$LOCK_DIR"
}

on_install_exit() {
	exit_rc=$?
	trap - EXIT HUP INT TERM
	if [ -n "$TX_SWAPPED" ] && ! rollback_agent; then
		release_lock
		fail "automatic rollback failed; backup kept in $STAGE_DIR/prev"
	fi
	[ -z "$NEW_SVC_FILE" ] || rm -f "$NEW_SVC_FILE"
	[ -z "$STAGE_DIR" ] || rm -rf "$STAGE_DIR"
	release_lock
	exit "$exit_rc"
}

PREV_RUNNING="" TX_SWAPPED=""
trap 'on_install_exit' EXIT
trap 'exit 1' HUP INT TERM

for existing in "$AGENT_BIN" "$ENV_PATH" "$VER_FILE"; do
	assert_root_safe_path file "$existing"
done

if [ -n "$OPT_UNINSTALL" ]; then
	if [ -f "$MAC_PLIST" ]; then
		launchctl bootout system "$MAC_PLIST" 2>/dev/null || launchctl unload "$MAC_PLIST" 2>/dev/null || true
	fi
	if [ -x "$BSD_SCRIPT" ]; then
		service rustprobe_agent stop 2>/dev/null || "$BSD_SCRIPT" onestop 2>/dev/null || true
		sysrc -x rustprobe_agent_enable >/dev/null 2>&1 || true
	fi
	if [ -f /etc/rc.common ] && [ -x "$INITD_SCRIPT" ]; then
		"$INITD_SCRIPT" stop 2>/dev/null || true
		"$INITD_SCRIPT" disable 2>/dev/null || true
	fi
	rc-service rustprobe-agent stop 2>/dev/null || true
	rc-update del rustprobe-agent default >/dev/null 2>&1 || true
	systemctl disable --now rustprobe-agent 2>/dev/null || true
	rm -f "$SYSTEMD_UNIT" "$INITD_SCRIPT" "$MAC_PLIST" "$BSD_SCRIPT" \
		"$AGENT_LOG" "$AGENT_LOG.1" /var/run/rustprobe_agent.pid \
		"$AGENT_BIN" "$AGENT_BIN.old" "$ENV_PATH" "$VER_FILE" \
		"$SYSTEMD_UNIT".install-* "$INITD_SCRIPT".install-* "$MAC_PLIST".install-* "$BSD_SCRIPT".install-*
	systemctl daemon-reload 2>/dev/null || true
	echo "rustprobe-agent uninstalled"
	exit 0
fi

load_settings
if [ -n "$OPT_UPGRADE" ]; then
	[ -z "$OPT_TOKEN$OPT_REGISTER" ] || fail "--upgrade reuses existing credentials; omit --token and --register" 2
	OPT_TOKEN=$saved_token
	[ -n "$OPT_SERVER" ] || OPT_SERVER=$saved_server
	if [ -z "$OPT_TOKEN" ] || [ -z "$OPT_SERVER" ]; then
		fail "no existing agent configuration in $ENV_PATH; run a fresh install instead" 2
	fi
fi

if [ -z "$OPT_SERVER" ] || { [ -z "$OPT_TOKEN" ] && [ -z "$OPT_REGISTER" ]; }; then
	print_help >&2
	exit 2
fi

validate_server "$OPT_SERVER"
[ -z "$OPT_TOKEN" ] || validate_key token "$OPT_TOKEN"
if [ -n "$OPT_REGISTER" ]; then
	case "$OPT_REGISTER" in
	*[[:space:][:cntrl:]]* | *" "* | *"$CH_TAB"* | *"$CH_NL"* | *"$CH_CR"* | *\'* | *\"*)
		fail "invalid register key: whitespace, quotes, and control characters are forbidden" 2 ;;
	esac
fi

[ -z "$OPT_BINARY" ] || [ -f "$OPT_BINARY" ] || fail "--binary file not found: $OPT_BINARY" 2
[ -z "$OPT_BUNDLE" ] || [ -d "$OPT_BUNDLE" ] || fail "--bundle directory not found: $OPT_BUNDLE" 2
[ -z "$OPT_BINARY" ] || [ -z "$OPT_BUNDLE" ] || fail "specify either --bundle or --binary, not both" 2
[ -z "$OPT_NAME" ] || [ -z "$OPT_TOKEN" ] || fail "--name is only valid with --register" 2

if [ -z "$OPT_INTERVAL" ]; then
	OPT_INTERVAL=$saved_interval
	if [ -z "$OPT_INTERVAL" ]; then
		# All supported unit formats use the same numeric --interval argument.
		OPT_INTERVAL=$(cat "$SYSTEMD_UNIT" "$INITD_SCRIPT" "$BSD_SCRIPT" 2>/dev/null |\
			sed -n 's/.*--interval \([0-9][0-9]*\).*/\1/p' | tail -n 1 || true)
	fi
	if [ -n "$OPT_INTERVAL" ]; then
		echo "keeping --interval $OPT_INTERVAL from previous install"
	else
		OPT_INTERVAL=1
	fi
fi
case "$OPT_INTERVAL" in "" | *[!0-9]*) fail "interval must be an integer 1..3600" 2 ;; esac
[ "$OPT_INTERVAL" -ge 1 ] && [ "$OPT_INTERVAL" -le 3600 ] || fail "interval must be 1..3600" 2

[ -n "$OPT_IFACE_SET" ] || OPT_IFACE=$saved_iface
case ",$OPT_IFACE," in
*[!A-Za-z0-9._,-]* | *,-,* | *,--*)
	fail "--iface expects comma-separated full interface names (optional leading -): $OPT_IFACE" 2 ;;
esac
if [ -z "$OPT_IFACE_SET" ] && [ -n "$OPT_IFACE" ]; then
	echo "keeping --iface $OPT_IFACE from previous install"
fi

if [ -z "$OPT_ALLOW_PRIV" ] && [ "$saved_private" = "1" ]; then
	OPT_ALLOW_PRIV=1
	echo "keeping --allow-private-ping from previous install"
fi

if [ -z "$OPT_NO_CBOR" ]; then
	case "$saved_cbor" in
	0 | false | FALSE | no | NO | off | OFF)
		OPT_NO_CBOR=1
		echo "keeping --no-cbor from previous install" ;;
	esac
fi

[ -n "$OPT_PUBKEY_SET" ] || OPT_PUBKEY=$saved_key
validate_key pubkey "$OPT_PUBKEY"
if [ -z "$OPT_PUBKEY_SET" ] && [ -n "$OPT_PUBKEY" ]; then
	echo "keeping --admin-pubkey from previous install"
fi

if [ -z "$OPT_INSECURE_SET" ] && [ -n "$OPT_UPGRADE" ] && [ "$saved_insecure" = "1" ]; then
	OPT_INSECURE=1
fi

if [ -n "$SAVED_ALLOWLIST" ]; then
	SAVED_ALLOWLIST=$(printf '%s' "$SAVED_ALLOWLIST" | sed 's/[[:space:]]*,[[:space:]]*/,/g; s/^[[:space:]]*//; s/[[:space:]]*$//')
	case "$SAVED_ALLOWLIST" in
	*[!A-Za-z0-9._:@,-]*)
		fail "invalid RUSTPROBE_OPS_RESTART_ALLOWLIST in $ENV_PATH: unsafe characters not allowed" 2 ;;
	esac
fi
check_no_ctrl RUSTPROBE_PATH_CONFIG "$SAVED_PATH_CFG"

SCHEME="https"
[ -z "$OPT_INSECURE" ] || SCHEME="http"
case "$OPT_SERVER" in
*://*) OPT_SERVER=$(normalize_scheme "$OPT_SERVER") ;;
*) OPT_SERVER="$SCHEME://$OPT_SERVER" ;;
esac
validate_server "$OPT_SERVER"

TARGET_HOST="${OPT_SERVER#*://}"
TARGET_HOST="${TARGET_HOST%%/*}"
case "$TARGET_HOST" in *@*) fail "server URL must not contain '@'" 2 ;; esac
case "$TARGET_HOST" in
"["*) TARGET_HOST="${TARGET_HOST#\[}"; TARGET_HOST="${TARGET_HOST%%]*}" ;;
*) TARGET_HOST="${TARGET_HOST%%:*}" ;;
esac
IS_LOOPBACK=""
case "$TARGET_HOST" in
localhost | ::1) IS_LOOPBACK=1 ;;
*[!0-9.]* | *.*.*.*.*) ;;
127.[0-9]*.[0-9]*.[0-9]*) IS_LOOPBACK=1 ;;
esac
case "$OPT_SERVER" in
https://*) PROTO_SPEC='=https' ;;
http://*)
	PROTO_SPEC='=http,https'
	if [ -z "$IS_LOOPBACK" ]; then
		[ -n "$OPT_INSECURE" ] || fail "refusing plain http:// to a remote hub; pass --insecure or use https://" 2
		echo "warning: --insecure over plaintext HTTP to $OPT_SERVER" >&2
	fi
	;;
*) fail "server URL must use https:// or http://: $OPT_SERVER" 2 ;;
esac

KERNEL_OS=$(uname -s)
case "$KERNEL_OS" in
Darwin) INIT_SYS=launchd ;;
FreeBSD) INIT_SYS=freebsd_rc ;;
Linux)
	if [ -d /run/systemd/system ]; then INIT_SYS=systemd
	elif [ -e /run/openrc/softlevel ] && available rc-update; then INIT_SYS=openrc
	elif [ -f /etc/rc.common ] && [ -x /sbin/procd ]; then INIT_SYS=procd
	else fail "requires running systemd, OpenRC, or OpenWrt procd"
	fi ;;
*) fail "unsupported operating system: $KERNEL_OS" ;;
esac

ensure_service_user() {
	if [ "$KERNEL_OS" = "FreeBSD" ] && available pw; then
		pw useradd rustprobe-agent -d /nonexistent -s /usr/sbin/nologin -c "RustProbe Agent"
	elif available useradd; then
		useradd --system --no-create-home --shell /usr/sbin/nologin rustprobe-agent
	elif available adduser; then
		adduser -S -D -H -s /sbin/nologin rustprobe-agent
	else
		return 1
	fi
}

HAS_SVC_USER=""
if [ "$INIT_SYS" != launchd ]; then
	if id -u rustprobe-agent >/dev/null 2>&1 || ensure_service_user; then
		HAS_SVC_USER=1
	elif [ "$INIT_SYS" != procd ] && [ "$INIT_SYS" != freebsd_rc ]; then
		fail "cannot create system user rustprobe-agent"
	fi
fi

CPU_ARCH=$(uname -m)
case "$CPU_ARCH" in
amd64) CPU_ARCH=x86_64 ;;
arm64) CPU_ARCH=aarch64 ;;
x86_64 | aarch64) ;;
armv7l | armv7) [ "$KERNEL_OS" = Linux ] || exit 2; CPU_ARCH=armv7 ;;
*) fail "unsupported architecture: $CPU_ARCH" ;;
esac

case "$KERNEL_OS" in
Darwin)
	RELAY_URL="${OPT_SERVER%/}/agent/darwin-$CPU_ARCH"
	ASSET_NAME="rustprobe-agent-$CPU_ARCH-apple-darwin" ;;
FreeBSD)
	[ -n "$OPT_BINARY" ] || fail "FreeBSD requires a local binary passed via --binary FILE" 2
	RELAY_URL="" ASSET_NAME="" ;;
*)
	RELAY_URL="${OPT_SERVER%/}/agent/$CPU_ARCH"
	case "$CPU_ARCH" in
	armv7) ASSET_NAME="rustprobe-agent-armv7-unknown-linux-musleabihf" ;;
	*) ASSET_NAME="rustprobe-agent-$CPU_ARCH-unknown-linux-musl" ;;
	esac ;;
esac
RELEASE_FALLBACK="https://github.com/$REPO/releases/latest/download/${ASSET_NAME}"

STAGE_DIR=$(mktemp -d "$INSTALL_ROOT/.install-XXXXXX")
STAGED_BIN="$STAGE_DIR/rustprobe-agent"

# Record HTTP and transport outcomes independently: a non-empty partial
# transfer must never be retried as an empty connection interruption.
fetch_agent() {
	dl_rc=0
	dl_meta=$("$BIN_CURL" -sSL --proto-redir '=https' --max-time 300 \
		-w '%{http_code} %{size_download}' -o "$STAGED_BIN" "$@") || dl_rc=$?
	dl_code=${dl_meta% *}
	dl_bytes=${dl_meta#* }
}

retry_relay() {
	case "$dl_rc:$dl_code:$dl_bytes" in
	0:503:*) dl_note="hub relay busy" ;;
	16:*:0 | 18:*:0 | 35:*:0 | 52:*:0 | 55:*:0 | 56:*:0 | 92:*:0) dl_note="connection interrupted" ;;
	*) return 1 ;;
	esac
}

decode_sig_header() {
	raw_val=$(awk -v k="$1:" 'tolower($1) == k { print $2 }' "$STAGE_DIR/download.headers" | tail -n 1 | tr -d '\r')
	[ -n "$raw_val" ] || fail "hub response missing $1 header; upgrade hub first"
	printf '%s' "$raw_val" | "$BIN_OPENSSL" base64 -d -A >"$2"
}

# The same three proofs accompany the binary on every signed channel.
stage_proof() {
	case "$proof_source" in
	bundle) cp "$OPT_BUNDLE/$ASSET_NAME.$1" "$STAGE_DIR/$2" || fail "missing bundle asset: $ASSET_NAME.$1" ;;
	relay) decode_sig_header "$3" "$STAGE_DIR/$2" ;;
	github)
		"$BIN_CURL" -fsSL --proto '=https' --proto-redir '=https' --max-time 30 \
			"$RELEASE_FALLBACK.$1" -o "$STAGE_DIR/$2" || exit 1 ;;
	esac
}

verify_signed_agent() {
	for pair in "rustprobe-agent binary.sig" "agent.release agent.release.sig"; do
		"$BIN_OPENSSL" pkeyutl -verify -rawin -pubin -inkey "$STAGE_DIR/release.pem" \
			-in "$STAGE_DIR/${pair% *}" -sigfile "$STAGE_DIR/${pair#* }" >/dev/null ||
			fail "agent release signature verification failed"
	done
	rel_ver=$(sed -n '1p' "$STAGE_DIR/agent.release")
	printf '%s\n' "$rel_ver" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "malformed release version"
	got_sha=$("$BIN_OPENSSL" dgst -sha256 "$STAGED_BIN" | awk '{ print $NF }')
	[ "$(sed -n '2p' "$STAGE_DIR/agent.release")" = "$got_sha  $ASSET_NAME" ] ||
		fail "signed manifest does not match downloaded binary"
	prev_ver=$(cat "$VER_FILE" 2>/dev/null || true)
	if [ -n "$prev_ver" ] && ! semver_ge "$rel_ver" "$prev_ver"; then
		fail "refusing downgrade from $prev_ver to $rel_ver"
	fi
	install -m 0644 /dev/null "$STAGE_DIR/version"
	printf '%s\n' "$rel_ver" >"$STAGE_DIR/version"
}

if [ -n "$OPT_BINARY" ]; then
	echo "installing local binary $OPT_BINARY"
	cp "$OPT_BINARY" "$STAGED_BIN"
else
	if [ -z "$OPT_BUNDLE" ]; then
		available "$BIN_CURL" || fail "curl is required to download the agent"
	fi
	available "$BIN_OPENSSL" || fail "OpenSSL 3+ is required to verify release signatures"
	case "$("$BIN_OPENSSL" version 2>/dev/null || true)" in
	"OpenSSL "[3-9].* | "OpenSSL "[1-9][0-9].*) ;;
	*) fail "OpenSSL 3+ is required; pass --openssl /path/to/openssl" ;;
	esac
	printf '%s\n' '-----BEGIN PUBLIC KEY-----' "$PINNED_PUBKEY" '-----END PUBLIC KEY-----' >"$STAGE_DIR/release.pem"

	if [ -n "$OPT_BUNDLE" ]; then
		proof_source=bundle
		cp "$OPT_BUNDLE/$ASSET_NAME" "$STAGED_BIN" || fail "missing bundle asset: $ASSET_NAME"
	else
		echo "downloading rustprobe-agent ($KERNEL_OS/$CPU_ARCH)"
		proof_source=relay
		retries=5
		delay=5
		while fetch_agent --proto "$PROTO_SPEC" -D "$STAGE_DIR/download.headers" "$RELAY_URL" &&
			[ "$retries" -gt 0 ] && retry_relay; do
			retries=$((retries - 1))
			echo "$dl_note; retrying in ${delay}s"
			sleep "$delay"
		done
		if [ "$dl_code" = "404" ]; then
			echo "hub lacks $KERNEL_OS binary; fetching $ASSET_NAME from GitHub releases"
			proof_source=github
			fetch_agent --proto '=https' "$RELEASE_FALLBACK"
		fi
		[ "$dl_rc" = 0 ] || fail "download failed (curl exit $dl_rc); try uploading $ASSET_NAME and passing --binary"
		[ "$dl_code" = 200 ] || fail "download failed (HTTP $dl_code): $(head -n 1 "$STAGED_BIN" | cut -c1-200)"
	fi
	stage_proof sig binary.sig x-rustprobe-signature
	stage_proof release agent.release x-rustprobe-release
	stage_proof release.sig agent.release.sig x-rustprobe-release-signature
	verify_signed_agent
fi

if [ "$KERNEL_OS" = "Darwin" ]; then
	mach_magic=$(od -An -tx1 -N4 "$STAGED_BIN" 2>/dev/null | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]')
	mach_cpu=$(od -An -tx1 -j4 -N4 "$STAGED_BIN" 2>/dev/null | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]')
	case "$CPU_ARCH:$mach_magic:$mach_cpu" in
	x86_64:cffaedfe:07000001 | aarch64:cffaedfe:0c000001) ;;
	*) fail "${OPT_BINARY:-downloaded file} is not a valid macOS Mach-O for $CPU_ARCH" ;;
	esac
else
	[ "$(head -c 4 "$STAGED_BIN")" = "$(printf '\177ELF')" ] || fail "${OPT_BINARY:-downloaded file} is not an ELF binary"
	elf_mach=""
	if available od; then
		elf_mach=$(od -An -tx1 -j18 -N2 "$STAGED_BIN" | tr -d '[:space:]')
	elif available hexdump; then
		elf_mach=$(hexdump -v -s 18 -n 2 -e '2/1 "%02x"' "$STAGED_BIN")
	fi
	if [ -n "$elf_mach" ]; then
		case "$CPU_ARCH:$elf_mach" in
		x86_64:3e00 | aarch64:b700 | armv7:2800) ;;
		*) fail "${OPT_BINARY:-downloaded file} architecture mismatch for $CPU_ARCH" ;;
		esac
	fi
fi
chmod 0755 "$STAGED_BIN"

if [ -z "$OPT_TOKEN" ]; then
	available "$BIN_CURL" || fail "curl is required for registration"
	PREV_TOKEN=""
	if [ -n "$saved_server" ] && [ "$(normalize_scheme "${saved_server%/}")" = "${OPT_SERVER%/}" ]; then
		case "$saved_token" in
		"" | *"$CH_NL"* | *"$CH_CR"* | *[!A-Za-z0-9._~+/=-]*) ;;
		*) PREV_TOKEN="$saved_token" ;;
		esac
	fi
	echo "registering ${OPT_NAME:-this host} with hub"
	REG_RESP=$(printf '%s' "$OPT_NAME" | "$BIN_CURL" -sS --max-time 30 -w '\n%{http_code}' \
		-H "Authorization: Bearer $OPT_REGISTER" -H "X-Node-Token: $PREV_TOKEN" \
		--data-binary @- "${OPT_SERVER%/}/api/agent/register") || exit 1
	REG_CODE=$(printf '%s\n' "$REG_RESP" | tail -n 1)
	OPT_TOKEN=$(printf '%s\n' "$REG_RESP" | sed '$d')
	[ "$REG_CODE" = 200 ] || fail "registration failed (HTTP $REG_CODE): $(printf '%s\n' "$OPT_TOKEN" | head -n 1 | cut -c1-200)"
	validate_key token "$OPT_TOKEN"
	if [ "$OPT_TOKEN" = "$PREV_TOKEN" ]; then
		echo "host already registered; preserving existing token"
	elif [ -n "$PREV_TOKEN" ]; then
		echo "previous token rejected; registered as a new node"
	fi
fi

install -m 0600 /dev/null "$STAGE_DIR/agent.env"
{
	printf 'RUSTPROBE_SERVER=%s\nRUSTPROBE_TOKEN=%s\nRUSTPROBE_INTERVAL=%s\nRUSTPROBE_OPS_STATE_DIR=%s\n' \
		"$OPT_SERVER" "$OPT_TOKEN" "$OPT_INTERVAL" "$STATE_PATH"
	[ -z "$OPT_IFACE" ] || printf 'RUSTPROBE_IFACE=%s\n' "$OPT_IFACE"
	[ -z "$OPT_INSECURE" ] || printf 'RUSTPROBE_INSECURE=1\n'
	[ -z "$OPT_ALLOW_PRIV" ] || printf 'RUSTPROBE_ALLOW_PRIVATE_PING=1\n'
	[ -z "$OPT_NO_CBOR" ] || printf 'RUSTPROBE_CBOR=0\n'
	[ -z "$OPT_PUBKEY" ] || printf 'RUSTPROBE_ADMIN_PUBKEY=%s\n' "$OPT_PUBKEY"
	[ -z "$SAVED_ALLOWLIST" ] || printf 'RUSTPROBE_OPS_RESTART_ALLOWLIST=%s\n' "$SAVED_ALLOWLIST"
	[ -z "$SAVED_PATH_CFG" ] || printf 'RUSTPROBE_PATH_CONFIG=%s\n' "$SAVED_PATH_CFG"
} >"$STAGE_DIR/agent.env"

AGENT_FLAGS="--interval $OPT_INTERVAL${OPT_INSECURE:+ --insecure}${OPT_ALLOW_PRIV:+ --allow-private-ping}"

emit_env_loader_snippet() {
	cat <<SNIPPET
	if [ -f "$ENV_PATH" ]; then
		while IFS= read -r setting; do
			[ -z "\$setting" ] || $1 "\$setting"
		done <<SETTINGS
\$(awk -F= '
	/^RUSTPROBE_(SERVER|TOKEN|IFACE|ALLOW_PRIVATE_PING|ADMIN_PUBKEY|CBOR|OPS_STATE_DIR|OPS_RESTART_ALLOWLIST|PATH_CONFIG)=/ {
		if (!(\$1 in last)) keys[++n] = \$1
		last[\$1] = \$0
	}
	END { for (i = 1; i <= n; ++i) print last[keys[i]] }
' "$ENV_PATH")
SETTINGS
	fi
SNIPPET
}

# init.d backends share the same lifecycle: service metadata, startup
# hook, restricted settings, and (on OpenWrt) supervisor registration.
emit_init_service() {
	if [ "$1" = openrc ]; then
		hook=start_pre
		printf '%s\n' '#!/sbin/openrc-run' 'description="RustProbe Agent"' \
			"command=\"$AGENT_BIN\"" "command_args=\"$AGENT_FLAGS\"" \
			'supervisor="supervise-daemon"' 'command_user="rustprobe-agent"' respawn_delay=5
		printf '%s_log="%s"\n' output "$AGENT_LOG" error "$AGENT_LOG"
		printf '\ndepend() { need net; }\n'
	else
		hook=start_service
		printf '%s\n' '#!/bin/sh /etc/rc.common' START=99 STOP=10 USE_PROCD=1 ''
	fi
	printf '%s() {\n' "$hook"
	if [ "$1" = openrc ]; then
		cat <<LOG_SETUP
	if [ -f "$AGENT_LOG" ]; then
		sz=\$(wc -c <"$AGENT_LOG" 2>/dev/null | tr -d '[:space:]')
		case "\$sz" in '' | *[!0-9]*) sz=0 ;; esac
		[ "\$sz" -le 5242880 ] || mv -f "$AGENT_LOG" "$AGENT_LOG.1"
	fi
	checkpath --file --owner rustprobe-agent --mode 0600 "$AGENT_LOG"
LOG_SETUP
		emit_env_loader_snippet export
	else
		printf '\tprocd_open_instance\n\tprocd_set_param command "%s" %s\n' "$AGENT_BIN" "$AGENT_FLAGS"
		emit_env_loader_snippet "procd_append_param env"
		[ -z "$HAS_SVC_USER" ] || printf '\tprocd_set_param user rustprobe-agent\n'
		printf '\tprocd_set_param %s\n' \
			'respawn "${respawn_threshold:-3600}" "${respawn_timeout:-5}" "${respawn_retry:-0}"' \
			'stdout 1' 'stderr 1'
		printf '\tprocd_close_instance\n'
	fi
	printf '}\n'
}

stage_service() {
	SVC_TARGET=$1
	NEW_SVC_FILE=$(mktemp "$SVC_TARGET.install-XXXXXX")
}

case "$INIT_SYS" in
launchd)
	mkdir -p /Library/LaunchDaemons
	stage_service "$MAC_PLIST"
	cat >"$NEW_SVC_FILE" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key><string>com.rustprobe.agent</string>
	<key>ProgramArguments</key>
	<array><string>$AGENT_BIN</string><string>--env-file</string><string>$(escape_xml "$ENV_PATH")</string></array>
	<key>RunAtLoad</key><true/>
	<key>KeepAlive</key><true/>
	<key>ThrottleInterval</key><integer>5</integer>
	<key>StandardOutPath</key><string>$AGENT_LOG</string>
	<key>StandardErrorPath</key><string>$AGENT_LOG</string>
</dict>
</plist>
PLIST
	chown root:wheel "$NEW_SVC_FILE" 2>/dev/null || true
	chmod 0600 "$NEW_SVC_FILE" ;;
freebsd_rc)
	mkdir -p /usr/local/etc/rc.d
	stage_service "$BSD_SCRIPT"
	{
		cat <<BSDRC
#!/bin/sh
# PROVIDE: rustprobe_agent
# REQUIRE: LOGIN NETWORKING
# KEYWORD: shutdown

. /etc/rc.subr
name="rustprobe_agent"
rcvar="rustprobe_agent_enable"
pidfile="/var/run/\${name}.pid"
procname="$AGENT_BIN"
command="/usr/sbin/daemon"
command_args="-f -r -P \${pidfile} -o $AGENT_LOG ${HAS_SVC_USER:+-u rustprobe-agent }$AGENT_BIN $AGENT_FLAGS"
start_precmd="\${name}_prestart"

rustprobe_agent_prestart() {
	install -m 0600 ${HAS_SVC_USER:+-o rustprobe-agent }/dev/null "$AGENT_LOG" 2>/dev/null || true
BSDRC
		emit_env_loader_snippet "export"
		cat <<'BSDRC_END'
}
load_rc_config $name
: ${rustprobe_agent_enable:="NO"}
run_rc_command "$1"
BSDRC_END
	} >"$NEW_SVC_FILE" ;;
openrc | procd)
	stage_service "$INITD_SCRIPT"
	emit_init_service "$INIT_SYS" >"$NEW_SVC_FILE" ;;
*)
	stage_service "$SYSTEMD_UNIT"
	emit_unit Agent \
		"EnvironmentFile=$ENV_PATH" \
		"ExecStart=$AGENT_BIN $AGENT_FLAGS" \
		Restart=always \
		User=rustprobe-agent \
		"ReadWritePaths=$STATE_PATH" \
		ProtectHome=read-only \
		"RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX" \
		MemoryMax=64M >"$NEW_SVC_FILE"
	chmod 0644 "$NEW_SVC_FILE" ;;
esac

svc_transition() {
	case "$INIT_SYS" in
	launchd)
		if [ "$1" = start ]; then
			launchctl bootstrap system "$MAC_PLIST" 2>/dev/null || launchctl load -w "$MAC_PLIST"
		else
			launchctl bootout system/com.rustprobe.agent 2>/dev/null ||
				launchctl unload "$MAC_PLIST" 2>/dev/null ||
				! launchctl print system/com.rustprobe.agent >/dev/null 2>&1
		fi ;;
	freebsd_rc) service rustprobe_agent "one$1" ;;
	openrc) rc-service rustprobe-agent "$1" ;;
	procd) "$INITD_SCRIPT" "$1" ;;
	systemd) systemctl "$1" rustprobe-agent ;;
	esac
}

svc_running() {
	case "$INIT_SYS" in
	launchd) launchctl print system/com.rustprobe.agent 2>/dev/null | grep -q 'state = running' ;;
	freebsd_rc) service rustprobe_agent onestatus >/dev/null 2>&1 ;;
	openrc) rc-service rustprobe-agent status >/dev/null 2>&1 ;;
	procd) "$INITD_SCRIPT" running >/dev/null 2>&1 ;;
	systemd) systemctl is-active --quiet rustprobe-agent ;;
	esac
}

agent_ready() {
	marker="$STATE_PATH/ready.pid"
	[ -f "$marker" ] && [ ! -L "$marker" ] || return 1
	pid_ready=$(head -c 24 "$marker" 2>/dev/null || true)
	case "$pid_ready" in '' | *[!0-9]*) return 1 ;; esac
	if [ "$INIT_SYS" = systemd ]; then
		expected_pid=$(systemctl show -p MainPID --value rustprobe-agent) || fail "failed to query agent PID"
		[ "$pid_ready" = "$expected_pid" ] || return 1
	fi
	[ "$pid_ready" -gt 1 ] && svc_running && kill -0 "$pid_ready" 2>/dev/null
}

svc_enable() {
	case "$INIT_SYS" in
	launchd) : ;;
	freebsd_rc)
		available sysrc || fail "sysrc is required to enable rustprobe_agent"
		sysrc rustprobe_agent_enable=YES >/dev/null ;;
	openrc) rc-update add rustprobe-agent default >/dev/null ;;
	procd) "$INITD_SCRIPT" enable ;;
	systemd) systemctl enable rustprobe-agent >/dev/null ;;
	esac
}

restore_if_present() {
	if [ -f "$1" ]; then cp -p "$1" "$2"; else rm -f "$2"; fi
}

rollback_agent() {
	if { [ "$INIT_SYS" = systemd ] && [ -f "$SVC_TARGET" ]; } || svc_running; then
		svc_transition stop || return 1
	fi
	restore_if_present "$STAGE_DIR/prev/binary" "$AGENT_BIN" &&
		restore_if_present "$STAGE_DIR/prev/env" "$ENV_PATH" &&
		restore_if_present "$STAGE_DIR/prev/version" "$VER_FILE" &&
		restore_if_present "$STAGE_DIR/prev/service" "$SVC_TARGET" || return 1
	[ "$INIT_SYS" != systemd ] || systemctl daemon-reload || return 1
	if [ -n "$PREV_RUNNING" ]; then
		[ "$INIT_SYS" != systemd ] || systemctl reset-failed rustprobe-agent 2>/dev/null || true
		svc_transition start || return 1
	fi
	echo "restored previous agent binary, env, and service file" >&2
}

mkdir "$STAGE_DIR/prev"
[ ! -f "$AGENT_BIN" ] || cp -p "$AGENT_BIN" "$STAGE_DIR/prev/binary"
[ ! -f "$ENV_PATH" ] || cp -p "$ENV_PATH" "$STAGE_DIR/prev/env"
[ ! -f "$VER_FILE" ] || cp -p "$VER_FILE" "$STAGE_DIR/prev/version"
[ ! -f "$SVC_TARGET" ] || cp -p "$SVC_TARGET" "$STAGE_DIR/prev/service"

[ ! -L "$STATE_PATH" ] && { [ ! -e "$STATE_PATH" ] || [ -d "$STATE_PATH" ]; } || fail "state path must be a directory"
mkdir -p "$STATE_PATH"
chmod 0700 "$STATE_PATH"
[ -z "$HAS_SVC_USER" ] || chown rustprobe-agent "$STATE_PATH"

if [ "$INIT_SYS" = systemd ] && [ -f "$SVC_TARGET" ]; then
	case "$(systemctl show -p ActiveState --value rustprobe-agent)" in
	active | activating | reloading) PREV_RUNNING=1 ;;
	esac
	svc_transition stop
elif svc_running; then
	PREV_RUNNING=1
	svc_transition stop
fi

TX_SWAPPED=1
mv -f "$STAGED_BIN" "$AGENT_BIN"
mv -f "$STAGE_DIR/agent.env" "$ENV_PATH"
[ ! -f "$STAGE_DIR/version" ] || mv -f "$STAGE_DIR/version" "$VER_FILE"
case "$INIT_SYS" in freebsd_rc | openrc | procd) chmod 0755 "$NEW_SVC_FILE" ;; esac
mv -f "$NEW_SVC_FILE" "$SVC_TARGET"
if [ "$INIT_SYS" = launchd ]; then
	touch "$AGENT_LOG"
	chmod 0600 "$AGENT_LOG"
fi
[ "$INIT_SYS" != systemd ] || systemctl daemon-reload
rm -f "$STATE_PATH/ready.pid"
svc_transition start
ticks=0
until agent_ready; do
	ticks=$((ticks + 1))
	[ "$ticks" -lt 45 ] || fail "agent failed to reach authenticated Hub readiness within 45s"
	sleep 1
done

svc_enable
TX_SWAPPED=""
rm -f "$AGENT_BIN.old"
echo "rustprobe-agent installed, running, and connected to the Hub"
