#!/bin/sh
# Exercise signed release bundles under real systemd on a clean, disposable host.
set -eu

bundle=$(realpath "$1")
installer=$(realpath install-hub.sh)
agent_installer=$(realpath install.sh)
unit=rustprobe-hub.service
dropin=/etc/systemd/system/$unit.d
stamp=/run/lee-probe-installer-fail-once
agent_dropin=/etc/systemd/system/rustprobe-agent.service.d
agent_stamp=/run/lee-probe-agent-fail-once
[ "$(id -u)" = 0 ]
[ ! -e /opt/rustprobe ]
[ ! -e "/etc/systemd/system/$unit" ] && [ ! -e "$dropin" ] && [ ! -e "$stamp" ]
[ ! -e /etc/systemd/system/rustprobe-agent.service ] && [ ! -e "$agent_dropin" ] && [ ! -e "$agent_stamp" ]

work=$(mktemp -d)
opt_mode=$(stat -c %a /opt)
cleanup() {
	status=$?
	trap - EXIT
	if [ "$status" -ne 0 ]; then
		journalctl -u "$unit" -u rustprobe-agent -n 35 --no-pager >&2 || true
		tail -30 "$work/install.log" | sed 's/密码.*/密码 [redacted]/' >&2 || true
	fi
	rm -f "$stamp" "$agent_stamp"
	rm -rf "$dropin" "$agent_dropin"
	sh "$agent_installer" --uninstall >/dev/null 2>&1 || true
	sh "$installer" --purge --yes > /dev/null 2>&1 || true
	chmod "$opt_mode" /opt
	rm -rf "$work"
	exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
# Hosted runners make /opt writable by their provisioning group. Use an
# installer-compatible directory for this disposable integration run.
chmod go-w /opt

verify() {
	systemctl is-active --quiet "$unit"
	systemctl is-enabled --quiet "$unit"
	/opt/rustprobe/rustprobe-hub --healthcheck --listen "127.0.0.1:$1"
}

install_hub() {
	sh "$installer" --yes --version "$(cat "$bundle/release-version.txt")" --bundle "$bundle" "$@" >"$work/install.log"
}

install_hub --port 28180 --site https://status.example.com
verify 28180
password=$(sed -n 's/^.*密码[[:space:]]*//p' "$work/install.log" | head -1)
[ -n "$password" ]
url=http://127.0.0.1:28180
panel() {
	curl --noproxy '*' -fsS -H 'Host: status.example.com' -H 'Origin: https://status.example.com' \
		-H 'Sec-Fetch-Site: same-origin' "$@"
}
login=$(jq -nc --arg p "$password" '{username:"admin",password:$p}')
cookie=$(panel -D - -o /dev/null -H 'content-type: application/json' -d "$login" "$url/api/auth/login" |
	tr -d '\r' | sed -n 's/^[Ss]et-[Cc]ookie: \(rustprobe_session=[^;]*\).*/\1/p')
[ -n "$cookie" ]
panel -H "Cookie: $cookie" -H 'content-type: application/json' -d '{"name":"installer-smoke"}' "$url/api/nodes" >/dev/null
node=$(panel -H "Cookie: $cookie" "$url/api/nodes" | jq -er '.nodes[0].id')
token=$(panel -H "Cookie: $cookie" "$url/api/nodes/$node/token" | jq -er '.token')
[ -s /opt/rustprobe/data/rustprobe.db.key ]
[ "$(stat -c %a /opt/rustprobe/data/rustprobe.db.key)" = 600 ]
key_hash=$(sha256sum /opt/rustprobe/data/rustprobe.db.key)
install_hub --port 28181
verify 28181
systemctl cat "$unit" | grep -F -- '--site https://status.example.com' >/dev/null
[ "$(sha256sum /opt/rustprobe/data/rustprobe.db.key)" = "$key_hash" ]
[ -f /opt/rustprobe/.hub-rollback/rustprobe.db ]

sh "$installer" --rollback --yes
verify 28180
[ "$(sha256sum /opt/rustprobe/data/rustprobe.db.key)" = "$key_hash" ]

mkdir -m 0755 "$dropin"
cat > "$dropin/fail-once.conf" <<'CONF'
[Service]
ExecStartPre=+/bin/sh -c 'if test -e /run/lee-probe-installer-fail-once; then rm -f /run/lee-probe-installer-fail-once; exit 1; fi'
CONF
touch "$stamp"
if install_hub --port 28182; then
	echo 'Installer unexpectedly accepted a failed start' >&2
	exit 1
fi
[ ! -e "$stamp" ]
verify 28180
[ "$(sha256sum /opt/rustprobe/data/rustprobe.db.key)" = "$key_hash" ]
rm -f "$dropin/fail-once.conf"
systemctl daemon-reload

agent_ready() {
	systemctl is-active --quiet rustprobe-agent &&
		[ "$(cat /opt/rustprobe/state/ready.pid 2>/dev/null)" = "$(systemctl show -p MainPID --value rustprobe-agent)" ]
}

sh "$agent_installer" --bundle "$bundle" --server "$url" --insecure --token "$token" --interval 1
agent_ready
[ "$(stat -c %a /opt/rustprobe/agent.env)" = 600 ]
[ "$(stat -c %a /opt/rustprobe/agent.release-version)" = 644 ]
env_hash=$(sha256sum /opt/rustprobe/agent.env)
sh "$agent_installer" --upgrade --bundle "$bundle"
agent_ready
[ "$(sha256sum /opt/rustprobe/agent.env)" = "$env_hash" ]

mkdir -m 0755 "$agent_dropin"
cat > "$agent_dropin/fail-once.conf" <<'CONF'
[Service]
ExecStartPre=+/bin/sh -c 'if test -e /run/lee-probe-agent-fail-once; then rm -f /run/lee-probe-agent-fail-once; exit 1; fi'
CONF
touch "$agent_stamp"
if sh "$agent_installer" --upgrade --bundle "$bundle" --interval 2; then
	echo 'Agent installer unexpectedly accepted a failed start' >&2
	exit 1
fi
[ ! -e "$agent_stamp" ]
attempt=0
until agent_ready; do
	attempt=$((attempt + 1))
	[ "$attempt" -lt 20 ]
	sleep 1
done
[ "$(sha256sum /opt/rustprobe/agent.env)" = "$env_hash" ]
sh "$agent_installer" --uninstall
[ ! -e /opt/rustprobe/rustprobe-agent ]

sh "$installer" --uninstall --yes
[ -s /opt/rustprobe/data/rustprobe.db ]
[ ! -e /opt/rustprobe/rustprobe-hub ]
echo 'Signed Hub and Agent install, upgrade, automatic rollback, authenticated reporting and uninstall passed.'
