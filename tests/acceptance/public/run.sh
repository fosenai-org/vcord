#!/bin/sh
# Runs the admitted public checks (checks.txt). Needs only the files listed in
# docs/public-source-files.txt; run.sh stays the full private runner.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
if [ "${1:-}" != --resource-child ]; then
  exec python3 -B "$ROOT/tests/acceptance/lib/run_resources.py" run -- sh "$0" --resource-child "$@"
fi
shift
. "$ROOT/tests/acceptance/lib/summary.sh"
CHECKS=$(python3 -B "$ROOT/tests/acceptance/public/closure.py" checks) || exit 1
EVIDENCE=$(CDPATH= cd -- "$CORD_ACCEPTANCE_EVIDENCE" && pwd -P)
echo "evidence: $EVIDENCE"
if [ -z "${PLG_TEST_NATIVE_DIR:-}" ]; then
  sh "$ROOT/scripts/build-native.sh" --out "$CORD_ACCEPTANCE_SCRATCH/native" >"$EVIDENCE/build.log" 2>&1 || {
    cat "$EVIDENCE/build.log"; echo 'failed native build'; exit 1;
  }
  PLG_TEST_NATIVE_DIR=$CORD_ACCEPTANCE_SCRATCH/native
fi
export PLG_TEST_NATIVE_DIR
TMPDIR=$CORD_ACCEPTANCE_SCRATCH; export TMPDIR
unset CORD_PLG_PREFIX CORD_PLG_PACK_ROOT CORD_PLG_PIN CORD_PLG_WORK_ID PLG_PRODUCT_ROOT
# Building the parity examples needs the same offline toolchain as the native build.
BUILD_CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
BUILD_RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
HOME=$CORD_ACCEPTANCE_SCRATCH/home; export HOME
mkdir -p "$HOME"; chmod 700 "$HOME"
PASS=0; FAIL=0
record() {
  if [ "$2" -eq 0 ]; then PASS=$((PASS+1)); echo "pass  $1";
  else FAIL=$((FAIL+1)); echo "failed  $1 (see $EVIDENCE/$1.log)"
    grep -E '^(not ok|#)' "$EVIDENCE/$1.log" | sed 's/^/    /' || true
    tail -n 15 "$EVIDENCE/$1.log" | sed 's/^/    | /'; fi
}
run_shell() {
  suite=$1; rc=0
  sh "$ROOT/tests/acceptance/$suite.sh" </dev/null >"$EVIDENCE/$suite.log" 2>&1 || rc=$?
  [ "$rc" -ne 0 ] || acceptance_summary_ok "$EVIDENCE/$suite.log" plain || rc=1
  record "$suite" "$rc"
}
run_python() {
  path=$1; suite=$(basename "$path" .py); rc=0
  python3 -B "$ROOT/$path" -v </dev/null >"$EVIDENCE/$suite.log" 2>&1 || rc=$?
  [ "$rc" -ne 0 ] || python3 -B "$ROOT/tests/acceptance/lib/results.py" python "$EVIDENCE/$suite.log" || rc=1
  record "$suite" "$rc"
}
run_installed() {
  suite=$1; rc=0
  python3 -B "$ROOT/tests/eval/$suite.py" --native "$PLG_TEST_NATIVE_DIR/cord-plg-native" \
    --evidence-dir "$EVIDENCE/$suite" </dev/null >"$EVIDENCE/$suite.log" 2>&1 || rc=$?
  [ "$rc" -ne 0 ] || python3 -B "$ROOT/tests/acceptance/lib/results.py" installed "$EVIDENCE/$suite/summary.json" || rc=1
  record "$suite" "$rc"
}
run_pack() {
  suite=$1; rc=0
  CARGO_HOME=$BUILD_CARGO_HOME RUSTUP_HOME=$BUILD_RUSTUP_HOME \
    python3 -B "$ROOT/tests/acceptance/public/pack_check.py" "$suite" \
    </dev/null >"$EVIDENCE/$suite.log" 2>&1 || rc=$?
  record "$suite" "$rc"
}
TOTAL=0
while read -r kind name; do
  TOTAL=$((TOTAL+1))
  "run_$kind" "$name"
done <<EOF
$CHECKS
EOF
printf 'summary pass=%s failed=%s\n' "$PASS" "$FAIL"
[ "$PASS" -eq "$TOTAL" ] && [ "$FAIL" -eq 0 ]
