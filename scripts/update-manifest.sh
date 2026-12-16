#!/usr/bin/env bash
# Usage: update-manifest.sh <version> <assets-dir> <prerelease:true|false>
# Writes <assets-dir>/manifest.json mapping the fourteen package files to their
# update keys. Output is stable (sorted keys); the bytes get signed afterwards.
set -euo pipefail
[ $# -eq 3 ] || { echo "usage: $0 <version> <assets-dir> <prerelease:true|false>" >&2; exit 2; }
"${PYTHON:-python3}" - "$@" <<'PY'
import datetime, fnmatch, hashlib, json, os, sys

version, d, pre = sys.argv[1:4]
if pre not in ("true", "false"):
    sys.exit(f"error: prerelease must be true or false, got {pre!r}")
patterns = {
    "windows-x86_64-setup": "*-windows-x86_64-setup.exe",
    "windows-x86_64-portable": "*-windows-x86_64-portable.zip",
    "macos-arm64": "*-macos-arm64.dmg",
    "macos-x86_64": "*-macos-x86_64.dmg",
    "linux-x86_64-tar": "*-linux-x86_64.tar.gz",
    "linux-x86_64-appimage": "*-linux-x86_64.AppImage",
    "linux-amd64-deb": "*-linux-amd64.deb",
    "linux-x86_64-rpm": "*-linux-x86_64.rpm",
    "linux-x86_64-arch": "*-linux-x86_64.pkg.tar.zst",
    "linux-aarch64-tar": "*-linux-aarch64.tar.gz",
    "linux-aarch64-appimage": "*-linux-aarch64.AppImage",
    "linux-arm64-deb": "*-linux-arm64.deb",
    "linux-aarch64-rpm": "*-linux-aarch64.rpm",
    "linux-aarch64-arch": "*-linux-aarch64.pkg.tar.zst",
}
files = sorted(os.listdir(d))
assets, missing = {}, []
for key, pat in patterns.items():
    hits = [f for f in files if fnmatch.fnmatch(f, pat)]
    if len(hits) != 1:
        missing.append(f"{key} ({len(hits)} files match {pat})")
        continue
    p = os.path.join(d, hits[0])
    with open(p, "rb") as fh:
        sha = hashlib.sha256(fh.read()).hexdigest()
    assets[key] = {"name": hits[0], "sha256": sha, "size": os.path.getsize(p)}
if missing:
    sys.exit("error: missing asset key(s): " + "; ".join(missing))
m = {
    "version": version,
    "prerelease": pre == "true",
    "released": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d"),
    "key": "k1",
    "assets": assets,
}
with open(os.path.join(d, "manifest.json"), "w", newline="\n") as out:
    json.dump(m, out, sort_keys=True, indent=2)
    out.write("\n")
PY
