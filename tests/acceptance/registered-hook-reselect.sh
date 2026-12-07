#!/bin/sh
# Host hook binding after a default task is registered, on an owned prefix.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
: "${PLG_TEST_NATIVE_DIR:?native pair required}"
BOX=$(mktemp -d "${TMPDIR:-/tmp}/registered-hook-reselect.XXXXXX")
trap 'rc=$?; if [ "$rc" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
python3 -B "$ROOT/tests/acceptance/fixtures/registered_hook_reselect.py" --native-dir "$PLG_TEST_NATIVE_DIR" --output "$BOX/hosts"
