#!/usr/bin/env bash
# Re-download the upstream vendored crates at their pinned versions, verify the
# crates.io sha256, and replace the corresponding vendor/<name>-<version> dirs.
# Local stubs (fail, aws-lc-fips-sys) are intentionally not touched.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - <<'PY'
import hashlib
import io
import json
import pathlib
import shutil
import sys
import tarfile
import tempfile
import urllib.request

CRATES = [
    ("raft", "0.7.0"),
    ("raft-proto", "0.7.0"),
    ("rustls", "0.23.47"),
    ("rustls-pemfile", "2.2.0"),
    ("pin-project-lite", "0.2.18"),
]
UA = {"User-Agent": "dendro-ir-vendor-sync/1"}

def fetch(url: str) -> bytes:
    request = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(request) as response:
        return response.read()

for name, version in CRATES:
    meta = json.loads(fetch(f"https://crates.io/api/v1/crates/{name}/{version}"))
    checksum = meta["version"]["checksum"]
    url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
    payload = fetch(url)
    actual = hashlib.sha256(payload).hexdigest()
    if actual != checksum:
        print(f"{name} {version}: checksum mismatch {actual} != {checksum}", file=sys.stderr)
        sys.exit(1)
    target = pathlib.Path("vendor") / f"{name}-{version}"
    with tempfile.TemporaryDirectory() as temp:
        with tarfile.open(fileobj=io.BytesIO(payload), mode="r:gz") as archive:
            archive.extractall(temp, filter="data")
        extracted = pathlib.Path(temp) / f"{name}-{version}"
        if not extracted.is_dir():
            print(f"{name} {version}: tarball has no {name}-{version} root", file=sys.stderr)
            sys.exit(1)
        if target.exists():
            shutil.rmtree(target)
        shutil.copytree(extracted, target)
    print(f"vendor/{target.name}: {checksum}")
PY

echo "sync-vendor: done; review vendor/MANIFEST.md and run cargo test --locked"
