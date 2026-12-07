#!/bin/sh
# Native MCP facts survive without hooks; references never become task success.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${VERIFY_EVENTS_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/verify-events.XXXXXX")}
[ -n "${VERIFY_EVENTS_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=verify-events\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
test -x "$PREFIX/bin/cord-plg-native"
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0
python3 -B "$ROOT/tests/acceptance/verify-events.py" "$BOX" "$ROOT"
