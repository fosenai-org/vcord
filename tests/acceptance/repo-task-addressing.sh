#!/bin/sh
# Repository task consumers on owned CLI/MCP/hook prefixes, no live-host claims.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
: "${PLG_TEST_NATIVE_DIR:?native pair required}"
BOX=${REPO_TASK_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/repo-task-addressing.XXXXXX")}
[ -n "${REPO_TASK_BOX:-}" ] || trap 'rc=$?; if [ "$rc" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
python3 -B "$ROOT/tests/acceptance/fixtures/repo_task_hosts.py" --native-dir "$PLG_TEST_NATIVE_DIR" --output "$BOX/hosts"
