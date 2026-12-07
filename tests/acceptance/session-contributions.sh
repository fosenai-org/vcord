#!/bin/sh
# Cross-process source discovery and presentation caches. Fixtures are local;
# source identity, task selection and authorization remain the native owner's.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d)
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=session-contributions\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_WORK_ID CORD_PLG_SESSION_ID CORD_PLG_TIMING CORD_PLG_MCP_DETAIL
python3 -B "$ROOT/tests/acceptance/fixtures/session_contributions.py" "$BOX" "$ROOT"
# Optional local evidence export; never source state or a global installation.
if [ -n "${CORD_PLG_TEST_EVIDENCE_DIR:-}" ]; then
  mkdir -p "$CORD_PLG_TEST_EVIDENCE_DIR"
  cp "$BOX/scale.json" "$BOX/cold.stderr" "$BOX/hot.stderr" "$BOX/mcp.stderr" "$CORD_PLG_TEST_EVIDENCE_DIR/"
fi
