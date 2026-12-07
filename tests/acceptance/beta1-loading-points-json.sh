#!/bin/sh
# Acceptance for the bounded loading_points JSON projection.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
NATIVE=${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native
BOX=$(mktemp -d "${TMPDIR:-/tmp}/beta1-loading-points-json.XXXXXX")
trap 'rm -rf "$BOX"' EXIT
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin

bash "$ROOT/scripts/make-private-pack.sh" --native "$NATIVE" --out "$BOX/pack" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
assert_projection() {
  python3 - "$1" "$2" "$3" <<'PY'
import json,sys
obj=json.load(open(sys.argv[1],encoding="utf-8"))
assert isinstance(obj,dict) and obj["command"]==sys.argv[2]
points=obj["loading_points"]
assert [p["name"] for p in points] == ["claude-code","codex","grok"], points
assert all(set(p)=={"name","status","detail"} for p in points)
assert all(p["status"]==sys.argv[3] for p in points), points
assert all(p["status"] in {"pass","failed","not_applicable"} for p in points)
PY
}

# Zero-host install: all adapter entries are present and not_applicable.
HOME="$BOX/home0" PATH="$BOX/home0/.local/bin:$SYSTEM_PATH" mkdir -p "$BOX/home0/.local/bin"
HOME="$BOX/home0" PATH="$BOX/home0/.local/bin:$SYSTEM_PATH" "$BOX/pack/install" --json --prefix "$BOX/p0" >"$BOX/i0.out"
check zero_host_install_json_one_line test "$(wc -l <"$BOX/i0.out" | tr -d ' ')" = 1
check zero_host_install_projection assert_projection "$BOX/i0.out" install not_applicable
check zero_host_install_ready python3 - "$BOX/i0.out" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); assert o["result"]=="pass" and o["ready_class"]=="standalone"
PY

HOME="$BOX/home0" PATH="$BOX/home0/.local/bin:$SYSTEM_PATH" "$BOX/p0/bin/cord-plg" --json doctor --prefix "$BOX/p0" >"$BOX/d0.out"
check zero_host_doctor_json_one_line test "$(wc -l <"$BOX/d0.out" | tr -d ' ')" = 1
check zero_host_doctor_projection assert_projection "$BOX/d0.out" doctor not_applicable

# One existing host is pass while the absent hosts remain not_applicable.
mkdir -p "$BOX/home1/.local/bin"
mkdir -p "$BOX/home1/.codex"
printf '# existing instructions\n' >"$BOX/home1/.codex/AGENTS.md"
printf '{}\n' >"$BOX/home1/.codex/hooks.json"
if ! HOME="$BOX/home1" PATH="$BOX/home1/.local/bin:$SYSTEM_PATH" "$BOX/pack/install" --json --prefix "$BOX/p1" >"$BOX/i1.out" 2>"$BOX/i1.err"; then
  cat "$BOX/i1.out" "$BOX/i1.err" >&2
  exit 1
fi
check mixed_install_json_projection python3 - "$BOX/i1.out" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); p=o["loading_points"]
# the sandboxed host also reports its write grant (#83) and its MCP
# registration (P3) as their own entries
assert [x["name"] for x in p]==["claude-code","codex","codex-instruction","codex-hook","codex-sandbox","codex-mcp","grok"], p
assert [x["status"] for x in p]==["not_applicable","pass","pass","pass","pass","pass","not_applicable"], p
assert o["result"]=="pass" and o["ready_class"]=="standalone"
PY
HOME="$BOX/home1" PATH="$BOX/home1/.local/bin:$SYSTEM_PATH" "$BOX/p1/bin/cord-plg" --json doctor --prefix "$BOX/p1" >"$BOX/d1.out"
check mixed_doctor_json_projection python3 - "$BOX/d1.out" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); p=o["loading_points"]
# the sandboxed host also reports its write grant (#83) and its MCP
# registration (P3) as their own entries
assert [x["name"] for x in p]==["claude-code","codex","codex-instruction","codex-hook","codex-sandbox","codex-mcp","grok"], p
assert [x["status"] for x in p]==["not_applicable","pass","pass","pass","pass","pass","not_applicable"], p
assert o["result"]=="pass" and o["ready_class"]=="standalone"
PY

check independent_projections python3 -B "$ROOT/tests/acceptance/test_loading_point_independence.py" -v
check installed_independent_mcp python3 -B "$ROOT/tests/acceptance/test_loading_point_independence.py" \
  --installed --native "$NATIVE" --evidence-dir "${CORD_LOADING_POINT_INSTALLED_EVIDENCE:-$BOX/installed-mcp}"
check installed_host_capabilities python3 -B "$ROOT/tests/acceptance/host-capabilities.py" \
  --native "$NATIVE" --evidence-dir "${CORD_HOST_CAPABILITY_EVIDENCE:-$BOX/host-capabilities}"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
