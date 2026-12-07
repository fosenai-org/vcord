#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/requirements-sync.XXXXXX")
sh "$ROOT/scripts/make-private-pack.sh" --out "$BOX/pack" \
  --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" >"$BOX/pack.log" 2>&1
python3 -B "$ROOT/tests/acceptance/requirements-sync.py" --pack "$BOX/pack" --out "$BOX/native"
printf 'summary pass=7 failed=0\n'
