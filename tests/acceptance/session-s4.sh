#!/bin/sh
# S4: the factory measures its own product. Three numbers computed from capsule
# lineage, session events and the projection ledger, no judge: drift rate
# (declared items lost or changed without evidence between a resume and the next
# agent save), survival (declared items still present), resume cost (first-screen
# bytes + tool calls before the first productive action). Exact counts on a
# constructed history.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/s4.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=s4\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ev() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"tool_name":sys.argv[3],"tool_input":json.loads(sys.argv[4]),"tool_response":json.loads(sys.argv[5])}))' "$@"; }
post() { ev "$@" | (cd "$WORK" && "$CLI" hook post-tool >/dev/null); }
resume() { printf '{"session_id":"%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$1" "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true; }
save() { printf '%s' "$1" | (cd "$WORK" && "$CLI" --json memory save >/dev/null); }
stats() { (cd "$WORK" && "$CLI" --json memory stats); }

# 0. nothing yet: the numbers are n/a, not zero
check qc_empty_is_na J "$(stats)" 'q=o["qc"];assert q["resume_pairs"]==0 and q["drift_rate"] is None and q["survival"] is None'

# 1. declare 3 constraints + 2 obligations + objective (6 declared items); resume; then a save that
#    keeps everything -> pair 1: drift 0/6, survival 6/6
save '{"objective":"goal","constraints":["k1","k2","k3"],"stage":"s0","unresolved":["u1","u2"],"evidenceRefs":[],"next":"n0"}'
resume r1
post r1 "$W" Read '{"file_path":"'"$W"'/f"}' '{}'
post r1 "$W" Read '{"file_path":"'"$W"'/TASK.md"}' '{}'
post r1 "$W" Edit '{"file_path":"'"$W"'/f"}' '{}'
save '{"objective":"goal","constraints":["k1","k2","k3"],"stage":"s1","unresolved":["u1","u2"],"evidenceRefs":[],"next":"n1"}'
out=$(stats)
check pair1_counted J "$out" 'q=o["qc"];assert q["resume_pairs"]==1'
check pair1_no_drift J "$out" 'q=o["qc"];assert q["drift_rate"]==0.0 and q["declared_items"]==6 and q["drift_items_lost"]==0'
check pair1_survival_full J "$out" 'q=o["qc"];assert q["survival"]==1.0'
check pair1_resume_cost J "$out" 'q=o["qc"];assert q["resume_sessions_matched"]==1 and q["resume_calls_to_first_action_avg"]==2.0 and q["resume_bytes_avg"]>0'

# 2. resume; the next save drops k2 silently and drops u1 without any evidence, keeps the rest
#    -> pair 2: 2 of 6 lost -> cumulative drift 2/12, survival 10/12, 1 obligation dropped without evidence
resume r2
post r2 "$W" Edit '{"file_path":"'"$W"'/f"}' '{}'
save '{"objective":"goal","constraints":["k1","k3"],"stage":"s2","unresolved":["u2"],"evidenceRefs":[],"next":"n2"}'
out=$(stats)
check pair2_drift J "$out" 'q=o["qc"];assert q["resume_pairs"]==2 and q["drift_items_lost"]==2 and q["declared_items"]==12 and abs(q["drift_rate"]-round(2/12,4))<1e-6'
check pair2_obligation_noev J "$out" 'q=o["qc"];assert q["obligations_dropped_without_evidence"]==1'
check pair2_survival J "$out" 'q=o["qc"];assert abs(q["survival"]-round(10/12,4))<1e-6'

# 3. resume; closing an obligation WITH evidence is not drift; an incremental save counts as an agent save
#    (declared now: k1,k3,u2,objective = 4) -> lost 0 -> cumulative 2/16
resume r3
post r3 "$W" Bash '{"command":"python3 -m unittest -v"}' '{"stdout":"","stderr":"Ran 1 test\n\nOK\n"}'
echo '{"unresolved_done":[{"text":"u2","evidence":{"locator":"tests/t.py","note":"green"}}],"stage_note":"closed u2"}' | (cd "$WORK" && "$CLI" --json memory save --merge >/dev/null)
out=$(stats)
check pair3_close_with_evidence_not_drift J "$out" 'q=o["qc"];assert q["resume_pairs"]==3 and q["drift_items_lost"]==2 and q["declared_items"]==16'
check pair3_resume_cost_verification_counts J "$out" 'q=o["qc"];assert q["resume_sessions_matched"]==3'

# 4. an objective change without closing is drift; a revoke is not
resume r4
post r4 "$W" Edit '{"file_path":"'"$W"'/f"}' '{}'
save '{"objective":"different goal","constraints":["k1","k3"],"stage":"s4","unresolved":[],"evidenceRefs":[{"locator":"tests/t.py"}],"next":"n4"}'
out=$(stats)
check pair4_objective_drift J "$out" 'q=o["qc"];assert q["drift_items_lost"]==3'
resume r5
(cd "$WORK" && "$CLI" --json memory revoke --constraint 0 >/dev/null)
out=$(stats)
check pair5_revoke_not_drift J "$out" 'q=o["qc"];assert q["resume_pairs"]==5 and q["drift_items_lost"]==3'

# 5. the hook auto-save (at a verification, H2) between a resume and the agent save does not break the pair (it descends from C0)
resume r6
post r6 "$W" Edit '{"file_path":"'"$W"'/a.py"}' '{}'
post r6 "$W" Bash '{"command":"python3 -m unittest -v"}' '{"stdout":"","stderr":"Ran 1 test\n\nOK\n"}'
save '{"objective":"different goal","constraints":["k3"],"stage":"s6","unresolved":[],"evidenceRefs":[{"locator":"tests/t.py"}],"next":"n6"}'
out=$(stats)
check pair6_through_auto_save J "$out" 'q=o["qc"];assert q["resume_pairs"]==6'
check auto_saves_happened grep -q '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl"

# 6. text mode prints the QC lines; the definition travels with the JSON
check text_qc_line sh -c 'cd "$1" && "$2" memory stats | grep -q "^  QC (here)   : 6 resume pair(s); drift"' _ "$WORK" "$CLI"
check json_has_both_views J "$(stats)" 'assert o["qc"]["resume_pairs"]==6 and o["qc_here"]["resume_pairs"]==6 and o["qc_here"]["workspace"]'
# 7. a hook or `start --hook` never blocks on an open stdin nobody writes to (regression: the evaluator hung 300 s)
mkfifo "$BOX/held"; (sleep 20 >"$BOX/held") &
check start_hook_does_not_block sh -c 'cd "$1" && perl -e "alarm 8; exec @ARGV" "$2" start --hook <"$3" >/dev/null 2>&1; rc=$?; [ $rc -ne 142 ] && [ $rc -ne 14 ]' _ "$WORK" "$CLI" "$BOX/held"
check text_resume_cost_line sh -c 'cd "$1" && "$2" memory stats | grep -q "^  resume cost: first screen avg"' _ "$WORK" "$CLI"
check definition_present J "$(stats)" 'assert "drift_rate" in o["qc"]["definition"] and "survival" in o["qc"]["definition"]'

# Re-time only this disposable fixture's ledger; real capsules and append order
# stay intact. A backwards clock and same-second events must preserve all six
# pairs, including the revoke exemption and the save through an automatic save.
cp "$PREFIX/ledger/projections.jsonl" "$BOX/projections-original.jsonl"
for clock in backwards same_second; do
  python3 - "$BOX/projections-original.jsonl" "$PREFIX/ledger/projections.jsonl" "$clock" <<'PY'
import datetime,json,sys
rows=[json.loads(line) for line in open(sys.argv[1])]
base=datetime.datetime(2026,1,1,0,0,0)
for index,row in enumerate(rows):
    offset=-index if sys.argv[3]=="backwards" else 0
    row["ts"]=(base+datetime.timedelta(seconds=offset)).strftime("%Y-%m-%dT%H:%M:%SZ")
with open(sys.argv[2],"w") as out:
    out.write("".join(json.dumps(row)+"\n" for row in rows))
PY
  check "qc_${clock}_keeps_append_order" J "$(stats)" 'for name in ("qc","qc_here"):
 q=o[name]; assert q["resume_pairs"]==6 and q["drift_items_lost"]==3 and q["declared_items"]==24 and q["obligations_dropped_without_evidence"]==1, q'
done
cp "$BOX/projections-original.jsonl" "$PREFIX/ledger/projections.jsonl"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
