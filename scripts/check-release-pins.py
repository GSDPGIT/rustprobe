"""Check every embedded release key against the signing job's fixed Ed25519 pin."""

import argparse
import base64
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ".github/workflows/release.yml"
PEM = r"^-----BEGIN PUBLIC KEY-----\n([^\n]+)\n-----END PUBLIC KEY-----$"
SHELL = r'^PINNED_PUBKEY="([^"]+)"$'
PINS = {
    "docs/guide/install.md": PEM,
    "scripts/install.sh": PEM,
    "install.sh": SHELL,
    "install-hub.sh": SHELL,
    "install.ps1": r"^\s*'-----BEGIN PUBLIC KEY-----',\s*'([^']+)',\s*'-----END PUBLIC KEY-----'$",
    "web-admin/src/lib/agentCommands.ts": r'^\s*"-----BEGIN PUBLIC KEY-----",\s*"([^"]+)",\s*"-----END PUBLIC KEY-----",$',
}
RUST = {
    "hub/src/relay.rs": "AGENT_PUBKEY",
    "agent/src/ops.rs": "RELEASE_SIGNING_KEY",
}


def check(files):
    # Keep the signer comparison in the workflow; this check never sees a private key.
    pins = re.findall(r"^ +expected='([A-Za-z0-9+/=]+)'$", files[WORKFLOW], re.M)
    if len(pins) != 1:
        raise ValueError(f"{WORKFLOW}: expected one fixed release public key")
    der = base64.b64decode(pins[0], validate=True)
    if len(der) != 44 or der[:-32] != bytes.fromhex("302a300506032b6570032100"):
        raise ValueError(f"{WORKFLOW}: expected an Ed25519 SubjectPublicKeyInfo")

    for path, pattern in PINS.items():
        if re.findall(pattern, files[path], re.M) != pins:
            raise ValueError(f"{path}: missing, duplicate or mismatched release public key")

    for path, name in RUST.items():
        pattern = rf"^const {name}:\s*\[u8;\s*32\]\s*=\s*\[([^]]*)\];"
        arrays = re.findall(pattern, files[path], re.M)
        if len(arrays) != 1:
            raise ValueError(f"{path}: expected one {name} byte array")
        values = [v.strip() for v in arrays[0].strip().removesuffix(",").split(",")]
        if [v.lower() for v in values] != [f"0x{b:02x}" for b in der[-32:]]:
            raise ValueError(f"{path}: {name} does not match the release public key")


def self_test(files):
    # Change one byte at a time in memory, retaining valid key lengths and syntax.
    for path, text in files.items():
        if path in RUST:
            start = text.index("0x", text.index("const " + RUST[path] + ":")) + 2
        else:
            start = text.index("MCowBQYDK2VwAyEA") + 16
        changed = text[:start] + ("1" if text[start] == "0" else "0") + text[start + 1:]
        try:
            check({**files, path: changed})
        except ValueError:
            continue
        raise SystemExit(f"Self-test accepted a mismatched pin in {path}")
    print(f"Rejected {len(files)} mismatched public keys")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    try:
        files = {p: (ROOT / p).read_text(encoding="utf-8") for p in [WORKFLOW, *PINS, *RUST]}
        check(files)
        print("Release public keys match the signing workflow")
        if args.self_test:
            self_test(files)
    except (OSError, ValueError) as error:
        raise SystemExit(str(error)) from error
