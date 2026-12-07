#!/bin/sh
# E15: the injection policy is data. The bundled v0 is the default and shows the
# F4 index line on a resume; another pack reorders sections, changes the budget
# and, by leaving `history` out of its order, hides the index line;
# an invalid pack fails closed with policy_invalid; the ledger records the id.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/e15-policy.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=e15\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
printf 'y\n' >>"$WORK/f"; git -C "$WORK" commit -qam second   # a first save rests on the last commit's files
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
printf '%s' '{"objective":"o","constraints":["c"],"stage":"s","unresolved":["u1","u2"],"evidenceRefs":[{"locator":"f","note":"n"}],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save) >/dev/null

(cd "$WORK" && "$CLI" start --agent) >"$BOX/default.md"
(cd "$WORK" && "$CLI" start --agent --policy "$PREFIX/bin/policies/v0.json") >"$BOX/explicit.md"
check bundled_v0_is_default cmp -s "$BOX/default.md" "$BOX/explicit.md"
check bundled_pack_selects_whole_items python3 -c 'import json,sys;p=json.load(open(sys.argv[1]));assert p["selection"]=="whole_items" and p["id"]=="v0"' "$PREFIX/bin/policies/v0.json"
check policy_file_shape python3 -c 'import json,sys;p=json.load(open(sys.argv[1]));assert p["kind"]=="cord-plg-policy" and p["id"]=="v0" and p["budget_bytes"]==8192 and p["order"][:3]==["continuation","decision","unresolved"] and "unresolved" in p["never_dropped"]' "$PREFIX/bin/policies/v0.json"
# F4 index line (L8-2): on a resume under v0, pointing at the verbatim record
check index_line_on_resume sh -c 'grep -q "^### Earlier task instructions (verbatim where the host records them)$" "$1" && grep -q "cord-plg memory history --kind prompt" "$1"' _ "$BOX/default.md"
FRESH="$BOX/fresh"; mkdir -p "$FRESH"; git -C "$FRESH" init -q; git -C "$FRESH" config user.email x@y; git -C "$FRESH" config user.name x
printf 'x\n' >"$FRESH/f"; git -C "$FRESH" add f; git -C "$FRESH" commit -qm base
(cd "$FRESH" && "$CLI" start --agent) >"$BOX/fresh.md" 2>&1 || true
check no_index_line_without_earlier_work sh -c 'grep -q "^# Cord PLG" "$1" && ! grep -q "Earlier task instructions" "$1"' _ "$BOX/fresh.md"
check ledger_records_policy_id sh -c 'grep -q "\"policy\":\"v0\"" "$1/ledger/projections.jsonl"' _ "$PREFIX"

# another pack: sections reorder, budget shrinks, obligations still never dropped
python3 - "$PREFIX/bin/policies/v0.json" "$BOX/rev.json" <<'PY'
import json,sys
p=json.load(open(sys.argv[1])); p["id"]="rev"; p["budget_bytes"]=2048
p["order"]=["continuation","unresolved","stage","evidence","next","constraints","objective","summary","retained","facts"]
json.dump(p,open(sys.argv[2],"w"))
PY
(cd "$WORK" && "$CLI" start --agent --policy "$BOX/rev.json") >"$BOX/rev.md"
check reordered_stage_before_objective python3 -c 'import sys;t=open(sys.argv[1]).read();assert t.index("### Stage")<t.index("### Objective")' "$BOX/rev.md"
check pack_without_history_hides_index_line sh -c '! grep -q "Earlier task instructions" "$1"' _ "$BOX/rev.md"
check smaller_budget_respected test "$(wc -c <"$BOX/rev.md" | tr -d ' ')" -le 2048
check obligations_survive_small_budget sh -c 'grep -q "^- \\[0\\] u1$" "$1" && grep -q "^- \\[1\\] u2$" "$1"' _ "$BOX/rev.md"
check ledger_records_other_policy sh -c 'grep -q "\"policy\":\"rev\"" "$1/ledger/projections.jsonl"' _ "$PREFIX"

# expiry anchors are data too: a pack that calls "elsewhere changed" stale
python3 - "$PREFIX/bin/policies/v0.json" "$BOX/strict.json" <<'PY'
import json,sys
p=json.load(open(sys.argv[1])); p["id"]="strict"; p["tiers"]["elsewhere_changed"]="stale"; json.dump(p,open(sys.argv[2],"w"))
PY
printf 'other\n' >"$WORK/other.txt"; git -C "$WORK" add other.txt; git -C "$WORK" commit -qm other
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v0-elsewhere.md" 2>&1 || true
(cd "$WORK" && "$CLI" start --agent --policy "$BOX/strict.json") >"$BOX/strict-elsewhere.md" 2>&1 || true
check v0_elsewhere_needs_review grep -q '^### Stage — needs_review$' "$BOX/v0-elsewhere.md"
check strict_elsewhere_stale grep -q '^### Stage — stale$' "$BOX/strict-elsewhere.md"

# invalid packs fail closed, before anything is rendered
printf '{"kind":"nope"}' >"$BOX/bad.json"
set +e; out=$(cd "$WORK" && "$CLI" start --agent --policy "$BOX/bad.json" 2>&1); rc=$?; set -e
check invalid_policy_fails_closed sh -c 'test "$2" -eq 2 && printf "%s" "$1" | grep -q "policy_invalid" && ! printf "%s" "$1" | grep -q "^# Cord PLG"' _ "$out" "$rc"
python3 - "$PREFIX/bin/policies/v0.json" "$BOX/drop-obl.json" <<'PY'
import json,sys
p=json.load(open(sys.argv[1])); p["id"]="x"; p["never_dropped"]=["continuation"]; json.dump(p,open(sys.argv[2],"w"))
PY
out=$(cd "$WORK" && "$CLI" start --agent --policy "$BOX/drop-obl.json" 2>&1 || true)
check policy_cannot_make_obligations_droppable sh -c 'printf "%s" "$1" | grep -q policy_invalid' _ "$out"
out=$(cd "$WORK" && "$CLI" --json start --policy "$BOX/rev.json" 2>&1 || true)
check policy_only_with_agent_view python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="failed" and "start --agent" in o["reason"]' "$out"
set +e; out=$(cd "$WORK" && "$CLI" start --agent --policy "$BOX/missing.json" 2>&1); rc=$?; set -e
check missing_policy_file_rejected sh -c 'test "$2" -ne 0 && ! printf "%s" "$1" | grep -q "^# Cord PLG"' _ "$out" "$rc"
check renderer_has_no_hardcoded_budget sh -c '! grep -q "BUDGET=8192" "$1"' _ "$ROOT/rust/src/projection.rs"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
