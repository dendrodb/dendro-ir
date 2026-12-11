#!/usr/bin/env bash
# Validate the hybrid vendor layout (A8): manifest rows, path deps, licenses,
# and lockfile/offline metadata.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - <<'PY'
import pathlib
import re
import sys

cargo = pathlib.Path("Cargo.toml").read_text()
paths = sorted(set(re.findall(r'path\s*=\s*"(vendor/[^"]+)"', cargo)))
manifest = pathlib.Path("vendor/MANIFEST.md").read_text()

rows = []
for line in manifest.splitlines():
    if not line.startswith("|"):
        continue
    cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
    if len(cells) >= 6 and cells[2].startswith("vendor/"):
        rows.append({
            "name": cells[0],
            "version": cells[1],
            "path": cells[2],
            "license": cells[4],
            "kind": cells[5],
        })

by_path = {row["path"]: row for row in rows}
errors = []
for path in paths:
    if path not in by_path:
        errors.append(f"{path} is a Cargo.toml path dependency but has no manifest row")
        continue
    directory = pathlib.Path(path)
    if not (directory / "Cargo.toml").is_file():
        errors.append(f"{path} has no Cargo.toml")
    row = by_path[path]
    if not row["license"]:
        errors.append(f"{path} has no license entry")
    if row["kind"] == "vendored" and row["name"] != "raft-proto":
        licenses = list(directory.glob("LICENSE*"))
        if not licenses:
            errors.append(f"{path} is vendored but ships no LICENSE file")

for directory in sorted(pathlib.Path("vendor").iterdir()):
    if directory.is_dir() and f"vendor/{directory.name}" not in by_path:
        errors.append(f"vendor/{directory.name} is not listed in vendor/MANIFEST.md")

stubs = {row["name"] for row in rows if row["kind"] == "stub"}
for expected in {"fail", "aws-lc-fips-sys"}:
    if expected not in stubs:
        errors.append(f"stub `{expected}` must be marked kind=stub")

if errors:
    print("check-vendor: FAILED", file=sys.stderr)
    for error in errors:
        print(f"  - {error}", file=sys.stderr)
    sys.exit(1)
print(f"check-vendor: {len(paths)} path deps, {len(rows)} manifest rows OK")
PY

cargo metadata --locked --offline --format-version 1 >/dev/null
echo "check-vendor: cargo metadata --locked --offline OK"
