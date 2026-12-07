#!/bin/sh
# B0 metadata check only.
# Not a product validator/compiler.
# Fixture parse pass != B1 RED or product pass.
set -eu
DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
required='
accepted-current.json
stale-head.json
dirty-drift.json
wrong-binding.json
missing-artifact.json
tampered-artifact.json
instruction-superseded.json
callid-conflict.json
two-next.json
non-executable-next.json
summary-conflicts-facts.json
embedded-material-rejected.json
authorization-boundary.json
'
fail=0
for name in $required; do
  path=$DIR/$name
  if [ ! -f "$path" ]; then
    printf 'missing %s\n' "$name"
    fail=1
    continue
  fi
  if ! python3 - "$path" "$name" <<'PY'
import json, sys
path, name = sys.argv[1], sys.argv[2]
raw = open(path).read()
try:
    obj = json.loads(raw)
except json.JSONDecodeError as e:
    raise SystemExit(f"{name}: not strict JSON: {e}")
need = [
    "fixture_version",
    "scenario",
    "checkpoint_candidate",
    "fresh_native_facts",
    "expected_disposition",
    "expected_reason_class",
    "future_b1_terminal_assertion",
]
missing = [k for k in need if k not in obj]
if missing:
    raise SystemExit(f"{name}: missing {missing}")
allowed = {"candidate_valid", "reject_active_next", "human_action_required"}
if obj["expected_disposition"] not in allowed:
    raise SystemExit(f"{name}: bad expected_disposition")
if not isinstance(obj["checkpoint_candidate"], dict):
    raise SystemExit(f"{name}: checkpoint_candidate must be object")
if not isinstance(obj["fresh_native_facts"], dict):
    raise SystemExit(f"{name}: fresh_native_facts must be object")
for k in ("base", "merge_base", "artifact_locator"):
    if k not in obj["fresh_native_facts"]:
        raise SystemExit(f"{name}: missing fresh {k}")
print("ok", name)
PY
  then
    fail=1
  fi
done
if [ "$fail" -ne 0 ]; then
  exit 1
fi
# Trailing garbage must not parse as a single JSON document.
if python3 - "$DIR/accepted-current.json" <<'PY'
import json, sys
raw = open(sys.argv[1]).read().rstrip() + "\n trailing-garbage\n"
try:
    json.loads(raw)
except json.JSONDecodeError:
    raise SystemExit(0)
raise SystemExit("trailing garbage was accepted")
PY
then
  printf 'ok  trailing-garbage rejected\n'
else
  printf 'failed  trailing-garbage\n'
  fail=1
fi
# Fixed single-variable pairs. Callers cannot pass ignore keys.
if ! python3 "$DIR/compare-single-variable.py" instruction-superseded; then
  fail=1
fi
if ! python3 "$DIR/compare-single-variable.py" authorization-boundary; then
  fail=1
fi
# Same compiler input pair must not have two expected outputs.
set --
for name in $required; do
  set -- "$@" "$DIR/$name"
done
if ! python3 "$DIR/input-determinism.py" "$@"; then
  fail=1
fi
if [ "$fail" -ne 0 ]; then
  exit 1
fi
printf 'summary  fixtures_ok=%s single_variable=pass input_determinism=pass\n' "$(printf '%s\n' $required | grep -c .)"
