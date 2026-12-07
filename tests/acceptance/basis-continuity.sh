#!/bin/sh
# Basis continuity (session-v1 rule 3; 总清单 D-row "auto-save refusal"):
# a workspace that moved to another line continues (combined plan G), and
# when the saved basis really cannot be placed (its commit is gone) the
# automatic save is refused and the agent is told so once per reason, with
# the runtime's next step, instead of only a ledger row.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/basis.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=basis\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
g() { git -C "$W" "$@"; }
g init -q -b main; g config user.email x@y; g config user.name x
printf 'a\n' >"$W/a.txt"; g add -A; g commit -qm A
g switch -q -c feat; printf 'b\n' >"$W/b.txt"; g add -A; g commit -qm B

ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
: >"$BOX/ctx.log"
session() { printf '{"session_id":"%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$1" "$W" | (cd "$W" && "$CLI" start --hook) >/dev/null 2>&1 || true; }
verify() { # session → the hook's additionalContext ("" when none)
  o=$(printf '{"session_id":"%s","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"python3 -m unittest -q"},"tool_response":{"stdout":"","stderr":"Ran 2 tests in 0.01s\\n\\nOK\\n","exit_code":0},"duration_ms":100}' "$1" "$W" \
    | (cd "$W" && "$CLI" hook post-tool) 2>>"$BOX/hook.err" || true)
  printf '%s\n' "$o" >>"$BOX/ctx.log"
  [ -n "$o" ] && python3 -c 'import json,sys;print(json.loads(sys.argv[1])["hookSpecificOutput"]["additionalContext"])' "$o" || true
}
has() { printf '%s' "$1" | grep -qF -- "$2"; }

# The work is saved on feat (B).
session s1
printf '{"objective":"feature b","constraints":[],"stage":"b done","unresolved":["ship b"],"evidenceRefs":[],"next":"merge"}' | (cd "$W" && "$CLI" --json memory save) >/dev/null
check saved_on_feat sh -c 'cd "$1" && "$2" --json start | grep -q "\"mode\":\"resume\""' _ "$W" "$CLI"

# 0. The workspace moves to a main line that does NOT contain B (another line):
#    the task continues and saves; the move is named, not refused.
g switch -q main; printf 'c\n' >"$W/c.txt"; g add -A; g commit -qm C
check other_line_named_diverged sh -c 'cd "$1" && "$2" --json start | grep -q "\"relation\":\"diverged\""' _ "$W" "$CLI"
session s1b
autos0=$(grep -c '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl" || true)
c=$(verify s1b)
check other_line_continues sh -c '! printf "%s" "$1" | grep -q "NOT saved"' _ "$c"
check other_line_auto_saved test "$(grep -c '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl" || true)" -eq $((autos0 + 1))

# The work is saved on feat (B) again, so step 2 starts from B.
g switch -q feat
printf '{"objective":"feature b","constraints":[],"stage":"b done","unresolved":["ship b"],"evidenceRefs":[],"next":"merge"}' | (cd "$W" && "$CLI" --json memory save) >/dev/null
# 2. A main line that squash-merged B (a new commit, B is not an ancestor):
#    the saved content is contained, so the work continues and saves.
g switch -q -c squashed feat~1; git -C "$W" checkout -q feat -- b.txt; g commit -qm "B (squashed)"
check b_not_ancestor sh -c '! git -C "$1" merge-base --is-ancestor feat HEAD' _ "$W"
session s3
autos() { grep -c '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl" || true; }
before=$(autos)
c=$(verify s3)
check squash_merged_line_continues sh -c '! printf "%s" "$1" | grep -q "NOT saved"' _ "$c"
check squash_merged_line_auto_saved test "$(autos)" -eq $((before + 1))
check squash_merged_line_resumes sh -c 'cd "$1" && "$2" --json start | grep -q "\"mode\":\"resume\""' _ "$W" "$CLI"

# 3. The saved commit is gone (its branch deleted and collected): it cannot be
#    placed, so the automatic save is refused and the agent is told.
g switch -q -c gone; printf 'g\n' >"$W/g.txt"; g add -A; g commit -qm G
printf '{"objective":"feature b","constraints":[],"stage":"g done","unresolved":["ship b"],"evidenceRefs":[],"next":"merge"}' | (cd "$W" && "$CLI" --json memory save) >/dev/null
g switch -q main; g branch -q -D gone; g reflog expire --expire=now --all; g gc -q --prune=now
session s2
c=$(verify s2)
check refusal_said has "$c" "your work state was NOT saved"
check refusal_names_reason has "$c" "workspace_head_unverifiable"
check refusal_gives_next has "$c" "Next: "
c=$(verify s2)
check refusal_said_once sh -c '! printf "%s" "$1" | grep -q "NOT saved"' _ "$c"
# Two refused automatic saves, two rows (a fold that meets the same lost basis is its own row).
check refusal_still_in_ledger sh -c 'grep "\"hook_error\"" "$1" | grep -c "post-tool auto-save" | grep -qx 2' _ "$PREFIX/ledger/projections.jsonl"

[ "$bad" -eq 0 ] || { echo "# hook outputs:"; sed 's/^/# /' "$BOX/ctx.log"; [ -s "$BOX/hook.err" ] && sed 's/^/# err: /' "$BOX/hook.err"; }
printf 'summary pass=%d failed=%d\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
