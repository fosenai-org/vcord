#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${TASK_ATTRIBUTION_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/task-attribution.XXXXXX")}
[ -n "${TASK_ATTRIBUTION_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=task-attribution\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
test -x "$PREFIX/bin/cord-plg-native"
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_POLICY CORD_PLG_MCP_TOOLS CORD_PLG_MCP_START_BUNDLE
python3 -B "$ROOT/tests/acceptance/task-attribution-feedback.py" "$BOX"
