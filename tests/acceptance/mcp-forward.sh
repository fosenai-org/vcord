#!/bin/sh
# D2: `cord-plg mcp` is a thin forwarding layer. Every call runs the native
# now installed through the bootstrap as one `mcp-call` process, so an
# upgrade under a connection changes which generation answers the next call,
# not whether the connection survives (C06). A binding the new generation no
# longer backs is refused, never replaced (C06b). A contract the host did not
# negotiate is fallback B (C07); a native the bootstrap cannot verify is
# stopped by bootstrap; absent an admission proof the result stays unknown
# and the next independent call checks again (C07b). A reply
# the layer cannot trust leaves the state as it was and is not resent (C15,
# lost reply); a lost reply after a publishing start marks the binding unknown.
# Two connections do not consume each other's delivered screens; a report's
# scope continues across an upgrade (G4).
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(mktemp -d "${TMPDIR:-/tmp}/mcp-forward.XXXXXX")
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=mcp-forward\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
[ -f "$PREFIX/bin/cord-plg-native" ] || { echo "not_run: this suite needs the native pair (PLG_TEST_NATIVE_DIR)"; exit 0; }
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export CORD_PLG_MCP_DETAIL=full CORD_PLG_MCP_TOOLS=core
unset CORD_PLG_WORK_ID CORD_PLG_SESSION_ID CORD_PLG_HOST CORD_PLG_POLICY CORD_PLG_MCP_MODE CORD_PLG_MCP_NATIVE
python3 -B "$ROOT/tests/acceptance/fixtures/mcp_forward.py" "$BOX"
