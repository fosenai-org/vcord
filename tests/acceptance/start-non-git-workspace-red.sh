#!/bin/sh
# A non-Git current directory is not a ready Cord PLG coding workspace.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=${START_READINESS_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/start-readiness.XXXXXX")}
mkdir -p "$BOX"
BOX=$(CDPATH= cd -- "$BOX" && pwd -P)
[ -n "${START_READINESS_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"
NON_GIT="$BOX/not-a-git-workspace"
GIT_WORKSPACE="$BOX/git-workspace"
mkdir -p "$PREFIX/home" "$NON_GIT" "$GIT_WORKSPACE"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"

git -C "$GIT_WORKSPACE" init -q
git -C "$GIT_WORKSPACE" config user.email x@y
git -C "$GIT_WORKSPACE" config user.name x
printf 'base\n' >"$GIT_WORKSPACE/f"
git -C "$GIT_WORKSPACE" add f
git -C "$GIT_WORKSPACE" commit -qm base

ok=0
bad=0
check() {
  name=$1
  shift
  if "$@"; then
    printf 'ok %s\n' "$name"
    ok=$((ok + 1))
  else
    printf 'not ok %s\n' "$name" >&2
    bad=$((bad + 1))
  fi
}

expect_workspace_not_git() {
  output=$1
  status=$2
  expected_next=$3
  python3 - "$output" "$status" "$expected_next" <<'PY'
import json,sys
obj=json.load(open(sys.argv[1],encoding="utf-8"))
assert int(sys.argv[2]) != 0
# W2: the refusal also says where saved work is (a bounded list) and whether
# the scan was complete; nothing else may be added.
recent = obj.pop("workspaces_recent")
assert isinstance(recent, list) and len(recent) <= 5
assert obj.pop("scan_complete") is True
assert obj.pop("scan_skipped_unreadable") == 0
assert obj == {
    "command": "start",
    "result": "failed",
    "disposition": "human_action_required",
    "reason_class": "workspace_not_git",
    "human_action_required": True,
    "next": sys.argv[3],
    "call_id": "",
    "receipt_query": "not_run",
    "receipt": "not_run",
}
PY
}

BARE_NEXT='change to a canonical Git workspace and rerun cord-plg --json start'
FRESH_NEXT='change to a canonical Git workspace and rerun cord-plg --json start --fresh'

# Arm A: absence of recovery state must not turn a plain directory into a
# ready/fresh coding workspace.
set +e
(cd "$NON_GIT" && "$CLI" --json start) >"$BOX/no-state.json" 2>"$BOX/no-state.err"
NO_STATE_RC=$?
set -e
check no_state_fails_closed expect_workspace_not_git "$BOX/no-state.json" "$NO_STATE_RC" "$BARE_NEXT"
check no_state_does_not_claim_ready sh -c '! grep -Fq '"'"'"result":"ready"'"'"' "$1"' _ "$BOX/no-state.json"

# Arm B: a healthy retained checkpoint remains byte-identical and must not be
# blamed when the current directory itself is outside Git.
printf '%s' '{"summary":"retained","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$GIT_WORKSPACE" && "$CLI" --json checkpoint create) >"$BOX/checkpoint.json"
ACTIVE="$PREFIX/workspace-checkpoints/active.json"
CAPSULE=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/checkpoint.json")
(cd "$GIT_WORKSPACE" && "$CLI" --json start --fresh) >"$BOX/selection.json"
cp "$ACTIVE" "$BOX/active.before"
cp "$CAPSULE" "$BOX/capsule.before"

set +e
(cd "$NON_GIT" && "$CLI" --json start) >"$BOX/retained.json" 2>"$BOX/retained.err"
RETAINED_RC=$?
set -e
check retained_state_reports_current_directory expect_workspace_not_git "$BOX/retained.json" "$RETAINED_RC" "$BARE_NEXT"
check retained_state_not_blamed sh -c '! grep -Fq "fresh selection is untrustworthy" "$1"' _ "$BOX/retained.json"
check retained_pointer_unchanged cmp -s "$ACTIVE" "$BOX/active.before"
check retained_capsule_unchanged cmp -s "$CAPSULE" "$BOX/capsule.before"

# Arm C: explicit fresh is Owner intent, but it still cannot select a directory
# that has not first been proven to be a Git workspace.
set +e
(cd "$NON_GIT" && "$CLI" --json start --fresh) >"$BOX/explicit-fresh.json" 2>"$BOX/explicit-fresh.err"
EXPLICIT_FRESH_RC=$?
set -e
check explicit_fresh_requires_git expect_workspace_not_git "$BOX/explicit-fresh.json" "$EXPLICIT_FRESH_RC" "$FRESH_NEXT"
check explicit_fresh_retains_pointer cmp -s "$ACTIVE" "$BOX/active.before"
check explicit_fresh_retains_capsule cmp -s "$CAPSULE" "$BOX/capsule.before"

# Arm D: the human, agent and hook views say the same thing; the agent view
# leaves its diagnostic record naming this directory.
set +e
(cd "$NON_GIT" && "$CLI" --lang en start) >"$BOX/text.out" 2>"$BOX/text.err"
TEXT_RC=$?
(cd "$NON_GIT" && "$CLI" start --agent) >"$BOX/agent.md" 2>"$BOX/agent.err"
AGENT_RC=$?
set -e
check text_refusal_fails sh -c '[ "$1" -ne 0 ]' _ "$TEXT_RC"
check text_refusal_lines grep -qx "Reason: workspace_not_git" "$BOX/text.out"
check text_refusal_next grep -qx "Next: $BARE_NEXT" "$BOX/text.out"
check agent_refusal_fails sh -c '[ "$1" -ne 0 ]' _ "$AGENT_RC"
check agent_refusal_reason grep -qx -- "- reason: workspace_not_git" "$BOX/agent.md"
check agent_refusal_next grep -qx -- "- next: $BARE_NEXT" "$BOX/agent.md"
check agent_refusal_not_verified grep -q "This workspace is not verified" "$BOX/agent.md"
check agent_record_names_directory python3 - "$PREFIX/ledger/projections.jsonl" "$NON_GIT" <<'PY'
import json,sys
rows=[json.loads(l) for l in open(sys.argv[1],encoding="utf-8") if '"kind":"projection"' in l]
r=rows[-1]
assert (r["trigger"],r["result"],r["reason_class"],r["workspace"],r["head"])==("agent","failed","workspace_not_git",sys.argv[2],None), r
PY

# A host-wide SessionStart hook stays silent in an unrelated directory, and in
# a directory holding workspaces lists the work saved below it, loading nothing.
printf '{"session_id":"s-non-git","hook_event_name":"SessionStart"}' \
  | (cd "$NON_GIT" && "$CLI" start --hook) >"$BOX/hook.out" 2>"$BOX/hook.err"
# W2: an unbound SessionStart outside any workspace is told where saved work
# is (bounded, not loaded) instead of nothing; the pointer is untouched.
check hook_outside_workspace_lists_saved_work grep -q "Saved work elsewhere" "$BOX/hook.out"
check hook_outside_workspace_names_the_workspace grep -q "^- $GIT_WORKSPACE  (" "$BOX/hook.out"
check hook_outside_workspace_loads_nothing grep -q "nothing was loaded" "$BOX/hook.out"
printf '{"session_id":"s-container","hook_event_name":"SessionStart"}' \
  | (cd "$BOX" && "$CLI" start --hook) >"$BOX/container.out" 2>"$BOX/container.err"
check container_lists_work_below grep -q "^- $GIT_WORKSPACE  (" "$BOX/container.out"
check container_loads_nothing grep -q "Nothing was loaded." "$BOX/container.out"
check container_pointer_unchanged cmp -s "$ACTIVE" "$BOX/active.before"

# Arm E: a save outside Git is refused as that, not as a broken installation.
set +e
printf '%s' '{"stage_note":"here"}' | (cd "$NON_GIT" && "$CLI" --json memory save --merge) >"$BOX/save.json" 2>"$BOX/save.err"
SAVE_RC=$?
set -e
check save_outside_git_refused python3 - "$BOX/save.json" "$SAVE_RC" <<'PY'
import json,sys
o=json.load(open(sys.argv[1],encoding="utf-8"))
assert int(sys.argv[2])!=0 and o["result"]=="failed" and o["reason_class"]=="workspace_not_git", o
assert o["next"]=="change to a canonical Git workspace and save there", o
PY

# Arm F: without git, start says to restore git (not "not a workspace").
NO_GIT_PATH="$BOX/no-git-path"
mkdir -p "$NO_GIT_PATH"
for dir in /usr/local/bin /usr/bin /bin /usr/sbin /sbin; do
  [ -d "$dir" ] || continue
  for tool in "$dir"/*; do
    name=${tool##*/}
    [ "$name" != git ] && [ ! -e "$NO_GIT_PATH/$name" ] && ln -s "$tool" "$NO_GIT_PATH/$name" || true
  done
done
set +e
(cd "$NON_GIT" && PATH="$NO_GIT_PATH" "$CLI" --json start) >"$BOX/no-git.json" 2>"$BOX/no-git.err"
NO_GIT_RC=$?
set -e
check start_without_git_names_git python3 - "$BOX/no-git.json" "$NO_GIT_RC" <<'PY'
import json,sys
o=json.load(open(sys.argv[1],encoding="utf-8"))
assert int(sys.argv[2])!=0 and o["reason_class"]=="git_unavailable", o
assert o["next"]=="install or restore git and rerun cord-plg --json start", o
PY

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
