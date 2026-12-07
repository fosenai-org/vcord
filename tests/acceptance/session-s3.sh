#!/bin/sh
# S3/H2: a derived save happens exactly when a fact appeared that cannot be
# re-derived later — a verification outcome. Files touched never save (the
# session log and the worktree hold them; the next start folds them); reads
# never save; the nudge is itself derived: a second verification boundary
# passed without the agent declaring anything. `memory save --merge` declares
# only what changed and closes obligations only with evidence. No constants.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/s3.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=s3\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"; STORE="$PREFIX/workspace-checkpoints"
unset CORD_PLG_MCP_TOOLS 2>/dev/null || true
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ev() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"tool_name":sys.argv[3],"tool_input":json.loads(sys.argv[4]),"tool_response":json.loads(sys.argv[5])}))' "$@"; }
post() { ev "$@" | (cd "$WORK" && "$CLI" hook post-tool); }
postfail() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":sys.argv[3]},"error":"Exit code "+sys.argv[5]+"\n"+json.loads(sys.argv[4]),"is_interrupt":False}))' "$@" | (cd "$WORK" && "$CLI" hook post-tool); }
saves() { python3 -c 'import sys
try: print(sum(1 for l in open(sys.argv[1]) if "\"origin\":\"hook_auto_save\"" in l))
except OSError: print(0)' "$PREFIX/ledger/projections.jsonl"; }
state() { cat "$PREFIX/hook-state/$1.json"; }
printf '{"session_id":"s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
printf '{"objective":"goal","constraints":["k1"],"stage":"s0","unresolved":["u1","u2"],"evidenceRefs":[],"next":"n0"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)

# 1. reads alone never save, however many
n=0; while [ $n -lt 8 ]; do post s "$W" Read '{"file_path":"'"$W"'/f"}' '{}' >/dev/null; n=$((n+1)); done
check reads_never_save test "$(saves)" = 0
check reads_counted J "$(state s)" 'assert o["calls"]==8 and o["since_agent_save"]==8'

# 2. (H2) edits never save either — the event is in the session log, the content is in the worktree
post s "$W" Edit '{"file_path":"'"$W"'/a.py"}' '{}' >/dev/null
post s "$W" Edit '{"file_path":"'"$W"'/b.py"}' '{}' >/dev/null
post s "$W" Edit '{"file_path":"'"$W"'/c.py"}' '{}' >/dev/null
post s "$W" Edit '{"file_path":"'"$W"'/d.py"}' '{}' >/dev/null
check edits_never_save test "$(saves)" = 0
check edits_in_session_log sh -c 'grep -c "a.py\|d.py" "$1"/sessions/s/events.jsonl | grep -qx 2' _ "$PREFIX"
check no_file_counters J "$(state s)" 'assert "files_since_save" not in o and "since_any_save" not in o'

# 3. a verification saves immediately and is derived into the capsule; the first one does not nudge,
#    the second without an agent save in between does (a derived fact, not a threshold)
out=$(postfail s "$W" "python3 -m unittest discover -v" '"Ran 4 tests in 0.01s\n\nFAILED (errors=1)\n"' 1)
check verification_saves test "$(saves)" = 1
check first_verification_no_nudge J "$out" 'h=o["hookSpecificOutput"]["additionalContext"];assert "memory_save" not in h and "Recognized verifications this session: 1 run(s)" in h, h'
check verification_derived_capsule sh -c 'cd "$1" && "$2" memory show | grep -q "tool saw: verified .python3 -m unittest discover -v. → fail (Ran 4 tests"' _ "$WORK" "$CLI"
out=$(postfail s "$W" "python3 -m unittest discover -v" '"Ran 4 tests in 0.01s\n\nFAILED (errors=1)\n"' 1)
check second_verification_saves test "$(saves)" = 2
check second_verification_nudges J "$out" 'h=o["hookSpecificOutput"];assert "verification ran: fail (Ran 4 tests" in h["additionalContext"] and "verification 2 since your last memory save" in h["additionalContext"] and "memory_save only what changed" in h["additionalContext"]'
# after an agent save the derived counter resets: feed the hook the actual
# successful CLI receipt rather than a placeholder fixture.
save_out=$(echo '{"stage_note":"fixed the parser","next":"run tests"}' | (cd "$WORK" && "$CLI" --json memory save --merge))
success_response=$(python3 -c 'import json,sys;print(json.dumps({"stdout":sys.argv[1]+"\n","stderr":"","exit_code":0}))' "$save_out")
post s "$W" Bash '{"command":"cord-plg --json memory save --merge"}' "$success_response" >/dev/null
out=$(post s "$W" Bash '{"command":"python3 -m unittest discover -v"}' '{"stdout":"","stderr":"Ran 4 tests in 0.01s\n\nOK\n"}')
check verification_saves_again test "$(saves)" = 3
check no_nudge_when_agent_recent J "$out" 'h=o["hookSpecificOutput"]["additionalContext"];assert "memory_save" not in h and "This test run" in h, h'
check pass_derived sh -c 'cd "$1" && "$2" memory show | grep -q "→ pass (Ran 4 tests"' _ "$WORK" "$CLI"

# 4. a six-call session with one verification and a few edits saves exactly twice: the verification and the stop
printf '{"session_id":"t","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
before=$(saves)
post t "$W" Read '{"file_path":"'"$W"'/f"}' '{}' >/dev/null
post t "$W" Edit '{"file_path":"'"$W"'/a.py"}' '{}' >/dev/null
post t "$W" Edit '{"file_path":"'"$W"'/b.py"}' '{}' >/dev/null
post t "$W" Bash '{"command":"python3 -m unittest -v"}' '{"stdout":"","stderr":"Ran 2 tests\n\nOK\n"}' >/dev/null
post t "$W" Edit '{"file_path":"'"$W"'/c.py"}' '{}' >/dev/null
post t "$W" Bash '{"command":"git status"}' '{"stdout":"","stderr":""}' >/dev/null
printf '{"session_id":"t","cwd":"%s"}' "$W" | (cd "$WORK" && "$CLI" hook stop) >/dev/null
after=$(saves)
check six_call_session_saves_exactly_2 test $((after-before)) -eq 2
# the edits made after the verification are still folded at the next start, from the session log
(cd "$WORK" && "$CLI" start --agent) >"$BOX/t.md" 2>&1 || true
check edits_after_verification_folded grep -q "c.py" "$BOX/t.md"

# 5. incremental agent save: only what changed is declared; closing needs evidence
printf '{"objective":"goal","constraints":["k1"],"stage":"s0","unresolved":["u1","u2"],"evidenceRefs":[],"next":"n0"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
out=$(echo '{"stage_note":"half","unresolved_add":["u3"],"unresolved_done":[{"text":"u1","evidence":{"locator":"tests/t.py","note":"green"}}],"constraints_add":["k2"],"next":"n1"}' | (cd "$WORK" && "$CLI" --json memory save --merge))
check merge_pass J "$out" 'assert o["result"]=="pass"'
check merge_fields sh -c 'cd "$1" && "$2" --json memory show | python3 -c "
import json,sys;c=json.load(sys.stdin)[\"capsule\"];f=c[\"fields\"]
assert f[\"objective\"][\"value\"]==\"goal\" and f[\"constraints\"][\"value\"]==[\"k1\",\"k2\"] and f[\"unresolved\"][\"value\"]==[\"u2\",\"u3\"] and f[\"stage\"][\"value\"]==\"half\" and f[\"next\"][\"value\"][\"text\"]==\"n1\" and f[\"evidenceRefs\"][\"value\"][0][\"locator\"]==\"tests/t.py\"
p=c[\"provenance\"]; assert p[\"objective\"]==\"inherited\" and p[\"stage\"]==\"declared\" and p[\"unresolved\"]==\"declared\" and p[\"constraints\"]==\"declared\""' _ "$WORK" "$CLI"
set +e; out=$(echo '{"unresolved_done":[{"text":"u2"}]}' | (cd "$WORK" && "$CLI" --json memory save --merge)); set -e
check merge_close_needs_evidence J "$out" 'assert o["result"]=="failed" and o["reason"]=="evidence_required"'
set +e; out=$(echo '{"unresolved_done":[{"text":"nope","evidence":{"locator":"x"}}]}' | (cd "$WORK" && "$CLI" --json memory save --merge)); set -e
check merge_close_unknown_item J "$out" 'assert o["reason"]=="unresolved_item_not_found"'
set +e; out=$(echo '{"whatever":1}' | (cd "$WORK" && "$CLI" --json memory save --merge)); set -e
check merge_unknown_key J "$out" 'assert o["reason"].startswith("fields_unknown_key:whatever")'
set +e; out=$(echo 'not json' | (cd "$WORK" && "$CLI" --json memory save --merge)); set -e
check merge_bad_json J "$out" 'assert o["reason"]=="fields_json_invalid"'
check merge_ledger_origin grep -q '"origin":"memory_save_merge"' "$PREFIX/ledger/projections.jsonl"
check merge_refusals_recorded python3 -c 'import json,sys
r=[json.loads(l) for l in open(sys.argv[1])]; f=[x for x in r if x.get("kind")=="refusal" and x.get("origin")=="memory_save_merge"]
assert len(f)==4 and {x["reason"] for x in f}=={"evidence_required","unresolved_item_not_found","fields_unknown_key","fields_json_invalid"}
assert all(x.get("save_outcome_version")==1 for x in f)' "$PREFIX/ledger/projections.jsonl"
check refusal_rate_observed sh -c 'cd "$1" && "$2" --json memory stats | python3 -c "import json,sys;s=json.load(sys.stdin)[\"saves\"];r=s[\"refusal_observation\"];assert s[\"refusals\"]==4 and s[\"refusal_rate\"]==round(4/r[\"attempts\"],4)"' _ "$WORK" "$CLI"
check merge_never_drops_obligations sh -c 'cd "$1" && echo "{\"stage_note\":\"x\"}" | "$2" --json memory save --merge >/dev/null && "$2" --json memory show | python3 -c "import json,sys;assert json.load(sys.stdin)[\"capsule\"][\"fields\"][\"unresolved\"][\"value\"]==[\"u2\",\"u3\"]"' _ "$WORK" "$CLI"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
