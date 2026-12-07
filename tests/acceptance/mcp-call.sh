#!/bin/sh
# D1: one MCP request as a process. `cord-plg-native mcp-call` admits one
# envelope with the connection state a forwarder keeps, runs the same dispatch
# the stdio server runs in-process, and returns the state as it is afterwards.
# The state is verified on import (digest, connection id, client identity,
# task binding against the store, delivered cache); a changed contract is
# refused before anything runs; a binding the store no longer backs is marked
# and admits only a memory_start that names its task; the in-process server
# and the per-call entry describe the same contract.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(mktemp -d "${TMPDIR:-/tmp}/mcp-call.XXXXXX")
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=mcp-call\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
[ -f "$PREFIX/bin/cord-plg-native" ] || { echo "not_run: this suite needs the native pair (PLG_TEST_NATIVE_DIR)"; exit 0; }
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export CORD_PLG_MCP_DETAIL=full CORD_PLG_MCP_TOOLS=core
unset CORD_PLG_WORK_ID CORD_PLG_SESSION_ID CORD_PLG_HOST CORD_PLG_POLICY
python3 -B "$ROOT/tests/acceptance/fixtures/mcp_call.py" "$BOX"
