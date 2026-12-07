#!/bin/sh
# WI-A negative contract. It exercises the installed dev-fixture CLI only.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${WI_A_NEG_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/wi-a-negative.XXXXXX")}
mkdir -p "$BOX"; BOX=$(CDPATH= cd -- "$BOX" && pwd -P)
[ -n "${WI_A_NEG_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
H="$BOX/home" P="$BOX/prefix" A="$BOX/a" B="$BOX/b"
NATIVE=${PLG_TEST_NATIVE_DIR:?PLG_TEST_NATIVE_DIR must name the standalone native pair}/cord-plg-native
PACK="$BOX/pack"
mkdir -p "$H/.local/bin" "$A" "$B"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
bash "$PRODUCT_ROOT/scripts/make-private-pack.sh" --native "$NATIVE" --out "$PACK" --lang en >/dev/null
HOME="$H" PATH="$H/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin" "$PACK/install" --prefix "$P" >"$BOX/install.out" 2>"$BOX/install.err"
C="$P/bin/cord-plg"
repo() { git -C "$1" init -q; git -C "$1" config user.email x@y; git -C "$1" config user.name x; printf '%s\n' "$2" >"$1/f"; git -C "$1" add f; git -C "$1" commit -qm base; }
repo "$A" a; repo "$B" b
ok=0 bad=0
pass() { printf 'ok %s\n' "$1"; ok=$((ok+1)); }
fail() { printf 'not ok %s\n' "$1" >&2; bad=$((bad+1)); }
assert_json() { python3 - "$@" <<'PY'
import json,sys
path,field,want=sys.argv[1:]; obj=json.load(open(path))
assert obj.get(field)==want, (field,obj.get(field),want)
PY
}
# 2026-09-16 (sticky note per room): a pre-scope global pointer that belongs to
# another workspace is not a record for the caller. The caller starts fresh and
# never inherits it; the other workspace's capsule stays retained.
fresh_not_inherited() {
  name=$1 dir=$2
  set +e; (cd "$dir" && "$C" --json start) >"$BOX/$name.json" 2>"$BOX/$name.err"; ec=$?; set -e
  if [ "$ec" -eq 0 ] && assert_json "$BOX/$name.json" mode fresh && ! grep -F continuation "$BOX/$name.json" >/dev/null && [ "$(active_digest)" = "$AD" ]; then pass "$name"; else fail "$name"; fi
}
blocked() {
  name=$1 dir=$2 class=$3 next=${4:-}
  set +e; (cd "$dir" && "$C" --json start) >"$BOX/$name.json" 2>"$BOX/$name.err"; ec=$?; set -e
  # start's public JSON exposes its precise reason as reason_class; it has no
  # duplicate reason field. Create failures below assert their public reason.
  if [ "$ec" -ne 0 ] && assert_json "$BOX/$name.json" reason_class "$class" \
    && { [ -z "$next" ] || { assert_json "$BOX/$name.json" next "$next" && ! grep -F doctor "$BOX/$name.json" >/dev/null; }; }; then pass "$name"; else fail "$name"; fi
}
create() { printf '%s' '{"summary":"x","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$1" && "$C" --json checkpoint create); }
active_digest() { python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$ACTIVE"; }
create "$A" >"$BOX/a1.json"; CAP1=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/a1.json")
git -C "$A" commit --allow-empty -qm next; create "$A" >"$BOX/a2.json"
CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/a2.json")
set -- "$P/workspace-checkpoints/selections/v1/"*/active.json
[ "$#" -eq 1 ] && [ -f "$1" ] || { printf 'not ok scoped_active_precondition\n' >&2; exit 1; }
ACTIVE=$1; AD=$(active_digest)
cp "$CAP" "$BOX/cap.good"; cp "$CAP1" "$BOX/parent.good"; cp "$ACTIVE" "$BOX/active.good"
restore() { cp "$BOX/cap.good" "$CAP"; cp "$BOX/parent.good" "$CAP1"; cp "$BOX/active.good" "$ACTIVE"; }
retains_active() { [ "$(active_digest)" = "$AD" ] && cmp -s "$CAP" "$BOX/cap.good" && cmp -s "$CAP1" "$BOX/parent.good"; }

# A worktree shares a repository but is still a different workspace.
git -C "$A" worktree add -q "$BOX/other" -b wi-a-other
FOREIGN_NEXT='preserve the selected checkpoint; ask the Owner to choose: return to its workspace and run cord-plg --json start, or confirm independent work here before cord-plg --json start --fresh'
DIRTY_HEAD_NEXT="the saved basis is not contained in the current one (rewind, rewrite or another line); preserve the selected checkpoint and ask the Owner before running cord-plg --json checkpoint create"
if [ "$(git -C "$A" rev-parse --path-format=absolute --git-common-dir)" = "$(git -C "$BOX/other" rev-parse --path-format=absolute --git-common-dir)" ] && [ "$(git -C "$A" rev-parse --path-format=absolute --git-dir)" != "$(git -C "$BOX/other" rev-parse --path-format=absolute --git-dir)" ]; then fresh_not_inherited same_repo_different_worktree "$BOX/other"; else fail same_repo_different_worktree_precondition; fi
set +e; create "$BOX/other" >"$BOX/other-create.json" 2>"$BOX/other-create.err"; ec=$?; set -e
if [ "$ec" -eq 0 ] && assert_json "$BOX/other-create.json" result pass && [ "$(active_digest)" = "$AD" ] && python3 -c 'import json,sys; c=json.load(open(json.load(open(sys.argv[1]))["capsule_locator"][7:])); assert c["lineage"]["kind"]=="independent"' "$BOX/other-create.json"; then pass same_repo_worktree_create_retains_active; else fail same_repo_worktree_create_retains_active; fi

ln -s "$A" "$BOX/a-link"; set +e; create "$BOX/a-link" >"$BOX/symlink.json" 2>"$BOX/symlink.err"; ec=$?; set -e
if [ "$ec" -ne 0 ] && assert_json "$BOX/symlink.json" reason directory_untrusted && [ "$(active_digest)" = "$AD" ]; then pass workspace_symlink_rejected; else fail workspace_symlink_rejected; fi
blocked workspace_symlink_start "$BOX/a-link" workspace_path_untrusted 'return to the canonical, non-symlink workspace path and rerun cord-plg --json start'
retains_active || fail workspace_symlink_start_retains_active

# Each action is a fixture mutation, not a second implementation of validation.
tamper() { restore; python3 "$ROOT/tests/acceptance/wi-a-negative-mutate.py" "$1" "$CAP" "$CAP1" "$ACTIVE"; blocked "$1" "$A" "$2" "${3:-}"; restore; retains_active || fail "$1_retains_old_capsules"; }
tamper identity_missing capsule_identity_invalid
tamper identity_extra capsule_identity_invalid
tamper identity_wrong_type capsule_identity_invalid
tamper identity_duplicate_key duplicate_json_key
tamper fingerprint_mismatch checkpoint_workspace_mismatch "$FOREIGN_NEXT"
tamper common_dir_mismatch checkpoint_workspace_mismatch "$FOREIGN_NEXT"
tamper worktree_git_dir_mismatch checkpoint_workspace_mismatch "$FOREIGN_NEXT"
tamper lineage_missing capsule_lineage_invalid
tamper lineage_extra capsule_lineage_invalid
tamper lineage_wrong_kind capsule_lineage_invalid
tamper lineage_duplicate_key duplicate_json_key
tamper parent_missing file_unavailable
tamper parent_raw_digest_mismatch parent_capsule_digest_mismatch
tamper parent_head_mismatch parent_head_mismatch
tamper parent_schema_invalid capsule_schema

# Same-path replacement and root rewrite cannot be distinguished by the saved
# locality tuple. Refuse ordinary start; do not silently inherit OR declare
# fresh. Owner-explicit fresh remains the recovery path (PR139 repair).
OLD_HEAD=$(git -C "$A" rev-parse HEAD); mv "$A/.git" "$BOX/a-old-git"; git -C "$A" init -q
git -C "$A" config user.email x@y; git -C "$A" config user.name x; git -C "$A" add f; git -C "$A" commit -qm replacement; NEW_HEAD=$(git -C "$A" rev-parse HEAD)
if [ "$OLD_HEAD" != "$NEW_HEAD" ] && [ -d "$BOX/a-old-git" ]; then
  blocked same_path_repository_replacement "$A" workspace_identity_drift
  { retains_active && cmp -s "$ACTIVE" "$BOX/active.good"; } || fail same_path_repository_replacement_retains_state
else
  fail same_path_repository_replacement_precondition
fi
rm -rf "$A/.git"; mv "$BOX/a-old-git" "$A/.git"

# Saved workspace loss and Git state drift each have their own reason class.
mv "$A" "$BOX/a-gone"; fresh_not_inherited deleted_workspace "$B"; mv "$BOX/a-gone" "$A"
# M2 ⓪: the basis moving forward (uncommitted edits, commits on the same line) resumes and names it;
# a rewind behind the saved head continues as a named rewind (combined plan G), never forward.
resumed() { name=$1 dir=$2 reason=$3; set +e; (cd "$dir" && "$C" --json start) >"$BOX/$name.json" 2>"$BOX/$name.err"; ec=$?; set -e
  if [ "$ec" -eq 0 ] && assert_json "$BOX/$name.json" mode resume && python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));m=o["continuation"]["basis_moved"];assert m["reason"]==sys.argv[2] and m["forward"] is True' "$BOX/$name.json" "$reason"; then pass "$name"; else fail "$name"; fi; }
printf dirty >>"$A/f"; resumed dirty_forward_resumes "$A" workspace_dirty_drift; git -C "$A" checkout -- f
BRANCH=$(git -C "$A" symbolic-ref --short HEAD); git -C "$A" checkout -q --detach; resumed detached_same_content_resumes "$A" workspace_branch_drift; git -C "$A" checkout -q "$BRANCH"   # H1: a ref name never decides
git -C "$A" commit --allow-empty -qm head; resumed head_forward_resumes "$A" workspace_head_drift
create "$A" >/dev/null; git -C "$A" reset -q --hard HEAD~1
set +e; (cd "$A" && "$C" --json start) >"$BOX/head_rewind.json" 2>"$BOX/head_rewind.err"; ec=$?; set -e
if [ "$ec" -eq 0 ] && python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));m=o["continuation"]["basis_moved"];assert o["mode"]=="resume" and m["relation"]=="rewind" and m["forward"] is False' "$BOX/head_rewind.json"; then pass head_rewind_resumes_named; else fail head_rewind_resumes_named; fi
restore
printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
