#!/bin/sh
# The write side that does not depend on the model: `memory save --auto` (a
# tool-made capsule: durable fields inherited, touched files recorded) and the
# host hooks that call it — post-tool at a verification (H2: the only fact that
# cannot be re-derived later), stop once before the model stops. Silent outside
# a workspace, never blocking.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/wt.XXXXXX")")
trap 'if [ "${CORD_PLG_KEEP_TEST_BOX:-0}" = 1 ]; then echo "evidence: $BOX"; else rm -rf "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=wt\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
ev() { printf '{"session_id":"%s","cwd":"%s","tool_name":"%s","tool_input":{"command":"%s"}%s}' "$1" "$WORK" "$2" "${3:-}" "${4:-}"; }
post() { ev "$@" | (cd "$WORK" && "$CLI" hook post-tool); }
post_response() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"tool_name":sys.argv[3],"tool_input":{"command":sys.argv[4]},"tool_response":json.loads(sys.argv[5])}))' "$1" "$WORK" "$2" "${3:-}" "$4" | (cd "$WORK" && "$CLI" hook post-tool); }
stop() { printf '{"session_id":"%s","cwd":"%s"%s}' "$1" "$WORK" "${2:-}" | (cd "$WORK" && "$CLI" hook stop); }

# 1. auto save with no continuation: a capsule with every field unknown(auto_save…) except stage
printf 'a\n' >"$WORK/new.txt"
out=$(cd "$WORK" && "$CLI" --json memory save --auto)
check auto_first_pass J "$out" 'assert o["result"]=="pass"'
A1=$(J "$out" 'print(o["capsule_locator"][7:])')
check auto_first_fields python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));f=c["fields"];assert f["objective"]["state"]=="unknown" and f["objective"]["reason"]=="auto_save_no_agent_summary" and f["stage"]["state"]=="known" and "tool saw" in f["stage"]["value"] and any(t["path"]=="new.txt" for t in c.get("touched_files",[]))' "$A1"
check auto_ledger_origin grep -q '"origin":"auto_save"' "$PREFIX/ledger/projections.jsonl"
check auto_resumable sh -c 'cd "$1" && "$2" --json start | python3 -c "import json,sys;o=json.load(sys.stdin);assert o[\"result\"]==\"ready\" and o[\"mode\"]==\"resume\""' _ "$WORK" "$CLI"

# 2. after an agent save, auto inherits the durable fields and only rewrites stage
printf '{"objective":"real goal","constraints":["k1"],"stage":"agent stage","unresolved":["u1"],"evidenceRefs":[{"locator":"f"}],"next":"n1"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
printf 'b\n' >"$WORK/new.txt"
out=$(cd "$WORK" && CORD_PLG_AUTO_SAVE_NOTE="3 tool calls since the last agent save" "$CLI" --json memory save --auto)
A2=$(J "$out" 'print(o["capsule_locator"][7:])')
check auto_inherits_durable python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));f=c["fields"];assert f["objective"]["value"]=="real goal" and f["constraints"]["value"]==["k1"] and f["unresolved"]["value"]==["u1"] and f["evidenceRefs"]["value"][0]["locator"]=="f" and f["next"]["value"]["text"]=="n1" and "3 tool calls" in f["stage"]["value"] and c["provenance"]["stage"]=="derived" and c["provenance"]["objective"]=="inherited"' "$A2"
check auto_never_drops_obligations python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["fields"]["unresolved"]["value"]==["u1"]' "$A2"
check auto_lineage_resume python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["lineage"]["kind"]=="resume"' "$A2"

# 3. (H2) post-tool: edits and reads never save, however many; a verification saves once
acc=""; n=0; while [ $n -lt 5 ]; do acc="$acc$(post s1 Edit)"; n=$((n+1)); done
check post_tool_silent_on_edits test -z "$acc"
check post_tool_no_save_on_edits sh -c '! grep -q "\"origin\":\"hook_auto_save\"" "$1"' _ "$PREFIX/ledger/projections.jsonl"
out=$(post s1 Bash "python3 -m unittest -v" ',"tool_response":{"stdout":"","stderr":"Ran 1 test\n\nOK\n"}')
check post_tool_verification_no_nudge_first J "$out" 'h=o["hookSpecificOutput"]["additionalContext"];assert "memory_save" not in h and "Recognized verifications this session: 1 run(s)" in h, h'
check post_tool_counts J "$(cat "$PREFIX/hook-state/s1.json")" 'assert o["calls"]==6 and o["since_agent_save"]==6 and o["auto_saves"]==1 and o["boundaries"]=={"verification":1} and o["verifications_since_agent_save"]==1'
check post_tool_wrote_capsule sh -c 'grep -c "\"origin\":\"hook_auto_save\"" "$1" | grep -qx 1' _ "$PREFIX/ledger/projections.jsonl"

# 4. an agent save resets the counter. These positive fixtures use the actual
#    successful response from the command instead of relying on the tool name.
mcp_out=$(printf '{"stage_note":"mcp receipt","next":"continue"}' | (cd "$WORK" && "$CLI" --json memory save --merge))
mcp_success=$(python3 -c 'import json,sys;o=json.loads(sys.argv[1]);print(json.dumps({"structuredContent":o}))' "$mcp_out")
post_response s1 mcp__cord-memory__memory_save "" "$mcp_success" >/dev/null
check reset_on_mcp_save J "$(cat "$PREFIX/hook-state/s1.json")" 'assert o["since_agent_save"]==0 and o["verifications_since_agent_save"]==0'
post s1 Edit >/dev/null
shell_out=$(printf '{"stage_note":"shell receipt","next":"continue"}' | (cd "$WORK" && "$CLI" --json memory save --merge))
shell_success=$(python3 -c 'import json,sys;print(json.dumps({"stdout":sys.argv[1]+"\n","stderr":"","exit_code":0}))' "$shell_out")
post_response s1 Bash "cord-plg --json memory save --merge" "$shell_success" >/dev/null
check reset_on_shell_save J "$(cat "$PREFIX/hook-state/s1.json")" 'assert o["since_agent_save"]==0'

# 5. stop hook: nothing at all when the agent saved last (W3: no report rides on
#    Stop); refuses once otherwise, never twice. A save refused this turn is said
#    to the user once, briefly, and recorded as a notice.
out=$(stop s1)
check stop_saved_without_report test -z "$out"
refused_out=$(printf 'not json at all' | (cd "$WORK" && "$CLI" --json memory save --merge) 2>/dev/null || true)
refused_resp=$(python3 -c 'import json,sys;print(json.dumps({"stdout":sys.argv[1]+"\n","stderr":"","exit_code":1}))' "$refused_out")
post_response s1 Bash "cord-plg --json memory save --merge" "$refused_resp" >/dev/null
out=$(stop s1)
check refused_save_stop_gives_short_notice J "${out:-{\}}" 'assert "decision" not in o and "systemMessage" in o and "refused" in o["systemMessage"] and "fields_json_invalid" in o["systemMessage"] and o["systemMessage"].count("\n") <= 1 and "Task goal" not in o["systemMessage"], o'
check refused_save_notice_recorded_once python3 -c 'import json,sys
events=[json.loads(line) for line in open(sys.argv[1])]
n=[e for e in events if e.get("kind")=="notice"]
assert len(n)==1 and n[0]["notice_id"].startswith("save_refused:") and n[0]["channel"]=="stop_system_message", n
assert not [e for e in events if e.get("kind")=="report_delivered"]' "$PREFIX/sessions/s1/events.jsonl"
out=$(stop s1)
check same_refusal_not_noticed_twice test -z "$out"
s1_auto_after=$(python3 -c 'import json,sys;print(sum(json.loads(line).get("origin")=="hook_auto_save" for line in open(sys.argv[1])))' "$PREFIX/ledger/projections.jsonl")
printf '{"session_id":"s2","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$WORK" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
# C1: a constraint registered and never backed rides on the same refusal (names, no new block)
printf '{"stage_note":"c1","constraints_add":["error messages must include a suggestion"]}' | (cd "$WORK" && "$CLI" --json memory save --merge) >/dev/null
post s2 Edit >/dev/null
s2_auto_before=$(python3 -c 'import json,sys;print(sum(json.loads(line).get("origin")=="hook_auto_save" for line in open(sys.argv[1])))' "$PREFIX/ledger/projections.jsonl")
s2_selected_before=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$PREFIX/workspace-checkpoints/active.json")
out=$(stop s2)
check stop_refuses_once J "$out" 'assert o["decision"]=="block" and "memory_save" in o["reason"]'
check stop_block_carries_no_report J "$out" 'assert "systemMessage" not in o, o'
check stop_names_requirements_without_backing J "$out" 'import re; assert re.search(r"\d+ of \d+ requirement\(s\) have no current backing: ", o["reason"]) and "error messages must include a suggestion" in o["reason"], o["reason"]'
check stop_auto_saved_first python3 -c 'import json,sys
rows=[json.loads(line) for line in open(sys.argv[1])]
state=json.load(open(sys.argv[3]))
assert int(sys.argv[2])==int(sys.argv[4]), "starting s2 must not republish ended s1"
assert sum(row.get("origin")=="hook_auto_save" for row in rows)==int(sys.argv[2])+1
assert state["auto_saves"]==1 and state["stop_refused"]==1' "$PREFIX/ledger/projections.jsonl" "$s2_auto_before" "$PREFIX/hook-state/s2.json" "$s1_auto_after"
check stop_selected_capsule_has_s2_evidence python3 -c 'import json,sys
rows=[json.loads(line) for line in open(sys.argv[1])]
selected=json.load(open(sys.argv[2]))
last=next(row for row in reversed(rows) if row.get("origin")=="hook_auto_save")
assert selected["capsule_sha256"]==last["capsule_sha256"]!=sys.argv[4]
capsule=json.load(open(selected["capsule_path"]))
assert capsule["lineage"]["parent_capsule_sha256"]==sys.argv[4]
stage=capsule["fields"]["stage"]["value"]
assert "1 tool call(s)" in stage and "at stop" in stage and "no verification run in this session" in stage
assert capsule["fields"]["objective"]["value"]=="real goal"
events=[json.loads(line) for line in open(sys.argv[3])]
assert sum(event.get("kind")=="tool" and event.get("name")=="Edit" for event in events)==1
assert sum(event.get("kind")=="stop_requested" for event in events)==1' "$PREFIX/ledger/projections.jsonl" "$PREFIX/workspace-checkpoints/active.json" "$PREFIX/sessions/s2/events.jsonl" "$s2_selected_before"
s2_auto_after_first=$(python3 -c 'import json,sys;print(sum(json.loads(line).get("origin")=="hook_auto_save" for line in open(sys.argv[1])))' "$PREFIX/ledger/projections.jsonl")
s2_selected_after_first=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$PREFIX/workspace-checkpoints/active.json")
check stop_second_time_passes test -z "$(stop s2 ',"stop_hook_active":true')"
check stop_second_no_save_or_selection_change python3 -c 'import json,sys
rows=[json.loads(line) for line in open(sys.argv[1])]
selected=json.load(open(sys.argv[3]))
assert sum(row.get("origin")=="hook_auto_save" for row in rows)==int(sys.argv[2])
assert selected["capsule_sha256"]==sys.argv[4]' "$PREFIX/ledger/projections.jsonl" "$s2_auto_after_first" "$PREFIX/workspace-checkpoints/active.json" "$s2_selected_after_first"
check stop_state_recorded J "$(cat "$PREFIX/hook-state/s2.json")" 'assert o["stop_refused"]==1'

# 6. outside a workspace both hooks are silent and write nothing
out=$(printf '{"session_id":"s3","cwd":"%s","tool_name":"Edit"}' "$BOX" | (cd "$BOX" && "$CLI" hook post-tool))
check post_tool_silent_outside test -z "$out"
out=$(printf '{"session_id":"s3","cwd":"%s"}' "$BOX" | (cd "$BOX" && "$CLI" hook stop))
check stop_silent_outside test -z "$out"
check no_state_outside test ! -f "$PREFIX/hook-state/s3.json"
# garbage on stdin is not an error either
out=$(printf 'not json' | (cd "$WORK" && "$CLI" hook post-tool); echo "rc=$?")
check garbage_stdin_silent test "$out" = "rc=0"

# 7. what the next session sees after a hard kill: the auto capsule, honest about itself
(cd "$WORK" && "$CLI" start --agent) >"$BOX/agent.md"
check agent_view_after_auto sh -c 'grep -q "^- real goal" "$1" && grep -q "tool saw" "$1" && grep -q "^- \\[0\\] u1" "$1"' _ "$BOX/agent.md"

# 8. parallel tool calls: the host fires their post-tool hooks at once; every one is recorded,
#    none is refused by the per-session lock (bounded wait, still one writer)
printf '{"session_id":"par","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$WORK" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
: >"$BOX/par.err"; i=0; while [ $i -lt 8 ]; do (ev par Bash "echo p$i" | (cd "$WORK" && "$CLI" hook post-tool) >/dev/null 2>>"$BOX/par.err") & i=$((i+1)); done; wait
par_before=$bad
check parallel_hooks_all_recorded sh -c '! grep -q "cannot lock session" "$1" && [ "$(grep -c "\"kind\":\"tool\"" "$2")" -eq 8 ]' _ "$BOX/par.err" "$PREFIX/sessions/par/events.jsonl"
# The judgment is unchanged. When it does not hold, what was recorded and what
# the hooks said is printed: without it a lock refusal and a lost event read alike.
if [ "$bad" -ne "$par_before" ]; then
  printf '# parallel hooks: %s of 8 tool events recorded; %s lock refusals\n' "$(grep -c '"kind":"tool"' "$PREFIX/sessions/par/events.jsonl" 2>/dev/null || true)" "$(grep -c 'cannot lock session' "$BOX/par.err" || true)"
  sed -e "s|$BOX|<box>|g" "$BOX/par.err" | cut -c1-400 | head -16 | sed 's/^/# hook stderr: /'
fi

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
