#!/bin/sh
# cord-experience/v1 (docs/contracts/experience-v1.md): a session recorded by
# the real hooks — fail → edit → pass → read → pass again — exports as one
# trajectory with the hooks' own verification classification, the cost, a
# redundant re-run (only a read between), fail_to_pass, and default redaction
# (no paths, no command text, no output text); --with-text keeps commands only.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/experience.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work-SECRETPATH"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=exp\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
hook() { printf '%s' "$2" | (cd "$WORK" && "$CLI" hook "$1") >/dev/null 2>&1 || true; }
TEST='python3 -m unittest secret_module'

printf '{"session_id":"exp-1","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
hook post-tool "$(printf '{"session_id":"exp-1","cwd":"%s","hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":"%s"},"error":"Exit code 1\\nRan 2 tests in 0.01s\\n\\nFAILED (failures=1)\\n"}' "$W" "$TEST")"
hook post-tool "$(printf '{"session_id":"exp-1","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/f"}}' "$W" "$W")"
hook post-tool "$(printf '{"session_id":"exp-1","cwd":"%s","tool_name":"Bash","tool_input":{"command":"%s"},"tool_response":{"stdout":"","stderr":"Ran 2 tests in 0.01s\\n\\nOK\\n"}}' "$W" "$TEST")"
hook post-tool "$(printf '{"session_id":"exp-1","cwd":"%s","tool_name":"Read","tool_input":{"file_path":"%s/f"}}' "$W" "$W")"
hook post-tool "$(printf '{"session_id":"exp-1","cwd":"%s","tool_name":"Bash","tool_input":{"command":"%s"},"tool_response":{"stdout":"","stderr":"Ran 2 tests in 0.01s\\n\\nOK\\n"}}' "$W" "$TEST")"

OUT="$BOX/exp.jsonl"
(cd "$WORK" && "$CLI" --json memory export --experience "$OUT") >"$BOX/export.json" 2>"$BOX/export.err"
check export_reports_pass python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="pass" and o["trajectories"]==1 and o["redaction"]=="default",o' "$BOX/export.json"
check record_shape python3 - "$OUT" <<'PY'
import json,sys
lines=[json.loads(l) for l in open(sys.argv[1])]
assert len(lines)==1
r=lines[0]
assert r["schema"]=="cord-experience/v1" and r["mode"]=="local" and r["trajectory_id"].startswith("tr:")
assert r["source"]["workspace"].startswith("ws:")
for k in ("steps","outcome","cost","provenance"): assert k in r, k
# Cord never scores: no score or reward is invented locally (external is null).
text=json.dumps(r)
assert '"score"' not in text and '"reward"' not in text and r["outcome"]["external"] is None
PY
check verifications_classified_like_the_hooks python3 - "$OUT" <<'PY'
import json,sys
r=json.loads(open(sys.argv[1]).readline())
v=[s for s in r["steps"] if s["kind"]=="verification"]
assert [s["verification"]["outcome"] for s in v]==["fail","pass","pass"], v
assert r["outcome"]=={"verifications":3,"final_verification":"pass","fail_to_pass":True,"external":None}, r["outcome"]
PY
check records_validate_against_v1_schema python3 "$ROOT/tests/acceptance/lib/minischema.py" "$ROOT/docs/contracts/experience-v1.schema.json" "$OUT"
check timing_schema_legacy_partial_and_rejections python3 - "$ROOT" "$OUT" <<'PY_SCHEMA'
import copy,json,sys
from pathlib import Path
sys.path.insert(0,str(Path(sys.argv[1])/"tests/acceptance/lib"))
from minischema import errors
schema=json.loads((Path(sys.argv[1])/"docs/contracts/experience-v1.schema.json").read_text())
record=json.loads(Path(sys.argv[2]).read_text().splitlines()[0])
fields={f"{kind}_{status}_{unit}" for kind in ("verification","unclassified_command")
        for status in ("complete","partial","unknown") for unit in ("time_ms","calls")}
fields.update(("verification_time_ms","unclassified_command_time_ms","verification_unknown_time_runs",
               "unclassified_command_unknown_time_calls","unclassified_command_calls","timing_scope"))
assert fields<=record["cost"].keys(),record["cost"]
assert not errors(record,schema,schema)
legacy=copy.deepcopy(record)
for key in fields: legacy["cost"].pop(key)
for step in legacy["steps"]:
    step.pop("duration_status",None);step.pop("background_task_id",None)
assert not errors(legacy,schema,schema),"old v1 must remain readable"
# Schema consumer fixture only: this does not establish real background timing.
partial=copy.deepcopy(record)
partial["steps"][0].update(duration_status="partial",duration_ms=350,background_task_id="fixture-background")
partial["cost"].update(verification_partial_time_ms=350,verification_partial_calls=1,
                       verification_unknown_time_ms=None)
assert not errors(partial,schema,schema)
for path,value in ((["cost","unexpected"],0),(["steps",0,"unexpected"],0),
                   (["cost","verification_complete_time_ms"],-1),
                   (["steps",0,"duration_status"],"finished"),(["steps",0,"background_task_id"],17)):
    broken=copy.deepcopy(partial);node=broken
    for key in path[:-1]: node=node[key]
    node[path[-1]]=value
    assert errors(broken,schema,schema),path
PY_SCHEMA
python3 -c 'import json,sys;r=json.loads(open(sys.argv[1]).readline());del r["cost"]["tool_calls"];r["steps"][0]["kind"]="guess";open(sys.argv[2],"w").write(json.dumps(r)+"\n")' "$OUT" "$BOX/broken.jsonl"
check schema_rejects_a_broken_record sh -c '! python3 "$1" "$2" "$3"' _ "$ROOT/tests/acceptance/lib/minischema.py" "$ROOT/docs/contracts/experience-v1.schema.json" "$BOX/broken.jsonl"
check redundant_rerun_counted python3 - "$OUT" <<'PY'
import json,sys
c=json.loads(open(sys.argv[1]).readline())["cost"]
assert c["redundant_verifications"]==1 and c["possibly_redundant_verifications"]==1 and c["verification_runs"]==3, c
PY
check default_export_has_no_paths_or_commands sh -c '! grep -q -e SECRETPATH -e secret_module -e "Ran 2 tests" "$1"' _ "$OUT"
OUT2="$BOX/exp-text.jsonl"
(cd "$WORK" && "$CLI" --json memory export --experience --with-text "$OUT2") >/dev/null 2>&1
check with_text_keeps_commands_not_output_or_paths sh -c 'grep -q secret_module "$1" && ! grep -q -e "Ran 2 tests" -e SECRETPATH "$1"' _ "$OUT2"
check refuses_to_overwrite sh -c '! (cd "$1" && "$2" --json memory export --experience "$3") >/dev/null 2>&1' _ "$WORK" "$CLI" "$OUT"
check with_text_needs_experience sh -c '! (cd "$1" && "$2" memory export --with-text) >/dev/null 2>&1' _ "$WORK" "$CLI"
check plain_ledger_export_unchanged sh -c '(cd "$1" && "$2" --json memory export "$3") | grep -q "\"command\":\"ledger_export\""' _ "$WORK" "$CLI" "$BOX/ledger.json"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
