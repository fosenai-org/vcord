#!/bin/sh
# `verify`: Cord runs the verification command itself, through the real
# installed MCP server and hooks. The real exit code (pipefail, no pipe masking)
# and the digest of the full output become evidence; no report grammar is
# involved. A failing verification is a result, not a tool error. A timeout
# leaves no process behind. A declared command counts only when committed.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/verify-tool.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
ADAPTERS=$ROOT/bin/adapters/loading-points
JSON_AD=$(grep -l '"json-hooks"' "$ADAPTERS"/*.json | head -1)
field() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }
J_HOME=$(field "$JSON_AD" 'd["home_dir"]'); J_HOOK=$(field "$JSON_AD" 'd["hook"]["file"]'); J_ROOT=$(field "$JSON_AD" 'd["hook"].get("root_key","hooks")')

H=$BOX/home; P=$BOX/prefix; W=$BOX/work
mkdir -p "$H/.local/bin" "$H/$J_HOME" "$W"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" "$PACK/install" --verbose --prefix "$P" >"$BOX/install.out" 2>&1
check installed grep -q '^ready: pass$' "$BOX/install.out"
git -C "$W" init -q; git -C "$W" -c user.email=x@y -c user.name=x commit -q --allow-empty -m base
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$W")

# One MCP session: every request on stdin, one response per line.
mcp() { (cd "$W" && HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" "$P/bin/cord-plg" mcp) <"$1" >"$2" 2>"$2.err"; }
req() { python3 - "$@" <<'PY'
import json,sys
calls=[{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}},
       {"jsonrpc":"2.0","id":1,"method":"tools/list"}]
for i,raw in enumerate(sys.argv[1:],2):
    calls.append({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":"verify","arguments":json.loads(raw)}})
print("\n".join(json.dumps(c) for c in calls))
PY
}
res() { python3 -c 'import json,sys; r=[json.loads(l) for l in open(sys.argv[1]) if l.strip()]; print(json.dumps(next(x for x in r if x.get("id")==int(sys.argv[2]))))' "$1" "$2"; }
q() { python3 -c 'import json,sys; o=json.loads(sys.argv[1]); assert eval(sys.argv[2]), sys.argv[2]' "$1" "$2" "${3:-null}"; }

MARK=verify-orphan-$$
req '{"command":"printf \"ok 1\\n\"; exit 3"}' \
    '{"command":"false | cat"}' \
    '{"command":"python3 -c \"import sys;sys.stdout.write(\\\"y\\\"*200000+\\\"\\\\nALL OK\\\\n\\\")\""}' \
    "{\"command\":\"python3 -c 'import time; time.sleep(30)' $MARK & sleep 30; wait\",\"timeout_s\":1}" \
    '{"id":"unit"}' '{"command":"x","id":"unit"}' >"$BOX/req1"
start=$(python3 -c 'import time;print(time.time())')
mcp "$BOX/req1" "$BOX/out1"
elapsed=$(python3 -c 'import time,sys;print(time.time()-float(sys.argv[1]))' "$start")

check tool_listed sh -c "grep -q '\"name\":\"verify\"' '$BOX/out1'"
R2=$(res "$BOX/out1" 2)
check failure_is_a_result_not_an_error q "$R2" 'o["result"].get("isError") is None and o["result"]["structuredContent"]["exit_code"]==3 and o["result"]["structuredContent"]["result"]=="fail"'
check receipt_is_first_text_line q "$R2" 'json.loads(o["result"]["content"][0]["text"].split("\n")[0])["kind"]=="cord-plg-verify"'
R3=$(res "$BOX/out1" 3)
check pipefail_catches_failing_stage q "$R3" 'o["result"]["structuredContent"]["exit_code"]!=0 and o["result"]["structuredContent"]["pipefail"] is True'
R4=$(res "$BOX/out1" 4)
FULL=$(python3 -c 'import hashlib;print("sha256:"+hashlib.sha256(("y"*200000+"\nALL OK\n").encode()).hexdigest())')
check digest_covers_full_output q "$R4" 'o["result"]["structuredContent"]["output_sha256"]=="'"$FULL"'" and o["result"]["structuredContent"]["exit_code"]==0'
R5=$(res "$BOX/out1" 5)
check timeout_reported q "$R5" 'o["result"]["structuredContent"]["exit_code"]==124 and o["result"]["structuredContent"]["timed_out"] is True'
check timeout_is_prompt python3 -c 'import sys; assert float(sys.argv[1]) < 20' "$elapsed"
# The pattern must not match this check's own command line (Linux pgrep sees
# the parent sh -c), hence the bracket.
check timeout_leaves_no_process sh -c "! pgrep -f 'verify[-]orphan-$$' >/dev/null"
R6=$(res "$BOX/out1" 6)
check declared_needs_commit q "$R6" 'o["result"].get("isError") is True'
R7=$(res "$BOX/out1" 7)
check command_or_id_not_both q "$R7" 'o["result"].get("isError") is True'

mkdir -p "$W/.cord"; printf '{"commands":{"unit":"printf \\"unit ok\\\\n\\""}}\n' >"$W/.cord/verify.json"
git -C "$W" add .cord/verify.json; git -C "$W" -c user.email=x@y -c user.name=x commit -q -m declare
req '{"id":"unit"}' >"$BOX/req2"; mcp "$BOX/req2" "$BOX/out2"
R8=$(res "$BOX/out2" 2)
check declared_tier_when_committed q "$R8" 'o["result"]["structuredContent"]["tier"]=="declared" and o["result"]["structuredContent"]["exit_code"]==0'
# The declared command's text is that declared command; given both, they must agree.
req '{"command":" printf \"unit ok\\n\" ","fresh":true}' '{"id":"unit","command":"printf \"unit ok\\n\"","fresh":true}' '{"id":"unit","command":"true"}' >"$BOX/reqtext"
mcp "$BOX/reqtext" "$BOX/outtext"
check declared_text_is_declared q "$(res "$BOX/outtext" 2)" 'o["result"]["structuredContent"]["tier"]=="declared" and o["result"]["structuredContent"]["id"]=="unit"'
check id_and_same_command_accepted q "$(res "$BOX/outtext" 3)" 'o["result"].get("isError") is None and o["result"]["structuredContent"]["id"]=="unit"'
check id_and_other_command_refused q "$(res "$BOX/outtext" 4)" 'o["result"].get("isError") is True'
printf ' ' >>"$W/.cord/verify.json"; mcp "$BOX/req2" "$BOX/out3"
check declared_refused_when_modified q "$(res "$BOX/out3" 2)" 'o["result"].get("isError") is True'
git -C "$W" checkout -q -- .cord/verify.json

# Ran before, not re-run: a new MCP session with the same code and command gets
# the last receipt back; fresh runs again; changed code runs again.
mcp "$BOX/req2" "$BOX/out4"
R9=$(res "$BOX/out4" 2)
check reused_across_sessions q "$R9" 'o["result"]["structuredContent"].get("reused") is True and o["result"]["structuredContent"]["output_sha256"]==json.loads(sys.argv[3])["result"]["structuredContent"]["output_sha256"]' "$R8"
req '{"id":"unit","fresh":true}' >"$BOX/req3"; mcp "$BOX/req3" "$BOX/out5"
check fresh_runs_again q "$(res "$BOX/out5" 2)" 'o["result"]["structuredContent"].get("reused") is None and o["result"]["structuredContent"]["exit_code"]==0'
printf 'x\n' >"$W/changed.txt"; mcp "$BOX/req2" "$BOX/out6"; rm -f "$W/changed.txt"
check changed_code_runs_again q "$(res "$BOX/out6" 2)" 'o["result"]["structuredContent"].get("reused") is None'

# The host observes the already recorded native receipt. Without explicit task
# attribution, it cannot publish that execution as this host task's success.
cmd() { python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]];print([x["command"] for e in h for x in e["hooks"] if "cord-plg" in x["command"]][-1])' "$H/$J_HOOK" "$J_ROOT" "$1"; }
hook() { (cd "$W" && HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" sh -c "$(cmd "$1")") 2>>"$BOX/hook.err"; }
: >"$BOX/hook.err"
printf '{"session_id":"v","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | hook SessionStart >/dev/null
feed() { python3 - "$W" "$1" "$2" <<'PY'
import json,sys
w,res,uid=sys.argv[1:]
r=json.loads(res)["result"]
print(json.dumps({"session_id":"v","cwd":w,"hook_event_name":"PostToolUse","tool_name":"mcp__cord-memory__verify",
                  "tool_use_id":uid,"tool_input":{},"tool_response":r["content"][0]["text"]}))
PY
}
feed "$R2" u1 | hook PostToolUse >/dev/null
feed "$R8" u2 | hook PostToolUse >"$BOX/h2.out"
check hook_does_not_reannounce_old_execution sh -c '! grep -q "verification ran:" "$1"' _ "$BOX/h2.out"
check hook_no_errors test ! -s "$BOX/hook.err"
EV=$(ls "$P"/sessions/v/events.jsonl)
check recorded_as_resolved_references python3 -c 'import json,sys; e=[json.loads(l) for l in open(sys.argv[1]) if l.strip()]; v=[x for x in e if x.get("kind")=="verification_observation"]; assert len(v)==2 and all(x["reference_status"]=="resolved" for x in v),v; assert [(x["verification_receipt"]["tier"],x["verification_receipt"]["exit_code"]) for x in v]==[("agent",3),("declared",0)]; assert not any(x.get("kind")=="tool" for x in e)' "$EV"
check observations_do_not_publish_task test ! -e "$P/workspace-checkpoints/active.json"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
