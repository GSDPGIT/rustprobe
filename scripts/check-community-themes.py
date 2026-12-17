#!/usr/bin/env python3
"""Validate community themes and optionally sync opt-in shared runtime scripts."""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
THEMES_DIR = ROOT / "community-themes"
SHARED_APP = THEMES_DIR / "_shared" / "app.js"
STARTER_APP = ROOT / "theme-starter" / "app.js"
SHARED_MARKER = "// RustProbe Sandboxed Community Theme"
SHORT_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,31}$")
FORBIDDEN_DOM = ("innerHTML", "outerHTML", "document.write", "eval(", "new Function")
MAX_MANIFEST_BYTES = 16 * 1024


def check_js(path: Path, node_bin: str | None) -> list[str]:
    errs: list[str] = []
    text = path.read_text(encoding="utf-8")
    for token in FORBIDDEN_DOM:
        if token in text:
            errs.append(f"{path.relative_to(ROOT)}: forbidden DOM/eval token {token!r}")
    if node_bin:
        proc = subprocess.run([node_bin, "--check", str(path)], capture_output=True, text=True)
        if proc.returncode != 0:
            errs.append(f"{path.relative_to(ROOT)}: node --check failed: {proc.stderr.strip()}")
    return errs


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--sync", action="store_true", help="Copy _shared/app.js into opt-in community themes")
    parser.add_argument("--check", action="store_true", help="Verify manifest, JS syntax, and shared runtime sync")
    args = parser.parse_args()
    if not args.sync and not args.check:
        args.check = True

    if not SHARED_APP.is_file():
        print(f"missing shared runtime: {SHARED_APP}", file=sys.stderr)
        return 1

    shared_bytes = SHARED_APP.read_bytes()
    node_bin = shutil.which("node")
    errors: list[str] = []
    checked = 0

    for entry in sorted(THEMES_DIR.iterdir()):
        if not entry.is_dir() or entry.name.startswith("_"):
            continue
        checked += 1
        manifest_path = entry / "theme.json"
        if not manifest_path.is_file():
            errors.append(f"{entry.name}: missing theme.json")
            continue
        raw = manifest_path.read_bytes()
        if len(raw) > MAX_MANIFEST_BYTES:
            errors.append(f"{entry.name}: theme.json exceeds {MAX_MANIFEST_BYTES} bytes")
        try:
            meta = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            errors.append(f"{entry.name}: invalid JSON in theme.json: {exc}")
            continue
        short = str(meta.get("short", ""))
        if not SHORT_RE.match(short) or short != entry.name:
            errors.append(f"{entry.name}: invalid or mismatched short {short!r}")
        for req in ("name", "version"):
            if not str(meta.get(req, "")).strip():
                errors.append(f"{entry.name}: missing required manifest field {req!r}")
        dist_index = entry / "dist" / "index.html"
        if not dist_index.is_file():
            errors.append(f"{entry.name}: missing dist/index.html")
        app_js = entry / "dist" / "app.js"
        if app_js.is_file():
            text = app_js.read_text(encoding="utf-8")
            if SHARED_MARKER in text:
                if args.sync:
                    app_js.write_bytes(shared_bytes)
                elif app_js.read_bytes() != shared_bytes:
                    errors.append(f"{entry.name}: dist/app.js drifted from _shared/app.js (run --sync)")
            errors.extend(check_js(app_js, node_bin))

    errors.extend(check_js(SHARED_APP, node_bin))
    if STARTER_APP.is_file():
        errors.extend(check_js(STARTER_APP, node_bin))

    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1
    print(f"community-themes check OK ({checked} themes verified)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
