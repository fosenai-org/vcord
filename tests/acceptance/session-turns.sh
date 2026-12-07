#!/bin/sh
# Facts are never dropped across turns or sibling sessions, through the real
# installed hooks, on both session stores.
#
# Claude Code fires Stop at the end of every turn; the second Stop of a turn
# passes and the runtime marks the session ended. The next turn's tool calls
# must still be recorded (the session reopens). Likewise a session started in
# the same workspace infers that open siblings were killed; each sibling's next
# event must still be recorded. v0.8.0 refused both and dropped the events.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/session-turns.XXXXXX")")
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

scenario() {
  store=$1; shift
  H=$BOX/$store/home; P=$BOX/$store/prefix; W=$BOX/$store/work
  mkdir -p "$H/.local/bin" "$H/$J_HOME" "$W"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
  HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" "$PACK/install" --verbose --prefix "$P" "$@" >"$BOX/$store/install.out" 2>&1
  check "${store}_installed" grep -q '^ready: pass$' "$BOX/$store/install.out"
  git -C "$W" init -q; git -C "$W" -c user.email=x@y -c user.name=x commit -q --allow-empty -m base
  W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$W")
  cmd() { python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]];print([x["command"] for e in h for x in e["hooks"] if "cord-plg" in x["command"]][-1])' "$H/$J_HOOK" "$J_ROOT" "$1"; }
  hook() { ev=$1; sid=$2; extra=${3:-}
    printf '{"session_id":"%s","cwd":"%s","hook_event_name":"%s","source":"startup","tool_name":"Read","tool_input":{"file_path":"%s/x"},"tool_response":{}%s}' "$sid" "$W" "$ev" "$W" "$extra" \
      | (cd "$W" && HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" sh -c "$(cmd "$ev")") 2>>"$BOX/$store/hook.err"; }
  tools() { python3 - "$P" "$1" <<'PY'
import json,os,sys
p,sid=sys.argv[1:]
rows=[json.loads(l) for l in open(os.path.join(p,"sessions",sid,"events.jsonl")) if l.strip()]
print(sum(1 for r in rows if r.get("kind")=="tool"))
PY
  }
  : >"$BOX/$store/hook.err"

  # a conversation with three turns: tool, Stop (asks to save), Stop (passes), next turn…
  hook SessionStart conv >/dev/null
  for turn in 1 2 3; do
    hook PostToolUse conv >/dev/null
    hook Stop conv >/dev/null
    hook Stop conv ',"stop_hook_active":true' >/dev/null
  done
  check "${store}_every_turn_recorded" test "$(tools conv)" = 3
  # parallel agents in one workspace: each start infers the previous ones ended
  for s in a b c d; do hook SessionStart "sib-$s" >/dev/null; done
  for s in a b c d; do hook PostToolUse "sib-$s" >/dev/null & done; wait
  check "${store}_every_sibling_recorded" test "$(tools sib-a)$(tools sib-b)$(tools sib-c)$(tools sib-d)" = 1111
  check "${store}_no_refusal_logged" sh -c '! grep -q "session is closed" "$1"' _ "$BOX/$store/hook.err"
  # a host retry of the same tool call (same tool_use_id) is recorded once
  hook SessionStart retry >/dev/null
  hook PostToolUse retry ',"tool_use_id":"toolu_retry_1"' >/dev/null
  hook PostToolUse retry ',"tool_use_id":"toolu_retry_1"' >/dev/null
  hook PostToolUse retry ',"tool_use_id":"toolu_retry_2"' >/dev/null
  check "${store}_retry_recorded_once" test "$(tools retry)" = 2
  check "${store}_retry_not_refused" sh -c '! grep -q "conflicts" "$1"' _ "$BOX/$store/hook.err"
}

# File sessions are the only store (the SQLite store is retired).
scenario files

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
