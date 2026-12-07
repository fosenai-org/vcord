#!/bin/sh
# Six local native controls; Linux managed-route pair has a separate suite.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=${REFUSAL_RECOVERY_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/refusal-recovery.XXXXXX")}
mkdir -p "$BOX"
BOX=$(CDPATH= cd -- "$BOX" && pwd -P)
sh "$ROOT/scripts/make-private-pack.sh" --out "$BOX/pack" \
  --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" \
  >"$BOX/pack.log" 2>&1
python3 -B "$ROOT/tests/acceptance/refusal-recovery.py" --pack "$BOX/pack" --out "$BOX/native"
python3 -B - "$BOX/native/report.json" <<'PY'
import json
import sys

report = json.load(open(sys.argv[1]))
assert report["result"] == "pass", report
assert report["checks"] == report["passed"] and report["checks"] > 0, report
scenarios = report["scenarios"]
assert len(scenarios) == len({item["name"] for item in scenarios}) == 6, scenarios
assert all(item["result"] == "pass" for item in scenarios), scenarios
PY
printf 'summary pass=6 failed=0\n'
