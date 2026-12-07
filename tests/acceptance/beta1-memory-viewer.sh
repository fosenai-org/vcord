#!/bin/sh
# `cord-plg memory` is the human face of the work memory: list, show, revoke,
# rollback. It never edits capsule bytes; every change is a new capsule written
# through the ordinary checkpoint path. A non-Git container directory lists the
# workspaces with memory below it, once, and loads nothing.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-memory-viewer.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; CONTAINER="$BOX/projects"; WORK="$CONTAINER/app"; OTHER="$CONTAINER/lib"
mkdir -p "$PREFIX/home" "$WORK" "$OTHER"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
for d in "$WORK" "$OTHER"; do
  git -C "$d" init -q; git -C "$d" config user.email t@e.invalid; git -C "$d" config user.name T
  printf 'x\n' >"$d/f"; git -C "$d" add f; git -C "$d" commit -qm base
done
CLI="$PREFIX/bin/cord-plg"
export CORD_PLG_PREFIX="$PREFIX"

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

# empty store
(cd "$WORK" && "$CLI" memory ls) >"$BOX/ls0.out" 2>&1
check ls_empty_is_friendly grep -q 'No work memory yet' "$BOX/ls0.out"
(cd "$WORK" && "$CLI" --json memory ls) >"$BOX/ls0.json" 2>&1
check ls_empty_json_one_object test "$(wc -l <"$BOX/ls0.json" | tr -d ' ')" = 1

# two workspaces with structured continuations
printf '%s' '{"objective":"ship app","constraints":["one object","no PR"],"stage":"half","unresolved":["tests red","docs"],"evidenceRefs":[{"locator":"f","note":"ok"}],"next":"fix tests"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/c1.json"
# a second, unrelated repository registers as independent work first (product rule)
# (older installs: a fresh selection and a plain-text v2 capsule)
# (older records come from the frozen writer in tests/oracle)
OTHER_REAL=$(CDPATH= cd -- "$OTHER" && pwd -P)
sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$OTHER_REAL" fresh >"$BOX/fresh2.json"
sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$OTHER_REAL" text 'plain text for lib' >"$BOX/c2.json"
check second_workspace_checkpoint_pass python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["capsule_sha256"].startswith("sha256:")' "$BOX/c2.json"
SHA1=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$BOX/c1.json")

(cd "$WORK" && "$CLI" memory ls) >"$BOX/ls.out" 2>&1
check ls_lists_both sh -c 'grep -q "/projects/app$" "$1" && grep -q "/projects/lib$" "$1"' _ "$BOX/ls.out"
check ls_marks_current grep -q '^\* .*/projects/app$' "$BOX/ls.out"
check ls_shows_objective grep -q 'ship app' "$BOX/ls.out"
check ls_kind_v3_and_text sh -c 'grep -q " v3 " "$1" && grep -q " text " "$1"' _ "$BOX/ls.out"
(cd "$WORK" && "$CLI" --json memory ls) >"$BOX/ls.json"
check ls_json_shape python3 - "$BOX/ls.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); assert o["command"]=="memory_ls" and len(o["workspaces"])==2
assert sum(1 for w in o["workspaces"] if w["current"])==1
PY

# show: current workspace by default, by sha prefix otherwise
(cd "$WORK" && "$CLI" memory show) >"$BOX/show.out" 2>&1
check show_fields sh -c 'grep -q "^\[0\] one object\|^  \[0\] one object" "$1" && grep -q "^  \[1\] docs" "$1" && grep -q "\[instruction\] fix tests" "$1"' _ "$BOX/show.out"
(cd "$OTHER" && "$CLI" memory show "$(printf %s "$SHA1" | cut -c8-19)") >"$BOX/show2.out" 2>&1
check show_by_sha_prefix grep -q 'ship app' "$BOX/show2.out"
(cd "$OTHER" && "$CLI" memory show zzzz) >"$BOX/show3.out" 2>&1 || true
check show_malformed_sha_fails grep -q 'digest_invalid' "$BOX/show3.out"

# revoke: new capsule, old bytes untouched, selection advanced, lineage resume
CAP1=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/c1.json")
cp "$CAP1" "$BOX/cap1.before"
(cd "$WORK" && "$CLI" memory revoke --unresolved 0 --next "write docs then stop") >"$BOX/rev.out" 2>&1
check revoke_reports_new grep -q 'new continuation sha256:' "$BOX/rev.out"
check revoke_old_bytes_untouched cmp -s "$BOX/cap1.before" "$CAP1"
(cd "$WORK" && "$CLI" memory show) >"$BOX/show4.out" 2>&1
check revoke_item_gone sh -c '! grep -q "tests red" "$1" && grep -q "^  \[0\] docs" "$1"' _ "$BOX/show4.out"
check revoke_next_replaced grep -q 'write docs then stop' "$BOX/show4.out"
check revoke_lineage_resume grep -q 'lineage: resume' "$BOX/show4.out"
check revoke_constraints_kept grep -q '\[1\] no PR' "$BOX/show4.out"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/agent.md" 2>&1
check agent_view_sees_revocation sh -c '! grep -q "tests red" "$1" && grep -q "^- \\[0\\] docs$" "$1"' _ "$BOX/agent.md"

# revoke all obligations -> unknown with owner reason, never an empty list
(cd "$WORK" && "$CLI" memory revoke --unresolved 0) >/dev/null 2>&1
(cd "$WORK" && "$CLI" --json memory show) >"$BOX/show5.json"
check revoke_all_becomes_unknown python3 -c 'import json,sys;u=json.load(open(sys.argv[1]))["capsule"]["fields"]["unresolved"];assert u["state"]=="unknown" and u["reason"]=="all_revoked_by_owner"' "$BOX/show5.json"

# bad index / wrong workspace fail closed, nothing written
N_BEFORE=$(ls "$PREFIX/workspace-checkpoints" | wc -l | tr -d ' ')
set +e
(cd "$WORK" && "$CLI" memory revoke --constraint 9) >"$BOX/bad.out" 2>&1; bad_ec=$?
(cd "$OTHER" && "$CLI" memory rollback "$(printf %s "$SHA1" | cut -c8-19)") >"$BOX/bad2.out" 2>&1; bad2_ec=$?
set -e
check bad_index_fails test "$bad_ec" -ne 0
check bad_index_message grep -q 'index_out_of_range' "$BOX/bad.out"
check rollback_other_workspace_refused sh -c 'test "$1" -ne 0 && grep -q capsule_belongs_to_another_workspace "$2"' _ "$bad2_ec" "$BOX/bad2.out"
check failures_write_nothing test "$(ls "$PREFIX/workspace-checkpoints" | wc -l | tr -d ' ')" = "$N_BEFORE"

# rollback to the first capsule: fields restored, as a new capsule
(cd "$WORK" && "$CLI" memory rollback "$(printf %s "$SHA1" | cut -c8-19)") >"$BOX/rb.out" 2>&1
check rollback_reports_new grep -q 'new continuation sha256:' "$BOX/rb.out"
(cd "$WORK" && "$CLI" memory show) >"$BOX/show6.out" 2>&1
check rollback_restored_fields sh -c 'grep -q "tests red" "$1" && grep -q "fix tests" "$1"' _ "$BOX/show6.out"
check rollback_is_new_capsule sh -c '! grep -q "$2" "$1"' _ "$BOX/rb.out" "$SHA1"

# json mode: exactly one object for every subcommand
for sub in "memory ls" "memory show" "memory revoke --constraint 0"; do
  # shellcheck disable=SC2086
  (cd "$WORK" && "$CLI" --json $sub) >"$BOX/one.json" 2>&1 || true
  check "json_one_object_$(printf %s "$sub" | tr ' -' '__')" test "$(wc -l <"$BOX/one.json" | tr -d ' ')" = 1
done

# container directory: --hook lists workspaces with memory below it, loads nothing, exit 0
set +e
(cd "$CONTAINER" && "$CLI" start --hook) >"$BOX/container.md" 2>&1; c_ec=$?
set -e
check container_exit_zero test "$c_ec" -eq 0
BR=$(git -C "$WORK" rev-parse --abbrev-ref HEAD)
check container_lists_both sh -c 'grep -q "/projects/app  ($2)" "$1" && grep -q "/projects/lib  ($2)" "$1"' _ "$BOX/container.md" "$BR"
check container_loads_nothing grep -q 'Nothing was loaded' "$BOX/container.md"
EMPTY="$BOX/elsewhere"; mkdir -p "$EMPTY"
out=$(cd "$EMPTY" && "$CLI" start --hook; echo "rc=$?")
# W2: with saved work elsewhere, an unrelated directory gets the bounded list
# (not loaded) and exit 0, not silence.
check unrelated_dir_lists_saved_work sh -c 'case "$1" in *"Saved work elsewhere"*"/projects/app"*"rc=0") exit 0;; *) exit 1;; esac' _ "$out"

# a pre-scope global pointer that belongs to another repository must not block this one
LEG="$BOX/legacy-src"; NEW="$BOX/never-seen"; mkdir -p "$LEG" "$NEW"
for d in "$LEG" "$NEW"; do git -C "$d" init -q; git -C "$d" config user.email t@e.invalid; git -C "$d" config user.name T; printf 'x\n' >"$d/f"; git -C "$d" add f; git -C "$d" commit -qm base; done
LEG_REAL=$(CDPATH= cd -- "$LEG" && pwd -P)
sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$LEG_REAL" fresh >/dev/null
sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$LEG_REAL" text 'legacy work' >/dev/null
python3 - "$PREFIX" "$LEG" <<'PY'
import glob,json,os,shutil,sys
root=os.path.join(sys.argv[1],"workspace-checkpoints"); leg=os.path.realpath(sys.argv[2])
for ptr in glob.glob(os.path.join(root,"selections","*","*","active.json")):
    c=json.load(open(json.load(open(ptr))["capsule_path"]))
    if c["workspace_identity"]["workspace"]==leg:
        shutil.copy(ptr,os.path.join(root,"active.json")); os.remove(ptr); os.rmdir(os.path.dirname(ptr))
PY
(cd "$NEW" && "$CLI" --json start) >"$BOX/new.json" 2>&1 || true
check foreign_legacy_pointer_is_absent_not_drift python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="fresh", o' "$BOX/new.json"
out=$(cd "$NEW" && "$CLI" start --hook; echo "rc=$?")
check hook_silent_when_nothing_saved_here test "$out" = "rc=0"
(cd "$LEG" && "$CLI" --json start) >"$BOX/leg.json" 2>&1 || true
check legacy_owner_still_resumes python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="resume", o' "$BOX/leg.json"

# `memory save` is the canonical spelling of `checkpoint create`: same JSON,
# same lineage (resume from the previous capsule), ledger origin memory_save.
printf '{"objective":"saved via memory save","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$NEW" && "$CLI" --json memory save) >"$BOX/save.json" 2>&1 || true
check memory_save_is_checkpoint_create python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["command"]=="checkpoint_create" and o["result"]=="pass", o' "$BOX/save.json"
out=$(printf '%s' '{"summary":"second save","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$NEW" && "$CLI" memory save) 2>&1; echo "rc=$?")
check memory_save_text_mode sh -c 'case "$1" in *"rc=0") ;; *) exit 1;; esac' _ "$out"
(cd "$NEW" && "$CLI" --json start) >"$BOX/after-save.json" 2>&1 || true
check memory_save_then_resume python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="resume", o' "$BOX/after-save.json"
check memory_save_ledger_origin sh -c 'grep -q "\"origin\": *\"memory_save\"" "$1/ledger/projections.jsonl" || grep -q "memory_save" "$1/ledger/projections.jsonl"' _ "$PREFIX"
check help_lists_memory_save sh -c '"$1" help | grep -q "^  memory save"' _ "$CLI"
check help_hides_alias sh -c '! "$1" help | grep -q "^  checkpoint create"' _ "$CLI"
out=$(printf '%s' '{"summary":"alias still works","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$NEW" && "$CLI" checkpoint create) 2>&1 >/dev/null)
check alias_notes_on_stderr_human sh -c 'case "$1" in *"note: use cord-plg memory save"*) ;; *) exit 1;; esac' _ "$out"
out=$(printf '%s' '{"summary":"alias json","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$NEW" && "$CLI" --json checkpoint create) 2>&1 >/dev/null)
check alias_silent_in_json test -z "$out"

# memory ls shows the workflow phase when the capsule has one, nothing otherwise
printf '{"objective":"phased","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$NEW" && "$CLI" --json memory save --phase frame) >/dev/null 2>&1
(cd "$NEW" && "$CLI" --json memory ls) >"$BOX/ls-phase.json"
check ls_json_has_phase python3 -c 'import json,sys;rows=json.load(open(sys.argv[1]))["workspaces"];r=[x for x in rows if x["workspace"]==sys.argv[2]][0];assert r["phase"]=="frame" and r["workflow_spec"]=="coding/v0"; o=[x for x in rows if x["workspace"]==sys.argv[3]][0]; assert o["phase"] is None' "$BOX/ls-phase.json" "$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$NEW")" "$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$LEG")"
(cd "$NEW" && "$CLI" memory ls) >"$BOX/ls-phase.txt"
check ls_text_shows_phase grep -q "phase frame" "$BOX/ls-phase.txt"

# memory show walks the whole history (like git fsck); everyday reads and saves
# check only the edge to the parent, so damage far back is reported, not fatal.
(cd "$NEW" && "$CLI" memory show) >"$BOX/hist.out" 2>&1
check show_history_intact grep -q '^history:   checked, intact$' "$BOX/hist.out"
ROOTCAP=$(python3 - "$PREFIX" "$NEW" <<'PY2'
import json,os,sys
root=os.path.join(sys.argv[1],"workspace-checkpoints"); cur=os.path.realpath(sys.argv[2])
import glob
cap=None
for ptr in glob.glob(os.path.join(root,"selections","*","*","active.json")):
    c=json.load(open(json.load(open(ptr))["capsule_path"]))
    if c["workspace_identity"]["workspace"]==cur: cap=c
chain=[]
while cap["lineage"]["kind"]=="resume":
    d=cap["lineage"]["parent_capsule_sha256"][7:]; chain.append(d)
    cap=json.load(open(os.path.join(root,d,"capsule.json")))
assert len(chain)>=3, chain
print(os.path.join(root,chain[-1],"capsule.json"))
PY2
)
cp "$ROOTCAP" "$BOX/rootcap.bak"; chmod u+w "$ROOTCAP"; printf ' ' >>"$ROOTCAP"
(cd "$NEW" && "$CLI" memory show) >"$BOX/hist2.out" 2>&1
check show_reports_deep_damage grep -q '^history:   CHECK FAILED .*capsule_digest_mismatch' "$BOX/hist2.out"
(cd "$NEW" && "$CLI" --json memory show) >"$BOX/hist2.json" 2>&1
check show_json_lineage_check python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));c=o["history_check"];assert o["result"]=="pass" and c["result"]=="failed" and c["reason"]=="parent_capsule_digest_mismatch", o' "$BOX/hist2.json"
printf '{"stage_note":"after deep damage"}' | (cd "$NEW" && "$CLI" --json memory save --merge) >"$BOX/deep-save.json" 2>&1 || true
check deep_damage_does_not_stop_save python3 -c 'import json,sys;o=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1]);assert o["result"]=="pass", o' "$BOX/deep-save.json"
(cd "$NEW" && "$CLI" --json start) >"$BOX/deep-start.json" 2>&1 || true
check deep_damage_does_not_stop_resume python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="resume", o' "$BOX/deep-start.json"
cp "$BOX/rootcap.bak" "$ROOTCAP"
(cd "$NEW" && "$CLI" --json memory show "$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_path"].split("/")[-2][:16])' "$BOX/hist2.json")") >"$BOX/hist3.json" 2>&1
check show_by_sha_skips_history_walk python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["history_check"]["result"]=="not_run", o' "$BOX/hist3.json"

# product stays runtime-neutral
check core_names_no_host sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$ROOT/bin/lib/plg-memory.sh"

# the container list reaches four directory levels below the container, not five
DEEP="$BOX/deep"; NEAR="$DEEP/a/b/c/d"; FAR="$NEAR/e"
for d in "$NEAR" "$FAR"; do
  mkdir -p "$d"; git -C "$d" init -q; git -C "$d" config user.email t@e.invalid; git -C "$d" config user.name T
  printf 'x\n' >"$d/f"; git -C "$d" add f; git -C "$d" commit -qm base
  printf '%s' '{"objective":"deep","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
    | (cd "$d" && "$CLI" --json checkpoint create) >/dev/null
done
(cd "$DEEP" && "$CLI" start --hook) >"$BOX/deep.md" 2>&1 || true
check container_lists_four_levels_down grep -q '/deep/a/b/c/d  (' "$BOX/deep.md"
check container_skips_five_levels_down sh -c '! grep -q "/deep/a/b/c/d/e" "$1"' _ "$BOX/deep.md"
(cd "$DEEP/a" && "$CLI" start --hook) >"$BOX/deep-a.md" 2>&1 || true
check container_lists_it_from_one_level_closer grep -q '/deep/a/b/c/d/e  (' "$BOX/deep-a.md"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
