#!/bin/sh
# Projection ledger (E14): append-only record of what the product gave and what
# followed. Pointers and tags only, never field text; never changes a result.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-ledger.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; NOGIT="$BOX/nogit"
mkdir -p "$PREFIX/home" "$WORK" "$NOGIT"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email t@e.invalid; git -C "$WORK" config user.name T
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
LEDGER="$PREFIX/ledger/projections.jsonl"
ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
nrec() { [ -f "$LEDGER" ] && wc -l <"$LEDGER" | tr -d ' ' || echo 0; }
rec() { python3 -c 'import json,sys; rows=[json.loads(l) for l in open(sys.argv[1])]; print(json.dumps(rows[int(sys.argv[2])]))' "$LEDGER" "$1"; }

# nothing before any capsule; non-git directory logs nothing
(cd "$NOGIT" && "$CLI" start --hook) >/dev/null 2>&1 || true
check nogit_logs_nothing test "$(nrec)" = 0

# checkpoint create -> one checkpoint record with counts, no field text
printf '%s' '{"objective":"ship the parser","constraints":["one object"],"stage":"half","unresolved":["tests red","docs"],"evidenceRefs":[],"next":"fix tests"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/c1.json"
check checkpoint_logged test "$(nrec)" = 1
check checkpoint_record_shape python3 - "$(rec 0)" <<'PY'
import json,sys; r=json.loads(sys.argv[1])
assert r["kind"]=="checkpoint" and r["origin"]=="checkpoint_create" and r["lineage"]=="independent"
assert r["fields"]["unresolved"]==2 and r["fields"]["constraints"]==1 and r["fields"]["known"]==6 and "ts" in r
PY
check ledger_has_no_field_text sh -c '! grep -q "ship the parser\|tests red\|fix tests" "$1"' _ "$LEDGER"
check ledger_private_mode test "$(python3 -c 'import os,stat,sys; print(oct(stat.S_IMODE(os.stat(sys.argv[1]).st_mode)))' "$LEDGER")" = 0o600

# projections: hook and agent triggers, validity, sections
(cd "$WORK" && "$CLI" start --hook) >/dev/null
(cd "$WORK" && "$CLI" start --agent) >/dev/null
check two_projections_logged test "$(nrec)" = 3
check hook_trigger_recorded python3 - "$(rec 1)" <<'PY'
import json,sys; r=json.loads(sys.argv[1])
assert r["kind"]=="projection" and r["trigger"]=="hook" and r["result"]=="ready" and r["mode"]=="resume"
assert r["validity"]=={"objective":"fresh","constraints":"fresh","unresolved":"fresh","stage":"fresh","evidenceRefs":"fresh","next":"fresh"}
assert "unresolved" in r["sections_given"] and r["sections_omitted"]==[] and 0<r["bytes"]<=r["budget"]==8192
assert r["capsule_sha256"].startswith("sha256:") and r["policy"]=="v0" and r["basis"]=="git"
PY
check agent_trigger_recorded python3 -c 'import json,sys; r=json.loads(sys.argv[1]); assert r["trigger"]=="agent"' "$(rec 2)"
# L8-2: every row names the renderer that produced it (replays compare only within one)
check projection_records_renderer python3 - "$ROOT/rust/src/projection.rs" "$(rec 1)" "$(rec 2)" <<'PYRENDERER'
import json,re,sys
from pathlib import Path
version=re.search(r'pub const RENDERER: &str = "([^"]+)";', Path(sys.argv[1]).read_text()).group(1)
assert all(json.loads(a)["renderer"]==version for a in sys.argv[2:])
PYRENDERER
# L8-1a: the row keeps what the renderer was given (replayable), never the capsule's text
check projection_records_render_inputs python3 -c 'import json,sys; r=json.loads(sys.argv[1]); i=r["inputs"]; assert set(i)=={"start","facts","touched_changed","elsewhere_changed","evidence_observations","workflow_lines","evidence_lines","decision_lines","decision_summary_lines","obligation_sources","field_basis_moved","structure_review","now_identity","structure_undeclared","project","confirm_task"},i; assert i["project"]["status"]=="unlinked",i; assert isinstance(i["structure_undeclared"],list),i; assert i["start"]["mode"]=="resume" and i["start"]["continuation"]["capsule_sha256"]==r["capsule_sha256"] and "summary" not in i["start"]["continuation"],i["start"]' "$(rec 2)"
check projection_inputs_have_no_field_text sh -c '! grep -q "ship the parser\|tests red\|fix tests\|one object" "$1"' _ "$LEDGER"

# memory revoke -> checkpoint record with origin and delta
(cd "$WORK" && "$CLI" memory revoke --unresolved 0) >/dev/null
check revoke_logged_with_delta python3 - "$(rec 3)" <<'PY'
import json,sys; r=json.loads(sys.argv[1])
assert r["kind"]=="checkpoint" and r["origin"]=="memory_revoke" and r["lineage"]=="resume"
assert r["delta"]["unresolved"]==-1 and r["delta"]["stage_moved"] is False and r["delta"]["head_moved"] is False
# outcome label for E16: one obligation closed, no evidence came with it (a revoke drops it on purpose)
assert r["delta"]["obligations_closed"]==1 and r["delta"]["evidence_added"]==0 and r["delta"]["closed_without_evidence"] is True
PY
check ledger_delta_has_no_obligation_text sh -c '! grep -q "tests red\|fix tests" "$1"' _ "$LEDGER"

# code moves forward -> a resume (M2 ⓪), logged with stale tags and the selected capsule
printf 'y\n' >>"$WORK/f"; git -C "$WORK" commit -qam move
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/drift.md" 2>&1; d_ec=$?
set -e
check forward_is_resume test "$d_ec" -eq 0
check forward_logged python3 - "$(rec 4)" <<'PY'
import json,sys; r=json.loads(sys.argv[1])
assert r["result"]=="ready" and r["mode"]=="resume" and r["code_changed"] is True
assert r["validity"]["stage"]=="stale" and r["validity"]["unresolved"]=="fresh" and r["capsule_sha256"].startswith("sha256:")
PY
# a rewind behind the saved head continues (combined plan G), logged as a resume
# whose stage from the saved basis is not current
printf '{"objective":"o","constraints":[],"stage":"s","unresolved":["u"],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
git -C "$WORK" reset -q --hard HEAD~1
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/rewind.md" 2>&1; rw_ec=$?
set -e
check rewind_resumes test "$rw_ec" -eq 0
check rewind_logged python3 - "$(rec 6)" <<'PY'
import json,sys; r=json.loads(sys.argv[1])
assert r["result"]=="ready" and r["mode"]=="resume"
assert r["validity"]["stage"] in ("stale","needs_review")
PY
git -C "$WORK" reset -q --hard 'HEAD@{1}'
printf '{"objective":"o","constraints":[],"stage":"s","unresolved":["u"],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)

# memory ls shows last read
(cd "$WORK" && "$CLI" memory ls) >"$BOX/ls.out"
check ls_shows_last_read grep -q 'last read 20' "$BOX/ls.out"
(cd "$WORK" && "$CLI" --json memory ls) >"$BOX/ls.json"
check ls_json_last_read python3 -c 'import json,sys; w=json.load(open(sys.argv[1]))["workspaces"][0]; assert w["last_read"]' "$BOX/ls.json"

# memory stats: the online half of E16 — counts and rates from this ledger, no text
(cd "$WORK" && "$CLI" --json memory stats) >"$BOX/stats.json"
check stats_json_shape python3 - "$BOX/stats.json" <<'PY'
import json,sys; s=json.load(open(sys.argv[1]))
assert s["command"]=="memory_stats" and s["result"]=="pass" and s["records"]>=5
assert s["sessions"]["projections"]>=3 and s["sessions"]["by_trigger"].get("hook")==1 and s["sessions"]["drift_failures"]==0 and s["sessions"]["resumed"]>=2
assert s["first_screen"]["bytes_avg"] and s["first_screen"]["budget"]==8192
assert s["validity_on_read"]["stage_stale"]>=1 and s["validity_on_read"]["stage_fresh"]>=2
assert s["saves"]["total"]>=2 and s["saves"]["by_origin"].get("memory_revoke")==1 and s["saves"]["obligations_closed"]>=1
assert "model tier" in s["not_measured"][0] and "qc" in s and "qc_here" in s
PY
check stats_has_no_field_text sh -c '! grep -q "ship the parser\|tests red\|fix tests" "$1"' _ "$BOX/stats.json"
(cd "$WORK" && "$CLI" memory stats 7) >"$BOX/stats.txt"
check stats_text_window grep -q '^memory stats (last 7 days)' "$BOX/stats.txt"
check stats_text_lines sh -c 'grep -q "^  sessions" "$1" && grep -q "^  first screen" "$1" && grep -q "^  saves" "$1"' _ "$BOX/stats.txt"
out=$(cd "$WORK" && "$CLI" --json memory stats abc 2>&1 || true)
check stats_rejects_non_number python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="failed"' "$out"
# a phase refusal is recorded on the checkpoint record and counted
printf '{"objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save --phase frame) >/dev/null 2>&1
printf '{"objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save --phase finish) >/dev/null 2>&1
check ledger_records_phase_refusal sh -c 'grep -q "\"refused\":\"phase_skip\"" "$1"' _ "$LEDGER"
(cd "$WORK" && "$CLI" --json memory stats) >"$BOX/stats2.json"
check stats_counts_refusals python3 -c 'import json,sys;s=json.load(open(sys.argv[1]));assert s["saves"]["phase_refusals"]==1 and s["saves"]["with_workflow"]==2' "$BOX/stats2.json"

# unwritable ledger never breaks a command
chmod 400 "$LEDGER"; chmod 500 "$PREFIX/ledger"
N=$(nrec)
(cd "$WORK" && "$CLI" memory ls) >"$BOX/ls2.out" 2>&1; l_ec=$?
printf 'z\n' >>"$WORK/f"; git -C "$WORK" commit -qam more
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/ro.md" 2>&1; ro_ec=$?
set -e
chmod 700 "$PREFIX/ledger"; chmod 600 "$LEDGER"
check readonly_ledger_projection_still_renders grep -q '^# Cord PLG handoff projection' "$BOX/ro.md"
check readonly_ledger_appends_nothing test "$(nrec)" = "$N"
check readonly_ledger_exit_is_products_own test "$ro_ec" -eq 0

# append-only: earlier records unchanged after later writes
check first_record_unchanged python3 - "$(rec 0)" <<'PY'
import json,sys; r=json.loads(sys.argv[1]); assert r["kind"]=="checkpoint" and r["lineage"]=="independent"
PY
# export: one anonymised file, paths hashed, refuses to overwrite, json one object
(cd "$WORK" && "$CLI" memory export "$BOX/export.json") >"$BOX/exp.out" 2>&1
check export_written test -s "$BOX/export.json"
check export_anonymised python3 - "$BOX/export.json" "$WORK" <<'PY'
import json,sys
raw=open(sys.argv[1]).read(); d=json.loads(raw)
assert d["kind"]=="cord-plg-ledger-export" and len(d["records"])>=5 and len(d["selections"])==1
assert sys.argv[2] not in raw and all(r["workspace"].startswith("ws:") for r in d["records"] if r.get("workspace"))
assert "ship the parser" not in raw
assert all("inputs" not in r for r in d["records"])
PY
set +e
(cd "$WORK" && "$CLI" memory export "$BOX/export.json") >"$BOX/exp2.out" 2>&1; e_ec=$?
set -e
check export_refuses_overwrite test "$e_ec" -ne 0
(cd "$WORK" && "$CLI" --json memory export "$BOX/export2.json") >"$BOX/exp3.json"
check export_json_one_object test "$(wc -l <"$BOX/exp3.json" | tr -d ' ')" = 1
check ledger_names_no_host sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$ROOT/bin/lib/plg-ledger.sh"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
