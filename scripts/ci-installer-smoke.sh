#!/bin/sh
# Use a disposable key and a private copy of each installer to exercise the
# same verification and service paths on regular Linux CI before tagging.
set -eu

[ "$#" -eq 2 ]
hub=$(realpath "$1")
agent=$(realpath "$2")
project=$(pwd -P)
tag="v$(sed -n 's/^version = "\([0-9.]*\)"$/\1/p' agent/Cargo.toml | head -1)"
hub_name=rustprobe-hub-x86_64-unknown-linux-musl
agent_name=rustprobe-agent-x86_64-unknown-linux-musl
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

umask 077
openssl genpkey -algorithm ED25519 -out "$work/key.pem"
pin=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | openssl base64 -A)
for installer in install.sh install-hub.sh; do
	sed -n '/^emit_unit() {$/,/^}$/p' "$installer" >"$work/$installer.policy"
	sed "s|MCowBQYDK2VwAyE[A-Za-z0-9+/=]*|$pin|g" "$installer" >"$work/$installer"
done

test -s "$work/install.sh.policy"
cmp "$work/install.sh.policy" "$work/install-hub.sh.policy"

mkdir "$work/bundle"
cp "$hub" "$work/bundle/$hub_name"
cp "$agent" "$work/bundle/$agent_name"
cd "$work/bundle"
printf '%s\n' "$tag" > release-version.txt
sha256sum "$hub_name" release-version.txt > sha256sums.txt
{ printf '%s\n' "$tag"; sha256sum "$agent_name"; } > "$agent_name.release"
for artifact in sha256sums.txt "$agent_name" "$agent_name.release"; do
	openssl pkeyutl -sign -rawin -inkey "$work/key.pem" -in "$artifact" -out "$artifact.sig"
done
rm -f "$work/key.pem"

cd "$work"
sudo sh "$project/scripts/installer-smoke.sh" bundle
