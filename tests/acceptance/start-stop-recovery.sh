#!/bin/sh
# Actual MCP receipts and deterministic concurrent saves through native entries.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/start-stop-recovery.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=recovery\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
# Keep failed fixtures as counterevidence.
python3 -B "$ROOT/tests/acceptance/start-stop-recovery.py" "$BOX"
