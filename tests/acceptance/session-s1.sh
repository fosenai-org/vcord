#!/bin/sh
# S1: the session as a managed object. Host events (SessionStart via `start --hook`,
# PostToolUse, Stop, PreCompact) feed <prefix>/sessions/<id>/{meta.json,events.jsonl};
# a session that never ended is marked killed by the next start in the same
# workspace; only pointers and digests are recorded; nothing here changes what
# the projection prints.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/s1.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=s1\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"; SESS="$PREFIX/sessions"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
hook() { ev=$1; shift; printf '%s' "$1" | (cd "$WORK" && "$CLI" hook "$ev"); }
events() { cat "$SESS/$1/events.jsonl"; }
meta() { cat "$SESS/$1/meta.json"; }
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")

# 1. SessionStart through `start --hook` with the host payload on stdin opens the object
printf '{"session_id":"sess-A","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
check start_hook_opens_session test -f "$SESS/sess-A/meta.json"
check meta_shape J "$(meta sess-A)" 'assert o["schema"]=="cord-plg-session/v1" and o["session_id"]=="sess-A" and o["workspace"]==sys.argv[3] and o["source"]=="startup" and "ended" not in o' "$W"
check start_event_recorded sh -c 'grep -c "\"kind\":\"start\"" "$1" | grep -qx 1' _ "$SESS/sess-A/events.jsonl"
# a terminal start (no payload) does not create anything
(cd "$WORK" && "$CLI" start --hook </dev/null) >/dev/null 2>&1 || true
check start_hook_no_payload_no_session test "$(ls "$SESS" | wc -l | tr -d ' ')" = 1

# 2. tool events carry pointers and digests, not content
hook post-tool "$(printf '{"session_id":"sess-A","cwd":"%s","tool_name":"Write","tool_input":{"file_path":"%s/new.py","content":"SECRET"},"tool_response":{"type":"create"}}' "$W" "$W")" >/dev/null
hook post-tool "$(printf '{"session_id":"sess-A","cwd":"%s","tool_name":"Bash","tool_input":{"command":"python3 -m unittest -v"},"tool_response":{"stdout":"","stderr":"Ran 3 tests\\n\\nOK\\n","interrupted":false}}' "$W")" >/dev/null
check tool_write_event J "$(events sess-A | sed -n 2p)" 'assert o["kind"]=="tool" and o["name"]=="Write" and o["files"]==["new.py"]'
check tool_bash_event J "$(events sess-A | sed -n 3p)" 'assert o["kind"]=="tool" and o["name"]=="Bash" and o["command"]=="python3 -m unittest -v" and o["output_tail"].endswith("OK\n") and o["output_sha256"].startswith("sha256:")'
check no_content_recorded sh -c '! grep -q SECRET "$1"' _ "$SESS/sess-A/events.jsonl"
check meta_counts_events J "$(meta sess-A)" 'assert o["events"]==2'

# 3. an agent save is a save event with the capsule sha; a shell save too
hook post-tool "$(printf '{"session_id":"sess-A","cwd":"%s","tool_name":"mcp__cord-memory__memory_save","tool_input":{},"tool_response":{"structuredContent":{"capsule_sha256":"sha256:%s"}}}' "$W" "$(printf 'a%.0s' $(seq 1 64))")" >/dev/null
check save_event J "$(events sess-A | tail -n 1)" 'assert o["kind"]=="tool" and o.get("save") is True and o["capsule_sha256"].startswith("sha256:aaaa")'
hook post-tool "$(printf '{"session_id":"sess-A","cwd":"%s","tool_name":"Bash","tool_input":{"command":"cord-plg --json memory save"},"tool_response":{"stdout":"{}","stderr":""}}' "$W")" >/dev/null
check shell_save_event J "$(events sess-A | tail -n 1)" 'assert o.get("save") is True'

# 4. stop: stop_requested recorded; second attempt ends the session as stopped
hook post-tool "$(printf '{"session_id":"sess-A","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/f"}}' "$W" "$W")" >/dev/null
out=$(hook stop "$(printf '{"session_id":"sess-A","cwd":"%s"}' "$W")")
check stop_first_refuses J "$out" 'assert o["decision"]=="block"'
check stop_requested_event sh -c 'grep -q "\"kind\":\"stop_requested\"" "$1"' _ "$SESS/sess-A/events.jsonl"
check not_ended_yet J "$(meta sess-A)" 'assert "ended" not in o'
hook stop "$(printf '{"session_id":"sess-A","cwd":"%s","stop_hook_active":true}' "$W")" >/dev/null
check ended_stopped J "$(meta sess-A)" 'assert o["end_kind"]=="stopped" and o["ended"]'
check ended_event J "$(events sess-A | tail -n 1)" 'assert o["kind"]=="ended" and o["end_kind"]=="stopped"'

# 5. pre-compact: auto-save + compact event + one line of context; the session stays alive
hook post-tool "$(printf '{"session_id":"sess-B","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/f"}}' "$W" "$W")" >/dev/null 2>&1 || true
printf '{"session_id":"sess-B","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
printf 'y\n' >"$WORK/g"
out=$(hook pre-compact "$(printf '{"session_id":"sess-B","cwd":"%s","trigger":"auto"}' "$W")")
check precompact_context python3 -c 'import sys;s=sys.argv[1];assert s.startswith("cord-plg:") and "the tool auto-saved facts" in s and "memory_save" in s and "hookSpecificOutput" not in s' "$out"
check precompact_event sh -c 'grep -q "\"kind\":\"compact\"" "$1"' _ "$SESS/sess-B/events.jsonl"
check precompact_auto_saved grep -q '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl"
check precompact_keeps_alive J "$(meta sess-B)" 'assert "ended" not in o'
# re-entering after compaction is a start event on the same object, not a new one
printf '{"session_id":"sess-B","cwd":"%s","hook_event_name":"SessionStart","source":"compact"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
check reenter_same_object sh -c 'grep -c "\"kind\":\"start\"" "$1" | grep -qx 2' _ "$SESS/sess-B/events.jsonl"

# 6. a session that never ended is marked killed by the next start in this workspace
printf '{"session_id":"sess-C","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
check killed_marked J "$(meta sess-B)" 'assert o["end_kind"]=="killed"'
check killed_event J "$(events sess-B | tail -n 1)" 'assert o["kind"]=="ended" and o["end_kind"]=="killed" and o["noticed_by"]=="sess-C"'
check stopped_not_remarked J "$(meta sess-A)" 'assert o["end_kind"]=="stopped"'
check current_not_marked J "$(meta sess-C)" 'assert "ended" not in o'
check killed_list_in_state J "$(cat "$PREFIX/hook-state/sess-C.json")" 'assert o["killed_noticed"]==["sess-B"]'

# 7. another workspace's session is untouched by this workspace's start
W2="$BOX/work2"; mkdir -p "$W2"; git -C "$W2" init -q; git -C "$W2" config user.email x@y; git -C "$W2" config user.name x
printf 'x\n' >"$W2/f"; git -C "$W2" add f; git -C "$W2" commit -qm base
W2R=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$W2")
printf '{"session_id":"sess-D","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W2R" | (cd "$W2" && "$CLI" start --hook) >/dev/null 2>&1 || true
printf '{"session_id":"sess-E","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
check other_workspace_untouched J "$(meta sess-D)" 'assert "ended" not in o'
check same_workspace_killed J "$(meta sess-C)" 'assert o["end_kind"]=="killed"'

# 8. outside a workspace: no session, no state; garbage stdin: exit 0
printf '{"session_id":"sess-Z","cwd":"%s","hook_event_name":"SessionStart"}' "$BOX" | (cd "$BOX" && "$CLI" start --hook) >/dev/null 2>&1 || true
check no_session_outside test ! -d "$SESS/sess-Z"
rc=$(printf 'garbage' | (cd "$WORK" && "$CLI" hook session-start) >/dev/null 2>&1; echo $?)
check garbage_session_start_rc0 test "$rc" = 0

# 9. nothing here changes the projection bytes
printf '{"objective":"o","constraints":["c"],"stage":"s","unresolved":["u"],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
(cd "$WORK" && "$CLI" start --agent) >"$BOX/a1.md"
printf '{"session_id":"sess-F","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >"$BOX/a2.md" 2>/dev/null || true
check projection_unchanged_by_session sh -c 'test -s "$1" && cmp -s "$1" "$2"' _ "$BOX/a1.md" "$BOX/a2.md"

# 9. Record first: a host session that moves to another workspace keeps being
# recorded there (its own log for that workspace), never refused; a hook that
# fails leaves a ledger row instead of only a line on stderr.
WORK2="$BOX/work2"; mkdir -p "$WORK2"; git -C "$WORK2" init -q; git -C "$WORK2" config user.email x@y; git -C "$WORK2" config user.name x
printf 'y\n' >"$WORK2/g"; git -C "$WORK2" add g; git -C "$WORK2" commit -qm base
W2=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK2")
printf '{"session_id":"sess-M","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
printf '{"session_id":"sess-M","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/g"}}' "$W2" "$W2" | (cd "$WORK2" && "$CLI" hook post-tool) >/dev/null 2>"$BOX/moved.err"
check moved_session_not_refused test ! -s "$BOX/moved.err"
MOVED=$(ls "$SESS" | grep '^sess-M\.w' | head -1)
check moved_session_recorded_in_its_workspace_log J "$(meta "$MOVED")" 'assert o["workspace"]==sys.argv[3]' "$W2"
check moved_event_recorded sh -c 'grep -q "\"files\":\[\"g\"\]" "$1"' _ "$SESS/$MOVED/events.jsonl"
check original_session_unchanged J "$(meta sess-M)" 'assert o["workspace"]==sys.argv[3]' "$W"
printf '{"session_id":"sess-M","cwd":"%s","tool_name":"Read","tool_input":{"file_path":"%s/f"}}' "$W" "$W" | (cd "$WORK" && "$CLI" hook post-tool) >/dev/null 2>&1
check back_home_records_in_original sh -c 'grep -q "\"name\":\"Read\"" "$1"' _ "$SESS/sess-M/events.jsonl"
before=$(grep -c '"kind":"hook_error"' "$PREFIX/ledger/projections.jsonl" 2>/dev/null || true)
printf '{"session_id":"bad id","cwd":"%s","tool_name":"Read","tool_input":{"file_path":"%s/f"}}' "$W" "$W" | (cd "$WORK" && "$CLI" hook post-tool) >/dev/null 2>&1 || true
after=$(grep -c '"kind":"hook_error"' "$PREFIX/ledger/projections.jsonl" 2>/dev/null || true)
check hook_failure_leaves_ledger_row test "${after:-0}" -gt "${before:-0}"
check stats_reports_hook_failures J "$("$CLI" --json memory stats)" 'assert o["hooks"]["failed_calls"]>=1 and "hook identity" in o["hooks"]["by_stage"]'
check hook_error_row_has_no_paths sh -c '! grep "\"kind\":\"hook_error\"" "$1" | grep -q "$2"' _ "$PREFIX/ledger/projections.jsonl" "$BOX"

# 9. L3/L8 rule: the once-per-turn save reminder also names the obligations still open (a saved turn stays silent)
printf '{"session_id":"sess-C","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
hook post-tool "$(printf '{"session_id":"sess-C","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/f"}}' "$W" "$W")" >/dev/null
out=$(hook stop "$(printf '{"session_id":"sess-C","cwd":"%s"}' "$W")")
check stop_reminder_names_open_obligations J "$out" 'assert o["decision"]=="block" and "memory_save" in o["reason"] and "obligation(s) are still open" in o["reason"] and "[0] u" in o["reason"]'
hook stop "$(printf '{"session_id":"sess-C","cwd":"%s","stop_hook_active":true}' "$W")" >/dev/null
check stop_reminder_second_ends J "$(meta sess-C)" 'assert o["end_kind"]=="stopped"'


printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"

[ "$bad" -eq 0 ]
