#!/bin/sh
# W2: which task a start is about, how its next came to be, how to work on
# something else, and where saved work is when the directory is not a
# workspace — the same facts through hook text, CLI JSON, MCP full and compact.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(mktemp -d "${TMPDIR:-/tmp}/task-selection-display.XXXXXX")
trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=task-selection-display\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
[ -x "$PREFIX/bin/cord-plg-native" ] || { echo "not_run: this suite needs the native pair (PLG_TEST_NATIVE_DIR)"; exit 0; }
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0 HOME="$PREFIX/home"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_POLICY CORD_PLG_MCP_TOOLS CORD_PLG_MCP_START_BUNDLE CORD_PLG_WORK_ID CORD_PLG_MCP_DETAIL
python3 -B "$ROOT/tests/acceptance/task-selection-display.py" "$BOX"
