#!/bin/sh
# Existing public native/CLI/MCP routes, with an explicit launcher binding.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${PROCESS_TASK_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/process-task-binding.XXXXXX")}
[ -n "${PROCESS_TASK_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=process-task-binding\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
test -x "$PREFIX/bin/cord-plg-native"
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_POLICY CORD_PLG_MCP_TOOLS CORD_PLG_MCP_START_BUNDLE CORD_PLG_WORK_ID
python3 -B "$ROOT/tests/acceptance/process-task-binding.py" "$BOX"
