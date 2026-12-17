#!/usr/bin/env python3
"""Generate an external CycloneDX 1.5 SBOM from Cargo.lock and frontend lockfiles (stdlib only)."""
from __future__ import annotations

import argparse
import base64
import datetime as dt
import json
import sys
import tomllib
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def cargo_components(lock_path: Path) -> list[dict]:
    if not lock_path.is_file():
        return []
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    seen: set[tuple[str, str]] = set()
    items: list[dict] = []
    for pkg in data.get("package", []):
        name = str(pkg.get("name", "")).strip()
        version = str(pkg.get("version", "")).strip()
        if not name or not version or (name, version) in seen:
            continue
        seen.add((name, version))
        entry: dict = {
            "type": "library",
            "name": name,
            "version": version,
            "purl": f"pkg:cargo/{name}@{version}",
        }
        checksum = pkg.get("checksum")
        if isinstance(checksum, str) and checksum:
            entry["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        items.append(entry)
    return items


def npm_components(lock_path: Path, scope: str) -> list[dict]:
    if not lock_path.is_file():
        return []
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    packages = data.get("packages", {})
    seen: set[tuple[str, str]] = set()
    items: list[dict] = []
    for key, meta in packages.items():
        if not key or not isinstance(meta, dict):
            continue
        version = str(meta.get("version", "")).strip()
        if not version:
            continue
        name = str(meta.get("name") or key.split("node_modules/")[-1]).strip()
        if not name or (name, version) in seen:
            continue
        seen.add((name, version))
        entry: dict = {
            "type": "library",
            "group": scope,
            "name": name,
            "version": version,
            "purl": f"pkg:npm/{name.replace('@', '%40')}@{version}",
        }
        integrity = meta.get("integrity")
        if isinstance(integrity, str) and "-" in integrity:
            algo, b64_digest = integrity.split("-", 1)
            alg_map = {"sha512": "SHA-512", "sha384": "SHA-384", "sha256": "SHA-256", "sha1": "SHA-1"}
            if algo.lower() in alg_map:
                try:
                    entry["hashes"] = [{"alg": alg_map[algo.lower()], "content": base64.b64decode(b64_digest).hex()}]
                except Exception:
                    pass
        items.append(entry)
    return items


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", default="0.1.0", help="Release version string")
    parser.add_argument("-o", "--output", required=True, help="Output CycloneDX JSON path")
    args = parser.parse_args()

    components = cargo_components(ROOT / "Cargo.lock")
    components.extend(npm_components(ROOT / "web-theme" / "package-lock.json", "web-theme"))
    components.extend(npm_components(ROOT / "web-admin" / "package-lock.json", "web-admin"))
    components.sort(key=lambda c: (c.get("purl", ""), c.get("group", "")))

    bom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": f"urn:uuid:{uuid.uuid4()}",
        "version": 1,
        "metadata": {
            "timestamp": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "component": {
                "type": "application",
                "name": "rustprobe",
                "version": args.version.lstrip("v"),
            },
        },
        "components": components,
    }
    out = Path(args.output)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(bom, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"SBOM generated: {out} ({len(components)} components)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
