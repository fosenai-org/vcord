"""Complete the owned synthetic prefixes used by session contract tests.

This is NOT installation evidence: the installed-hotpath and lifecycle suites
exercise the real installer. Source-only Python fixtures remain unchanged.
Native fixtures must describe the actual copied pair, without relaxing the
production refusal of an owned prefix whose manifest is missing.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

prefix = Path(sys.argv[1])
names = ("cord-plg-native", "cord-plg-bootstrap")
paths = [prefix / "bin" / (name + suffix)
         for name in names for suffix in ("", ".sha256")]
if not any(p.exists() or p.is_symlink() for p in paths):
    raise SystemExit(0)
manifest = {"product_profile": "standalone-v1", "ready_class": "standalone"}
for name, key in zip(names, ("native_hotpath_sha256", "native_bootstrap_sha256")):
    binary = prefix / "bin" / name
    sidecar = binary.with_name(name + ".sha256")
    if not binary.is_file() or binary.is_symlink() or not os.access(binary, os.X_OK):
        raise SystemExit(f"invalid fixture executable: {binary}")
    if not sidecar.is_file() or sidecar.is_symlink():
        raise SystemExit(f"invalid fixture sidecar: {sidecar}")
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    with sidecar.open("rb") as source:
        raw = source.read(1024 * 1024 + 1)
    if len(raw) > 1024 * 1024 or raw.rstrip(b"\n") != digest.encode("ascii"):
        raise SystemExit(f"invalid fixture digest: {sidecar}")
    manifest[key] = digest
with (prefix / "manifest.json").open("x") as output:
    json.dump(manifest, output)
subprocess.run([str(prefix / "bin" / "cord-plg-bootstrap"), "--check"],
               check=True, timeout=10)
