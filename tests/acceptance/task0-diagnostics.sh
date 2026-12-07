#!/bin/sh
# Task 0 diagnostics: black-box coverage for report recognition and evidence
# validity observations. Session events below are synthetic fixtures so the
# denominator, workspace scope, and --days window are deterministic; current
# projection rows are produced by the product renderer itself.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/task0-diagnostics.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; OTHER="$BOX/other"
mkdir -p "$PREFIX/home" "$WORK" "$OTHER"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=task0-diagnostics\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"

for d in "$WORK" "$OTHER"; do
  git -C "$d" init -q
  git -C "$d" config user.email x@y
  git -C "$d" config user.name x
  printf 'fixture\n' >"$d/f"
  git -C "$d" add f
  git -C "$d" commit -qm base
done
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
O=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$OTHER")

ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
stats() { (cd "$WORK" && "$CLI" --json memory stats "$@"); }

# Empty input distinguishes "not observed" from a measured zero. The report
# grammar digest identifies exactly which current rules did the classification.
empty=$(stats)
check empty_rates_are_null J "$empty" 'd=o["diagnostics_here"];assert d["bash_calls"]==0 and d["report_recognized_bash_calls"]==0 and d["report_recognition_rate"] is None;assert d["fresh_evidence_ref_observations"] is None and d["projection_reads_measured"]==0 and d["projection_reads_unmeasured"]==0'
expected_rules_sha=$(python3 -c 'import hashlib,sys;print("sha256:"+hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$PREFIX/bin/verifiers/v1.json")
check report_rules_digest J "$empty" 'assert o["diagnostics"]["report_rules_sha256"]==sys.argv[3]' "$expected_rules_sha"

# An unavailable grammar makes both the numerator and rate unavailable rather
# than silently reporting zero coverage.
mv "$PREFIX/bin/verifiers/v1.json" "$BOX/v1.json"
no_rules=$(stats)
check unavailable_rules_are_null J "$no_rules" 'd=o["diagnostics_here"];assert d["bash_calls"]==0 and d["report_recognized_bash_calls"] is None and d["report_recognition_rate"] is None and d["report_rules_sha256"] is None'
mv "$BOX/v1.json" "$PREFIX/bin/verifiers/v1.json"

# A present but corrupt grammar is unknown, with an explicit classifier error.
cp "$PREFIX/bin/verifiers/v1.json" "$BOX/v1.json"
printf '{broken\n' >"$PREFIX/bin/verifiers/v1.json"
bad_rules=$(stats)
check corrupt_rules_are_unknown J "$bad_rules" 'd=o["diagnostics"];assert d["report_recognized_bash_calls"] is None and d["report_rules_sha256"] is None and d["report_classification_error"]'
mv "$BOX/v1.json" "$PREFIX/bin/verifiers/v1.json"

# Exercise the real renderer: one known list has a fresh ref and a bad hash;
# the next known list is empty and must still be measured as {}.
ZERO_SHA=sha256:$(printf '0%.0s' $(seq 1 64))
printf '{"objective":"task0","constraints":[],"stage":"fixture","unresolved":[],"evidenceRefs":[{"locator":"f"},{"locator":"f","sha256":"%s"}],"next":"render"}' "$ZERO_SHA" \
  | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
(cd "$WORK" && "$CLI" start --agent >/dev/null)
printf '{"objective":"task0","constraints":[],"stage":"fixture","unresolved":[],"evidenceRefs":[],"next":"render empty"}' \
  | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
(cd "$WORK" && "$CLI" start --agent >/dev/null)

# A second workspace makes global and diagnostics_here observably different.
printf '{"objective":"task0-other","constraints":[],"stage":"fixture","unresolved":[],"evidenceRefs":[{"locator":"f"}],"next":"render"}' \
  | (cd "$OTHER" && "$CLI" --json memory save >/dev/null)
(cd "$OTHER" && "$CLI" start --agent >/dev/null)

LEDGER="$PREFIX/ledger/projections.jsonl"
check renderer_counts_fresh_and_invalid python3 - "$LEDGER" "$W" <<'PY'
import json,sys
rows=[json.loads(line) for line in open(sys.argv[1],encoding="utf-8")]
counts=[r.get("evidence_validity_counts") for r in rows
        if r.get("kind")=="projection" and r.get("workspace")==sys.argv[2]
        and r.get("result")=="ready" and r.get("mode")=="resume"]
assert {"fresh":1,"invalid":1} in counts
assert {} in counts
PY

# Direct fixtures are intentionally synthetic. Events use their own ts because
# --days applies to event time, not session start time. The legacy projection
# lacks evidence_validity_counts and therefore must be unmeasured, not zero.
NOW=$(python3 -c 'import time;print(time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime()))')
OLD=$(python3 -c 'import time;print(time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime(time.time()-10*86400)))')
python3 - "$PREFIX" "$W" "$O" "$NOW" "$OLD" <<'PY'
import json,os,sys
prefix,work,other,now,old=sys.argv[1:]

def write_session(sid, workspace, events):
    d=os.path.join(prefix,"sessions",sid)
    os.makedirs(d,exist_ok=True)
    meta={"schema":"cord-plg-session/v1","session_id":sid,"host":"synthetic-fixture",
          "workspace":workspace,"started":now,"source":"task0-diagnostics-synthetic","events":len(events)}
    with open(os.path.join(d,"meta.json"),"w",encoding="utf-8") as f:
        json.dump(meta,f,separators=(",",":"))
    with open(os.path.join(d,"events.jsonl"),"w",encoding="utf-8") as f:
        for event in events:
            f.write(json.dumps(event,separators=(",",":"))+"\n")

report="Ran 1 test in 0.01s\n\nOK\n"
work_events=[
    {"ts":now,"kind":"tool","name":"Bash","command":"tests-pass","exit_code":0,"output_tail":report},
    {"ts":now,"kind":"tool","name":"Bash","command":"tests-fail","exit_code":1,"output_tail":"Ran 1 test in 0.01s\n\nFAILED (failures=1)\n"},
    {"ts":now,"kind":"tool","name":"Bash","command":"plain-command","exit_code":0,"output_tail":"done\n"},
    {"ts":now,"kind":"tool","name":"Bash","command":"missing-exit","output_tail":report},
    {"ts":now,"kind":"tool","name":"Read","command":"not-a-bash-call","exit_code":0,"output_tail":report},
    {"ts":old,"kind":"tool","name":"Bash","command":"old-tests","exit_code":0,"output_tail":report},
]
other_events=[
    {"ts":now,"kind":"tool","name":"Bash","command":"other-tests","exit_code":0,"output_tail":report},
]
write_session("synthetic-work",work,work_events)
write_session("synthetic-other",other,other_events)

with open(os.path.join(prefix,"ledger","projections.jsonl"),"a",encoding="utf-8") as f:
    f.write(json.dumps({"ts":now,"kind":"projection","trigger":"synthetic-legacy-fixture",
                        "result":"ready","mode":"resume","workspace":work},separators=(",",":"))+"\n")
    f.write(json.dumps({"ts":old,"kind":"projection","trigger":"synthetic-old-fixture",
                        "result":"ready","mode":"resume","workspace":work,
                        "evidence_validity_counts":{"fresh":99}},separators=(",",":"))+"\n")
PY

all_stats=$(stats)
recent=$(stats 1)

# Success and failure reports both count. An unrelated Bash call and a report
# without an exit code remain in the denominator but not the numerator; Read is
# excluded. Global includes the second workspace while diagnostics_here does not.
check all_time_report_scope J "$all_stats" 'g=o["diagnostics"];h=o["diagnostics_here"];assert (g["bash_calls"],g["report_recognized_bash_calls"])==(6,4);assert (h["bash_calls"],h["report_recognized_bash_calls"])==(5,3);assert g["report_recognition_rate"]==round(4/6,4) and h["report_recognition_rate"]==round(3/5,4);assert g["session_read_errors"]==0 and h["session_read_errors"]==0;assert g["session_inventory_errors"]==0 and h["session_inventory_errors"]==0;assert g["session_observations_complete"] is True and h["session_observations_complete"] is True'
check days_uses_event_timestamp J "$recent" 'g=o["diagnostics"];h=o["diagnostics_here"];assert (g["bash_calls"],g["report_recognized_bash_calls"])==(5,3);assert (h["bash_calls"],h["report_recognized_bash_calls"])==(4,2);assert h["report_recognition_rate"]==0.5'

# Current rows are measured, including the known empty list. The legacy row is
# unmeasured and cannot turn the fresh observation into a false zero. The old
# synthetic count is excluded from the one-day view.
check recent_projection_observations J "$recent" 'g=o["diagnostics"];h=o["diagnostics_here"];assert (h["projection_reads_measured"],h["projection_reads_unmeasured"])==(2,1);assert h["fresh_evidence_ref_observations"]==1;assert g["projection_reads_measured"]==3 and g["projection_reads_unmeasured"]==1 and g["fresh_evidence_ref_observations"]==2'
check all_time_old_projection_visible J "$all_stats" 'h=o["diagnostics_here"];assert h["fresh_evidence_ref_observations"]==100 and h["projection_reads_measured"]==3 and h["projection_reads_unmeasured"]==1'
check definitions_state_limits J "$recent" 'd=o["diagnostics_here"]["definition"];assert "all recorded Bash tool events" in d and "incomplete session reads or inventory suppress the rate" in d and "not unique refs or avoided executions" in d and "historical rows without counts are unmeasured" in d'

# Incomplete observations must never publish a deceptively precise rate. One
# malformed JSON line and one structurally malformed Bash event are attributable
# to WORK; corrupt and missing metadata have no trustworthy workspace, so both
# inventory errors affect global and here.
mkdir -p "$PREFIX/sessions/synthetic-corrupt-meta" "$PREFIX/sessions/synthetic-missing-meta"
printf '{corrupt synthetic metadata\n' >"$PREFIX/sessions/synthetic-corrupt-meta/meta.json"
printf '{synthetic malformed event\n' >>"$PREFIX/sessions/synthetic-work/events.jsonl"
printf '{"ts":"%s","kind":"tool","name":"Bash","command":{"not":"text"},"exit_code":0,"output_tail":{"not":"text"}}\n' "$NOW" >>"$PREFIX/sessions/synthetic-work/events.jsonl"
incomplete=$(stats)
check malformed_structured_event_returns_json J "$incomplete" 'assert o["command"]=="memory_stats" and o["result"]=="pass";g=o["diagnostics"];h=o["diagnostics_here"];assert (g["bash_calls"],g["report_recognized_bash_calls"])==(7,4) and (h["bash_calls"],h["report_recognized_bash_calls"])==(6,3)'
check incomplete_sessions_suppress_rates J "$incomplete" 'g=o["diagnostics"];h=o["diagnostics_here"];assert g["report_recognition_rate"] is None and h["report_recognition_rate"] is None;assert g["session_observations_complete"] is False and h["session_observations_complete"] is False'
check unknown_workspace_inventory_affects_both J "$incomplete" 'g=o["diagnostics"];h=o["diagnostics_here"];assert g["session_inventory_errors"]==2 and h["session_inventory_errors"]==2;assert g["session_read_errors"]==4 and h["session_read_errors"]==4'

# Canonical native semantics: reuse and unattributed reports are observations,
# not fresh executions. They stay in the Bash denominator, never its numerator.
python3 - "$PREFIX" "$NOW" <<'PY'
import json,os,sys
path=os.path.join(sys.argv[1],"sessions","synthetic-work","events.jsonl")
event=dict(ts=sys.argv[2],kind="tool",name="Bash",command="native-check",exit_code=0,
           output_tail="Ran 1 test in 0.01s\n\nOK\n",verified_by="cord",duration_ms=1,
           work_id="work-"+"a"*32)
native=dict(schema="cord-verification/v1",source="cord_mcp",attribution="explicit",
            observation_id="execution-1",execution_id="execution-1",receipt_duration_ms=1)
with open(path,"a",encoding="utf-8") as f:
    for role in ("execution","reuse"):
        f.write(json.dumps(dict(event,cord_verification=dict(native,role=role)))+"\n")
    f.write(json.dumps(dict(event,attribution="unassigned"))+"\n")
PY
canonical=$(stats)
check canonical_execution_only J "$canonical" 'g=o["diagnostics"];h=o["diagnostics_here"];assert (g["bash_calls"],g["report_recognized_bash_calls"])==(10,5);assert (h["bash_calls"],h["report_recognized_bash_calls"])==(9,4)'

# S3: management requires its native store reader too. A missing runtime
# cannot bring either the retired Python store or classifier back.
mv "$PREFIX/bin/cord-plg-bootstrap" "$BOX/bootstrap"
missing_native_rc=0
missing_native=$(stats) || missing_native_rc=$?
check missing_native_refused test "$missing_native_rc" -ne 0
check no_python_fallback J "$missing_native" 'assert o["command"]=="memory_stats" and o["result"]=="failed" and o["reason"]=="native_bootstrap_unavailable" and "diagnostics" not in o'
mv "$BOX/bootstrap" "$PREFIX/bin/cord-plg-bootstrap"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
