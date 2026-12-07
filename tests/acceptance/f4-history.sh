#!/bin/sh
# F4 (Cord-F4设计): each user prompt goes into the session log through the
# host's prompt hook, and one history query returns this work's earlier
# record verbatim — across sessions — by kind, text and last N, from the CLI
# and from MCP memory_start's `history` argument. The prompt hook is installed
# only for a host whose adapter declares it.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/f4.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=f4\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
hook() { printf '%s' "$2" | (cd "$WORK" && "$CLI" hook "$1") 2>>"$BOX/hook.err" || true; }
round() { # session, prompt, test output
  printf '{"session_id":"%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$1" "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
  hook user-prompt "$(printf '{"session_id":"%s","cwd":"%s","hook_event_name":"UserPromptSubmit","prompt":"%s"}' "$1" "$W" "$2")" >"$BOX/prompt.out"
  hook post-tool "$(printf '{"session_id":"%s","cwd":"%s","tool_name":"Bash","tool_input":{"command":"python3 -m unittest -q"},"tool_response":{"stdout":"","stderr":"%s"}}' "$1" "$W" "$3")" >/dev/null
}
: >"$BOX/hook.err"
round r1 "Round 1: the footer is 16 bytes, big-endian" 'Ran 2 tests in 0.01s\n\nOK\n'
printf '{"objective":"storage engine","constraints":[],"stage":"round 1","unresolved":[],"evidenceRefs":[],"next":"round 2"}' | (cd "$WORK" && "$CLI" --json memory save) >/dev/null 2>&1
round r2 "Round 2: add range deletes; keep the round 1 footer format" 'Ran 3 tests in 0.01s\n\nOK\n'

# The prompt hook adds nothing but S1's once-per-session ask to register a
# task structure (none exists here); it never echoes the prompt.
check prompt_hook_adds_only_structure_ask python3 -c 'import json,sys;t=open(sys.argv[1]).read();c=json.loads(t)["hookSpecificOutput"]["additionalContext"] if t.strip() else "";assert c=="" or ("structure_delta" in c and "Round 2" not in c),c' "$BOX/prompt.out"
check hooks_no_errors test ! -s "$BOX/hook.err"
H=$( (cd "$WORK" && "$CLI" --json memory history --kind prompt) 2>/dev/null)
check prompts_verbatim_across_sessions python3 -c 'import json,sys;h=json.loads(sys.argv[1]);t=[e["text"] for e in h["entries"]];assert t==["Round 1: the footer is 16 bytes, big-endian","Round 2: add range deletes; keep the round 1 footer format"],t;assert [e["session"] for e in h["entries"]]==["r1","r2"]' "$H"
check grep_finds_text python3 -c 'import json,sys;h=json.loads(sys.argv[1]);assert h["matched"]==2 and all("footer" in e["text"] for e in h["entries"]),h' "$( (cd "$WORK" && "$CLI" --json memory history --grep FOOTER) 2>/dev/null)"
check last_n python3 -c 'import json,sys;h=json.loads(sys.argv[1]);assert h["shown"]==1 and h["entries"][0]["text"].startswith("Round 2"),h' "$( (cd "$WORK" && "$CLI" --json memory history --kind prompt --last 1) 2>/dev/null)"
check verifications_and_saves_in_history python3 -c 'import json,sys;h=json.loads(sys.argv[1]);k=[e["kind"] for e in h["entries"]];assert k.count("verification")==2 and k.count("prompt")==2,k' "$( (cd "$WORK" && "$CLI" --json memory history) 2>/dev/null)"
check text_view sh -c '(cd "$1" && "$2" memory history --kind prompt) | grep -q "prompt: Round 1: the footer is 16 bytes"' _ "$WORK" "$CLI"
check bad_kind_refused sh -c '! (cd "$1" && "$2" --json memory history --kind gossip) >/dev/null 2>&1' _ "$WORK" "$CLI"

# MCP: memory_start with history returns the same record.
python3 - "$W" >"$BOX/mcp.in" <<'PY'
import json,sys
w=sys.argv[1]
for i,m in enumerate([("initialize",{"protocolVersion":"2025-06-18"}),
                      ("tools/call",{"name":"memory_start","arguments":{"workspace":w,"history":{"kind":"prompt","last":5}}}),
                      ("tools/call",{"name":"memory_start","arguments":{"workspace":w,"history":{"kind":"gossip"}}})]):
    print(json.dumps({"jsonrpc":"2.0","id":i,"method":m[0],"params":m[1]}))
PY
(cd "$WORK" && "$CLI" mcp) <"$BOX/mcp.in" >"$BOX/mcp.out" 2>/dev/null || true
check mcp_history_returns_prompts python3 -c 'import json,sys;r=[json.loads(l) for l in open(sys.argv[1])];x=next(m for m in r if m.get("id")==1)["result"];t=json.dumps(x);assert "Round 1: the footer" in t and "Round 2" in t,t[:300]' "$BOX/mcp.out"
check mcp_bad_kind_is_an_error python3 -c 'import json,sys;r=[json.loads(l) for l in open(sys.argv[1])];x=next(m for m in r if m.get("id")==2)["result"];assert x.get("isError") is True,x' "$BOX/mcp.out"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
