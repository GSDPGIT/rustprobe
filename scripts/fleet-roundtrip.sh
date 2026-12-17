#!/bin/sh
# End-to-end integration test for RustProbe Hub + Agent on loopback.
# Usage: scripts/fleet-roundtrip.sh <hub-binary> <agent-binary>
set -eu

HUB_BIN=$1
AGENT_BIN=$2
LISTEN_ADDR="127.0.0.1:${E2E_PORT:-9951}"
BASE_URL="http://${LISTEN_ADDR}"
SITE_HOST="hub.example.com"
SITE_ORIGIN="https://${SITE_HOST}"
TMP_ROOT=$(mktemp -d)
# Track the child before polling it. Report a crash immediately rather
# than waiting for all the health checks to time out.
children=""
launch() {
	log="$TMP_ROOT/$1.log"
	shift
	"$@" >"$log" 2>&1 &
	latest_pid=$!
	children="$latest_pid $children"
}

die() {
	printf 'e2e error: %s\n' "$*" >&2
	exit 1
}

dump_logs() {
	for tag in hub agent; do
		if [ -f "${TMP_ROOT}/${tag}.log" ]; then
			printf '=== %s.log ===\n' "$tag" >&2
			sed 's/\(Emergency password: \).*/\1[REDACTED]/' "${TMP_ROOT}/${tag}.log" >&2
		fi
	done
}

teardown() {
	rc=$?
	for pid in $children; do
		kill "$pid" 2>/dev/null || true
	done
	[ "$rc" -ne 0 ] && dump_logs
	rm -rf "$TMP_ROOT"
}
trap teardown EXIT

poll_until() {
	desc=$1
	shift
	ticks=0
	while ! "$@" >/dev/null 2>&1; do
		for pid in $children; do
			kill -0 "$pid" 2>/dev/null || die "process $pid exited while waiting for $desc"
		done
		ticks=$((ticks + 1))
		[ "$ticks" -le 60 ] || die "timeout waiting for ${desc}"
		sleep 0.5
	done
}

admin_curl() {
	curl -fsS -H "Host: ${SITE_HOST}" -H "Origin: ${SITE_ORIGIN}" -H 'Sec-Fetch-Site: same-origin' "$@"
}

post_json() {
	cookie=$1
	route=$2
	payload=$3
	admin_curl -H "Cookie: ${cookie}" -H 'content-type: application/json' -d "$payload" "${BASE_URL}${route}"
}

auth_cookie() {
	req=$(jq -nc --arg u "$1" --arg p "$2" '{username:$u,password:$p}')
	hdrs=$(admin_curl -D - -o /dev/null -H 'content-type: application/json' -d "$req" "${BASE_URL}/api/auth/login") || return 1
	printf '%s\n' "$hdrs" | tr -d '\r' | sed -n 's/^[Ss]et-[Cc]ookie: \(rustprobe_session=[^;]*\).*/\1/p'
}

node_online() {
	curl -fs "${BASE_URL}/api/nodes" | jq -e '.nodes[0] | .online and .metrics != null'
}

marker_ready() {
	[ -f "${TMP_ROOT}/state/ready.pid" ] && [ "$(cat "${TMP_ROOT}/state/ready.pid")" = "$AGENT_PID" ]
}

launch hub "$HUB_BIN" --listen "$LISTEN_ADDR" --site "$SITE_ORIGIN" --db "${TMP_ROOT}/hub.db" --themes "${TMP_ROOT}/themes"
HUB_PID=$latest_pid
poll_until "hub healthcheck" "$HUB_BIN" --healthcheck --listen "$LISTEN_ADDR"

BOOT_PASS=$(sed -n 's/.*Emergency password: //p' "${TMP_ROOT}/hub.log")
[ -n "$BOOT_PASS" ] || die "missing initial emergency password in hub log"
ADMIN_COOKIE=$(auth_cookie admin "$BOOT_PASS")
[ -n "$ADMIN_COOKIE" ] || die "admin login failed to return session cookie"

post_json "$ADMIN_COOKIE" "/api/nodes" '{"name":"e2e","remark":"e2e-remark","group":"e2e-east"}' >/dev/null ||
	die "create primary e2e node failed"
NODE_ID=$(admin_curl -H "Cookie: ${ADMIN_COOKIE}" "${BASE_URL}/api/nodes" | jq -r '.nodes[0].id // empty')
NODE_TOKEN=$(admin_curl -H "Cookie: ${ADMIN_COOKIE}" "${BASE_URL}/api/nodes/${NODE_ID}/token" | jq -r '.token // empty')
[ -n "$NODE_TOKEN" ] || die "empty node token"
[ -f "${TMP_ROOT}/hub.db.key" ] || die "missing master key alongside hub.db"

mkdir -m 0700 "${TMP_ROOT}/state"
cat >"${TMP_ROOT}/agent.env" <<EOF
RUSTPROBE_SERVER=${BASE_URL}
RUSTPROBE_TOKEN=${NODE_TOKEN}
RUSTPROBE_INTERVAL=1
RUSTPROBE_ALLOW_PRIVATE_PING=1
RUSTPROBE_OPS_STATE_DIR=${TMP_ROOT}/state
EOF

launch agent "$AGENT_BIN" --env-file "${TMP_ROOT}/agent.env"
AGENT_PID=$latest_pid
poll_until "agent metrics report" node_online
poll_until "agent readiness marker" marker_ready
sleep 2

PUB_JSON=$(curl -fsS "${BASE_URL}/api/nodes")
ADM_JSON=$(admin_curl -H "Cookie: ${ADMIN_COOKIE}" "${BASE_URL}/api/nodes")

printf '%s' "$ADM_JSON" | jq -e '.nodes[0] | .remark == "e2e-remark" and (.hostname // "") != "" and (.ip // "") != ""' >/dev/null ||
	die "admin view missing expected private attributes"
printf '%s' "$ADM_JSON" | jq -e --arg tok "$NODE_TOKEN" 'any(.. | strings; contains($tok)) | not' >/dev/null ||
	die "admin node list leaked agent token"

EXPOSED=$(jq -nc --argjson adm "$ADM_JSON" --argjson pub "$PUB_JSON" --arg tok "$NODE_TOKEN" '
	[$pub.nodes[0] | keys[] | select(IN("ip","ipv4","ipv6","ipv4_pin","ipv6_pin","ipv4_auto","ipv6_auto","addresses","hostname","remark","token"))]
	+ ([$pub | .. | strings] as $vals | [($adm.nodes[0] | .ip,.ipv4,.ipv6,.hostname,.remark), $tok | select(. != "" and IN($vals[]))])')
[ "$EXPOSED" = "[]" ] || die "public payload leaked private fields: ${EXPOSED}"

MISSING_METRICS=$(printf '%s' "$PUB_JSON" | jq -c '.nodes[0].metrics as $m
	| ["uptime","cpu","mem_total","mem_used","swap_total","swap_used","disk_total","disk_used","net_rx","net_tx","total_rx","total_tx","month_rx","month_tx","tcp","udp","procs"]
	| map(select($m[.] | type != "number" or . < 0))')
[ "$MISSING_METRICS" = "[]" ] || die "invalid public metrics ${MISSING_METRICS}"

MISSING_FACTS=$(printf '%s' "$PUB_JSON" | jq -c '.nodes[0] | {os,arch,cpu_cores,mem_total,agent_version} | to_entries | map(select(.value == "" or .value == 0 or .value == null) | .key)')
[ "$MISSING_FACTS" = "[]" ] || die "incomplete node facts ${MISSING_FACTS}"

grep -q 'reports without' "${TMP_ROOT}/hub.log" && die "hub logged missing agent telemetry fields"

SCOPED_KEY=$(post_json "$ADMIN_COOKIE" "/api/api-keys" '{"name":"e2e-prom","scopes":"metrics,read"}' | jq -r '.key // empty')
[ -n "$SCOPED_KEY" ] || die "failed to issue scoped API key"
curl -fsS -H "Authorization: Bearer ${SCOPED_KEY}" "${BASE_URL}/api/metrics" | grep -q 'rustprobe_node_online' ||
	die "/api/metrics missing rustprobe_node_online"
curl -fsS -H "Authorization: Bearer ${SCOPED_KEY}" "${BASE_URL}/metrics" | grep -q 'rustprobe_hub_info' ||
	die "/metrics alias missing rustprobe_hub_info"
curl -fsS -H "Authorization: Bearer ${SCOPED_KEY}" "${BASE_URL}/api/v1/fleet" | jq -e '.summary.total == 1 and .summary.online == 1' >/dev/null ||
	die "/api/v1/fleet summary mismatch"

post_json "$ADMIN_COOKIE" "/api/admin/status-pages" "{\"slug\":\"e2e-status\",\"title\":\"E2E Cloud\",\"node_ids\":[${NODE_ID}],\"show_hardware\":false,\"show_matrix\":true}" >/dev/null ||
	die "create status page failed"
curl -fsS "${BASE_URL}/api/status-pages/e2e-status" | jq -e '.page.title == "E2E Cloud" and (.nodes[0].cpu_name // "") == "" and (.domain_watches | type == "array")' >/dev/null ||
	die "status page payload invalid"
curl -fsS "${BASE_URL}/api/status-pages/e2e-status/rss.xml" | grep -q '<rss' || die "status page RSS invalid"

curl -fsS "${BASE_URL}/manifest.webmanifest" | jq -e '.display == "standalone"' >/dev/null || die "manifest invalid"
curl -fsS "${BASE_URL}/api/webpush/vapid-public-key" | jq -e '(.public_key // "") != ""' >/dev/null || die "vapid key missing"

PUSH_TOK=$(post_json "$ADMIN_COOKIE" "/api/push-checks" '{"name":"e2e-cron","interval_secs":300,"grace_secs":60}' | jq -r '.token // empty')
[ -n "$PUSH_TOK" ] || die "push check token missing"
curl -fsS "${BASE_URL}/api/push/${PUSH_TOK}?status=ok&ping=42&msg=ok" | jq -e '.ok == true' >/dev/null || die "push check-in failed"
admin_curl -H "Cookie: ${ADMIN_COOKIE}" "${BASE_URL}/api/admin/gitops/export?format=yaml" | grep -q 'push_checks:' ||
	die "gitops export missing push_checks"

post_json "$ADMIN_COOKIE" "/api/nodes" '{"name":"e2e-private","group":"e2e-west","public":false}' >/dev/null ||
	die "create private node failed"

for role in operator viewer; do
	grp="e2e-east"
	[ "$role" = "viewer" ] && grp="e2e-west"
	acct="e2e-${role}"
	secret=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
	user_req=$(jq -nc --arg u "$acct" --arg p "$secret" --arg r "$role" --arg g "$grp" '{username:$u,password:$p,role:$r,allowed_groups:$g}')
	post_json "$ADMIN_COOKIE" "/api/users" "$user_req" >/dev/null || die "create ${role} user failed"
	rcookie=$(auth_cookie "$acct" "$secret")
	[ -n "$rcookie" ] || die "${role} login failed"
	admin_curl -H "Cookie: ${rcookie}" "${BASE_URL}/api/me" |
		jq -e --arg r "$role" --arg u "$acct" --arg g "$grp" '.authed and .role == $r and .username == $u and .allowed_groups == [$g]' >/dev/null ||
		die "${role} /api/me scope mismatch"
	admin_curl -H "Cookie: ${rcookie}" "${BASE_URL}/api/nodes" |
		jq -e --arg g "$grp" '[.nodes[].group] == [$g]' >/dev/null ||
		die "${role} /api/nodes group isolation failed"
done

# G8: Crash-restart Hub drill — verify SQLite/key continuity, persisted node ID,
# same Agent PID, and fresh metrics after automatic reconnect.
sleep 2
PRE_SEEN=$(curl -fsS "${BASE_URL}/api/nodes" | jq -r '.nodes[0].last_seen // 0')
children=$(printf '%s\n' $children | awk -v drop="$HUB_PID" '$1 != drop { printf "%s ", $1 }')
kill -9 "$HUB_PID" 2>/dev/null || true
wait "$HUB_PID" 2>/dev/null || true
kill -0 "$AGENT_PID" 2>/dev/null || die "agent exited unexpectedly after hub SIGKILL"

launch hub-restart "$HUB_BIN" --listen "$LISTEN_ADDR" --site "$SITE_ORIGIN" --db "${TMP_ROOT}/hub.db" --themes "${TMP_ROOT}/themes"
HUB_PID=$latest_pid
poll_until "restarted hub healthcheck" "$HUB_BIN" --healthcheck --listen "$LISTEN_ADDR"

node_recovered() {
	kill -0 "$AGENT_PID" 2>/dev/null || return 1
	curl -fs "${BASE_URL}/api/nodes" | jq -e --argjson id "$NODE_ID" --argjson prev "$PRE_SEEN" \
		'.nodes[] | select(.id == $id) | .online and .metrics != null and (.last_seen > $prev)'
}
poll_until "agent auto-recovery after hub crash" node_recovered

# Linux peak resident memory for the two live processes, not the build runner.
if [ -r "/proc/$HUB_PID/status" ] && [ -r "/proc/$AGENT_PID/status" ]; then
	awk '/^VmHWM:/ { print "e2e peak hub KiB:", $2 }' "/proc/$HUB_PID/status"
	awk '/^VmHWM:/ { print "e2e peak agent KiB:", $2 }' "/proc/$AGENT_PID/status"
fi

printf 'e2e: %s with agent %s: ok\n' "$("$HUB_BIN" --help | head -1)" "$(printf '%s' "$PUB_JSON" | jq -r '.nodes[0].agent_version')"
