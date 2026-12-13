#!/bin/sh
set -eu
umask 077

stage=$(mktemp -d)
trap 'rm -rf "$stage"' 0
trap 'exit 1' HUP INT TERM
base=https://github.com/GSDPGIT/rustprobe/releases/latest/download

cat >"$stage/release.pem" <<'PEM'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U=
-----END PUBLIC KEY-----
PEM

curl -fsSL --proto '=https' --proto-redir '=https' "$base/install-hub.sh" -o "$stage/install-hub.sh"
curl -fsSL --proto '=https' --proto-redir '=https' "$base/install-hub.sh.sig" -o "$stage/install-hub.sh.sig"
openssl pkeyutl -verify -rawin -pubin -inkey "$stage/release.pem" \
	-in "$stage/install-hub.sh" -sigfile "$stage/install-hub.sh.sig"
sh "$stage/install-hub.sh" --yes "$@"
