#!/bin/sh
# The user report names its task and the workspace it was read from.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
: "${PLG_TEST_NATIVE_DIR:?native pair required}"
BOX=$(mktemp -d "${TMPDIR:-/tmp}/report-task-line.XXXXXX")
trap 'rc=$?; if [ "$rc" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
python3 -B "$ROOT/tests/acceptance/fixtures/report_task_line.py" --native-dir "$PLG_TEST_NATIVE_DIR" --output "$BOX/hosts"
