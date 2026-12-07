#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/start-report-summary.XXXXXX")
trap 'result=$?; if [ "$result" -eq 0 ] && [ "${CORD_START_SUMMARY_RETAIN:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained start summary fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=query-trace\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_WORK_ID CORD_PLG_SESSION_ID CORD_PLG_MCP_DETAIL
python3 -B "$ROOT/tests/acceptance/fixtures/start_report_summary.py" "$BOX"
