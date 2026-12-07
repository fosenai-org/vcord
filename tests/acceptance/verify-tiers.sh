#!/bin/sh
# Verify tiers (CORD_PLG_VERIFY_TIERS=1; off by default until the A/B decides),
# through the real installed MCP server, CLI and hooks:
# - off: the verify description and finishing are as before;
# - on: the description asks for focused runs while iterating and one full run
#   before finishing; finishing needs a pass of each declared full command on
#   the current code (a pass on older code does not count), and says so;
# - on: a declared command run in Bash without a pipe is observed verification;
#   piped, or with tiers off, it is not.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/verify-tiers.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
ADAPTERS=$ROOT/bin/adapters/loading-points
JSON_AD=$(grep -l '"json-hooks"' "$ADAPTERS"/*.json | head -1)
field() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }
J_HOME=$(field "$JSON_AD" 'd["home_dir"]'); J_HOOK=$(field "$JSON_AD" 'd["hook"]["file"]'); J_ROOT=$(field "$JSON_AD" 'd["hook"].get("root_key","hooks")')

H=$BOX/home; P=$BOX/prefix
mkdir -p "$H/.local/bin" "$H/$J_HOME"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" "$PACK/install" --verbose --prefix "$P" >"$BOX/install.out" 2>&1
check installed grep -q '^ready: pass$' "$BOX/install.out"

mkwork() {
  mkdir -p "$1/.cord"; git -C "$1" init -q
  printf '{"commands":{"unit":{"run":"printf '"'"'unit ok\\\\n'"'"'","scope":"focused"},"all":{"run":"printf '"'"'all ok\\\\n'"'"'","scope":"full"}}}\n' >"$1/.cord/verify.json"
  printf 'the plan\n' >"$1/plan.md"; printf 'x\n' >"$1/f"
  git -C "$1" add -A; git -C "$1" -c user.email=x@y -c user.name=x commit -q -m base
  python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$1"
}
OFF=$(mkwork "$BOX/off"); ON=$(mkwork "$BOX/on")
check declared_forms python3 -c 'import json,sys;c=json.load(open(sys.argv[1]))["commands"];assert c["all"]["scope"]=="full" and c["unit"]["run"]=="printf '"'"'unit ok\\n'"'"'"' "$ON/.cord/verify.json"

# run <tiers> <dir> cmd...: the installed CLI/MCP with or without tiers.
run() { t=$1; d=$2; shift 2; (cd "$d" && env HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" CORD_PLG_VERIFY_TIERS="$t" "$@"); }
mcp() { run "$1" "$2" "$P/bin/cord-plg" mcp <"$3" >"$4" 2>"$4.err"; }
req() { python3 - "$@" <<'PY'
import json,sys
calls=[{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}},
       {"jsonrpc":"2.0","id":1,"method":"tools/list"}]
for i,raw in enumerate(sys.argv[1:],2):
    name,args=raw.split(" ",1)
    calls.append({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":name,"arguments":json.loads(args)}})
print("\n".join(json.dumps(c) for c in calls))
PY
}
res() { python3 -c 'import json,sys; r=[json.loads(l) for l in open(sys.argv[1]) if l.strip()]; print(json.dumps(next(x for x in r if x.get("id")==int(sys.argv[2]))))' "$1" "$2"; }
desc() { python3 -c 'import json,sys; o=json.loads(sys.argv[1]); print(next(t["description"] for t in o["result"]["tools"] if t["name"]=="verify"))' "$(res "$1" 1)"; }

F='"objective":"ship X","constraints":["one object"],"stage":"s","next":"n"'
EV='{"locator":"plan.md","note":"plan"}'
save() { t=$1; d=$2; printf '%s' "$3" | run "$t" "$d" "$P/bin/cord-plg" --json memory save; }
wf() { python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));w=o.get("workflow") or {};print(w.get("phase"),w.get("refused"),",".join(w.get("blocking",[])))' "$1"; }
# frame → plan → execute → verify, with the plan's obligation closed on evidence.
to_verify() {
  save "$1" "$2" "{\"phase\":\"frame\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >/dev/null
  save "$1" "$2" "{\"phase\":\"plan\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >/dev/null
  printf 'y\n' >>"$2/f"
  save "$1" "$2" "{\"phase\":\"execute\",$F,\"unresolved\":[\"u1\"],\"evidenceRefs\":[$EV]}" >/dev/null
  save "$1" "$2" "{\"phase\":\"verify\",$F,\"unresolved\":[],\"evidenceRefs\":[$EV,{\"locator\":\"f\",\"note\":\"tests pass\"}]}" >"$BOX/$3.verify.json"
}
FIN="{\"phase\":\"finish\",$F,\"unresolved\":[],\"evidenceRefs\":[$EV,{\"locator\":\"f\",\"note\":\"tests pass\"}]}"

# 1. Tiers off: as before.
req >"$BOX/list-off"; mcp 0 "$OFF" "$BOX/list-off" "$BOX/list-off.out"
check off_description_unchanged sh -c 'printf "%s" "$1" | grep -q "through Cord instead of Bash" && ! printf "%s" "$1" | grep -q focused' _ "$(desc "$BOX/list-off.out")"
to_verify 0 "$OFF" off
check off_reached_verify test "$(wf "$BOX/off.verify.json")" = "verify None "
save 0 "$OFF" "$FIN" >"$BOX/off.finish.json"
check off_finish_needs_no_full_run test "$(wf "$BOX/off.finish.json")" = "finish None "

# 2. Tiers on: the description, and finishing needs a full pass on this code.
req >"$BOX/list-on"; mcp 1 "$ON" "$BOX/list-on" "$BOX/list-on.out"
check on_description_tiers sh -c 'printf "%s" "$1" | grep -q focused && printf "%s" "$1" | grep -q "finishing requires a full" && ! printf "%s" "$1" | grep -q "instead of Bash"' _ "$(desc "$BOX/list-on.out")"
to_verify 1 "$ON" on
check on_reached_verify test "$(wf "$BOX/on.verify.json")" = "verify None "
save 1 "$ON" "$FIN" >"$BOX/on.finish1.json"
check finish_blocked_without_full test "$(wf "$BOX/on.finish1.json")" = "verify phase_blocked full_verification_missing:all"
req 'verify {"id":"all"}' >"$BOX/full"; mcp 1 "$ON" "$BOX/full" "$BOX/full.out"
check full_ran python3 -c 'import json,sys;o=json.loads(sys.argv[1]);s=o["result"]["structuredContent"];assert s["exit_code"]==0 and s["tier"]=="declared" and s.get("reused") is None' "$(res "$BOX/full.out" 2)"
printf 'z\n' >>"$ON/f"
FIN2=$(printf '%s' "$FIN" | sed 's/"stage":"s"/"stage":"s2"/')
save 1 "$ON" "$FIN2" >"$BOX/on.finish2.json"
check full_on_older_code_does_not_count test "$(wf "$BOX/on.finish2.json")" = "verify phase_blocked full_verification_missing:all"
req 'verify {"id":"unit"}' "memory_save {\"workspace\":\"$ON\",\"fields\":{$F,\"stage\":\"s3\",\"unresolved\":[],\"evidenceRefs\":[$EV]},\"phase\":\"finish\"}" >"$BOX/hint"
mcp 1 "$ON" "$BOX/hint" "$BOX/hint.out"
check refusal_says_which_full_to_run python3 -c 'import json,sys;o=json.loads(sys.argv[1]);t=o["result"]["content"][0]["text"];assert "run verify with id all on the current code" in t, t' "$(res "$BOX/hint.out" 3)"
# The full command passed as text counts as the declared full run.
req "verify {\"command\":\"printf 'all ok\\\\n'\"}" >"$BOX/full2"; mcp 1 "$ON" "$BOX/full2" "$BOX/full2.out"
check full_by_text_is_declared python3 -c 'import json,sys;o=json.loads(sys.argv[1]);s=o["result"]["structuredContent"];assert s["tier"]=="declared" and s["id"]=="all", s' "$(res "$BOX/full2.out" 2)"
FIN3=$(printf '%s' "$FIN" | sed 's/"stage":"s"/"stage":"s4"/')
save 1 "$ON" "$FIN3" >"$BOX/on.finish3.json"
check finish_after_full_pass test "$(wf "$BOX/on.finish3.json")" = "finish None "

# 3. Observed: a declared command run in Bash, through the real hook.
cmd() { python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]];print([x["command"] for e in h for x in e["hooks"] if "cord-plg" in x["command"]][-1])' "$H/$J_HOOK" "$J_ROOT" "$1"; }
hook() { run "$1" "$2" sh -c "$(cmd "$3")" 2>>"$BOX/hook.err"; }
bash_event() { python3 -c 'import json,sys; print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":sys.argv[4],"tool_input":{"command":sys.argv[3]},"tool_response":{"stdout":"unit ok\n","stderr":""}}))' "$@"; }
: >"$BOX/hook.err"
for t in 0 1; do
  printf '{"session_id":"b%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$t" "$ON" | hook "$t" "$ON" SessionStart >/dev/null
done
# The hook comments from the second verification on: send each case twice.
twice() { bash_event "$2" "$ON" "$3" "$4a" | hook "$1" "$ON" PostToolUse >/dev/null; bash_event "$2" "$ON" "$3" "$4b" | hook "$1" "$ON" PostToolUse; }
twice 1 b1 "printf 'unit ok\\n'" obs >"$BOX/obs.out"
check observed_when_declared grep -q 'verification ran: pass (unit ok)' "$BOX/obs.out"
printf '{"session_id":"b2","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$ON" | hook 1 "$ON" SessionStart >/dev/null
twice 1 b2 "printf 'unit ok\\n' | cat" pipe >"$BOX/pipe.out"
check piped_not_observed sh -c '! grep -q "verification ran" "$1"' _ "$BOX/pipe.out"
twice 0 b0 "printf 'unit ok\\n'" off >"$BOX/offobs.out"
check tiers_off_not_observed sh -c '! grep -q "verification ran" "$1"' _ "$BOX/offobs.out"
check hook_no_errors test ! -s "$BOX/hook.err"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
