#!/bin/sh
# M2 ⓪/⓪b: the basis moving forward along the same line is work, not an accident,
# and "the same line" is decided by content, not by the ref name. Uncommitted
# edits, commits that descend from the saved head, a squash-merged PR followed by
# `checkout main`, a detached/other ref at a head that contains the saved work —
# all resume (with continuation.basis_moved and the three tiers); a rewind behind
# the saved head, a rewrite with different content, a diverged sibling, another
# workspace, and a dataset version change still stop with their own reason class.
# A resume writes nothing to the store.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/dg.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=dg\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"; STORE="$PREFIX/workspace-checkpoints"
git -C "$WORK" init -q -b main; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
start() { (cd "$WORK" && "$CLI" --json start); }
snap() { (cd "$STORE" && find . -type f | sort | xargs shasum -a 256 2>/dev/null | shasum -a 256); }
save() { printf '%s' "$1" | (cd "$WORK" && "$CLI" --json memory save >/dev/null); }

save '{"objective":"o","constraints":["k"],"stage":"s","unresolved":["u"],"evidenceRefs":[{"locator":"f","sha256":"sha256:'"$(shasum -a 256 "$WORK/f" | cut -c1-64)"'"}],"next":"n"}'
S0=$(snap)
# 1. same state: plain resume, no basis_moved
check same_state_resume J "$(start)" 'assert o["result"]=="ready" and o["mode"]=="resume" and "basis_moved" not in o["continuation"]'
# 2. uncommitted edit: resume, basis_moved dirty, tiers say stale/invalid, store untouched
printf 'y\n' >>"$WORK/f"
out=$(start)
check dirty_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["result"]=="ready" and o["mode"]=="resume" and m["reason"]=="workspace_dirty_drift" and m["forward"] is True and o["human_action_required"] is False'
(cd "$WORK" && "$CLI" start --agent) >"$BOX/dirty.md"
check dirty_tiers sh -c 'grep -q "^### Stage — stale$" "$1" && grep -q "^- invalid: f" "$1" && grep -q "^### Unresolved obligations (never dropped) — fresh$" "$1" && grep -q "state changed since checkpoint" "$1"' _ "$BOX/dirty.md"
check dirty_store_untouched test "$(snap)" = "$S0"
# 3. commit forward: resume, basis_moved head, saved→current shown
git -C "$WORK" commit -qam fwd
out=$(start)
check forward_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["mode"]=="resume" and m["reason"]=="workspace_head_drift" and len(m["saved_head"])==12 and len(m["current_head"])==12 and m["saved_head"]!=m["current_head"]'
check forward_human_line sh -c 'cd "$1" && "$2" --lang en start | grep -q "^Basis moved forward: "' _ "$WORK" "$CLI"
check forward_agent_basis_line sh -c 'cd "$1" && "$2" start --agent | grep -q "^- basis: git .* → now .* (moved)"' _ "$WORK" "$CLI"
check forward_ledger_resume python3 -c 'import json,sys;r=json.loads(open(sys.argv[1]).read().splitlines()[-1]);assert r["result"]=="ready" and r["mode"]=="resume" and r["code_changed"] is True' "$PREFIX/ledger/projections.jsonl"
# 4. several commits forward, still forward
git -C "$WORK" commit -q --allow-empty -m a; git -C "$WORK" commit -q --allow-empty -m b
check many_forward_resumes J "$(start)" 'assert o["mode"]=="resume" and o["continuation"]["basis_moved"]["forward"] is True'
# 4b. a save after the move that only changes the next step carries stage and evidence
# from the earlier head: they stay needs_review (a touched list exists, nothing in it
# changed), while the new next is current; a new stage declaration is current
printf '%s' '{"next":"n2"}' | (cd "$WORK" && "$CLI" --json memory save --merge >/dev/null)
(cd "$WORK" && "$CLI" start --agent) >"$BOX/carried.md"
check carried_stage_not_refreshed sh -c 'grep -q "^### Stage (inherited) — needs_review$" "$1" && grep -q "^### Next (declared) — fresh$\|^### Next — fresh$" "$1" && grep -q "^- note: concluded on an earlier basis" "$1"' _ "$BOX/carried.md"
check carried_evidence_not_refreshed grep -q '^- invalid: f' "$BOX/carried.md"
printf '%s' '{"stage_note":"s-after-move"}' | (cd "$WORK" && "$CLI" --json memory save --merge >/dev/null)
check restated_stage_is_current sh -c 'cd "$1" && "$2" start --agent | grep -q "^### Stage — fresh$"' _ "$WORK" "$CLI"
# 5. rewind behind the saved head (combined plan G): the task continues, the move is
#    named a rewind (never forward), and conclusions from the saved basis are not current
save '{"objective":"o","constraints":["k"],"stage":"s2","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
git -C "$WORK" reset -q --hard HEAD~1
set +e; out=$(start); rc=$?; set -e
check rewind_resumes_as_rewind J "$out" 'm=o["continuation"]["basis_moved"];assert o["result"]=="ready" and o["mode"]=="resume" and m["relation"]=="rewind" and m["forward"] is False'
check rewind_exit_zero test "$rc" -eq 0
check rewind_stage_not_current sh -c 'cd "$1" && "$2" start --agent | grep -q "rewound to an earlier commit" && cd "$1" && "$2" start --agent | grep -q "^### Stage\( (inherited)\)\? — \(needs_review\|stale\)$"' _ "$WORK" "$CLI"
check rewind_save_continues sh -c 'cd "$1" && printf "%s" "{\"next\":\"after-rewind\"}" | "$2" --json memory save --merge | grep -q "\"result\": *\"pass\""' _ "$WORK" "$CLI"
git -C "$WORK" reset -q --hard 'HEAD@{1}'
# the save made after the rewind moved the task's basis back; restore it on the original head
save '{"objective":"o","constraints":["k"],"stage":"s2","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
# 6. (⓪b) a detached head / another ref at the same content is a label change, not a different line:
#    resume, with the ref change reported in basis_moved
git -C "$WORK" checkout -q --detach
out=$(start)
check detached_same_head_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["mode"]=="resume" and m["reason"]=="workspace_branch_drift" and m["saved_line"]=="refs/heads/main" and m["current_line"] is None and m["saved_head"]==m["current_head"]'
git -C "$WORK" checkout -q main
git -C "$WORK" checkout -q -b feature
out=$(start)
check other_branch_same_head_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["mode"]=="resume" and m["current_line"]=="refs/heads/feature"'
check other_branch_human_line sh -c 'cd "$1" && "$2" --lang en start | grep -q "^Basis moved forward: .* (line refs/heads/main → refs/heads/feature)"' _ "$WORK" "$CLI"
# 6b. (⓪b/H1) a sibling with content of its own that the saved line does not have: content lost, fails — the reason is the head, never the ref
printf 'sib\n' >"$WORK/sib"; git -C "$WORK" add sib; git -C "$WORK" commit -qm sibling
git -C "$WORK" checkout -q main; printf 'y\n' >>"$WORK/f"; git -C "$WORK" commit -qam on-main
save '{"objective":"o","constraints":["k"],"stage":"s2b","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
git -C "$WORK" checkout -q feature
set +e; out=$(start); rc=$?; set -e
check diverged_branch_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["result"]=="ready" and o["mode"]=="resume" and m["relation"]=="diverged" and m["forward"] is False'
check diverged_human_line sh -c 'cd "$1" && "$2" --lang en start | grep -q "^Basis moved to another line"' _ "$WORK" "$CLI"
git -C "$WORK" checkout -q main
# 6c. (⓪b) the commonest forward move: work saved on a PR branch, squash-merged, then `checkout main`
git -C "$WORK" checkout -q -b pr
printf 'p1\n' >"$WORK/p"; git -C "$WORK" add p; git -C "$WORK" commit -qm pr-1
printf 'p2\n' >>"$WORK/p"; git -C "$WORK" commit -qam pr-2
save '{"objective":"o","constraints":["k"],"stage":"on-pr","unresolved":["u"],"evidenceRefs":[{"locator":"p"}],"next":"n"}'
git -C "$WORK" checkout -q main; git -C "$WORK" merge -q --squash pr >/dev/null; git -C "$WORK" commit -qm "squash pr (#1)"
out=$(start)
check squash_merge_resumes J "$out" 'm=o["continuation"]["basis_moved"];assert o["result"]=="ready" and o["mode"]=="resume" and m["reason"]=="workspace_head_drift" and m["saved_line"]=="refs/heads/pr" and m["current_line"]=="refs/heads/main" and m["saved_head"]!=m["current_head"]'
check squash_agent_view sh -c 'cd "$1" && "$2" start --agent >"$3" && grep -q "^- basis: git .* → now .* (moved)" "$3" && grep -q "^- \\[0\\] u$" "$3"' _ "$WORK" "$CLI" "$BOX/squash.md"
check squash_ledger_resume python3 -c 'import json,sys;r=json.loads(open(sys.argv[1]).read().splitlines()[-1]);assert r["result"]=="ready" and r["mode"]=="resume"' "$PREFIX/ledger/projections.jsonl"
# the PR branch moved on after the squash: main no longer contains it, so from main the save made there does not resume
git -C "$WORK" checkout -q pr; printf 'p3\n' >>"$WORK/p"; git -C "$WORK" commit -qam pr-3
save '{"objective":"o","constraints":["k"],"stage":"pr-3","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
git -C "$WORK" checkout -q main
set +e; out=$(start); set -e
check squash_then_more_on_pr_resumes_diverged J "$out" 'assert o["mode"]=="resume" and o["continuation"]["basis_moved"]["relation"]=="diverged"'
# …until that work lands on main too (here: cherry-picked — a new sha, the same content)
git -C "$WORK" cherry-pick pr >/dev/null 2>&1 || { git -C "$WORK" checkout -q --theirs p; git -C "$WORK" add p; GIT_EDITOR=true git -C "$WORK" cherry-pick --continue >/dev/null 2>&1; }
check landed_later_resumes J "$(start)" 'm=o["continuation"]["basis_moved"];assert o["mode"]=="resume" and m["saved_line"]=="refs/heads/pr" and m["current_line"]=="refs/heads/main"'
# 7. a rewrite with different content: the saved head is neither an ancestor nor patch-equivalent
printf 'tip\n' >"$WORK/t"; git -C "$WORK" add t; git -C "$WORK" commit -qm tip
save '{"objective":"o","constraints":["k"],"stage":"s3","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
printf 'rewritten\n' >"$WORK/t"; git -C "$WORK" commit -qa --amend -m rewritten
set +e; out=$(start); set -e
check rewritten_history_resumes_diverged J "$out" 'assert o["mode"]=="resume" and o["continuation"]["basis_moved"]["relation"]=="diverged" and o["continuation"]["basis_moved"]["forward"] is False'
# 7b. a re-worded amend keeps the content: patch-equivalent, resumes
git -C "$WORK" reset -q --hard 'HEAD@{1}'; save '{"objective":"o","constraints":["k"],"stage":"s3","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
git -C "$WORK" commit -q --amend -m reworded
check reworded_amend_resumes J "$(start)" 'assert o["mode"]=="resume" and o["continuation"]["basis_moved"]["reason"]=="workspace_head_drift"'
# 8. dataset basis: a re-cleaned file resumes (dirty); a new manifest version resumes as a moved basis (D1)
DS="$BOX/ds"; mkdir -p "$DS"; printf 'a\n' >"$DS/t.csv"
mf() { python3 -c 'import json,hashlib,sys;print(json.dumps({"kind":"cord-dataset-manifest","dataset_id":"d","version":sys.argv[1],"schema_version":"s1","files":[{"path":"t.csv","sha256":"sha256:"+hashlib.sha256(open(sys.argv[2],"rb").read()).hexdigest()}]}))' "$1" "$DS/t.csv" >"$DS/cord-basis.json"; }
mf 1
printf '{"objective":"o","constraints":[],"stage":"s","unresolved":["qc"],"evidenceRefs":[],"next":"n"}' | (cd "$DS" && "$CLI" --json memory save >/dev/null)
printf 'b\n' >"$DS/t.csv"
check dataset_dirty_resumes sh -c 'cd "$1" && "$2" --json start | python3 -c "import json,sys;o=json.load(sys.stdin);assert o[\"mode\"]==\"resume\" and o[\"continuation\"][\"basis_moved\"][\"reason\"]==\"workspace_dirty_drift\""' _ "$DS" "$CLI"
mf 2
set +e; out=$(cd "$DS" && "$CLI" --json start); set -e
check dataset_version_bump_resumes_moved J "$out" 'assert o["result"]=="ready" and o["mode"]=="resume" and o["continuation"]["basis_moved"]["reason"]=="workspace_head_drift"'
# 9. the hook stays quiet-or-useful: a forward resume renders in hook mode (not silent, not a failure)
save '{"objective":"o","constraints":["k"],"stage":"s4","unresolved":["u"],"evidenceRefs":[],"next":"n"}'
git -C "$WORK" commit -q --allow-empty -m forward-again
(cd "$WORK" && "$CLI" start --hook </dev/null) >"$BOX/hook.md" 2>&1 || true
check hook_forward_renders grep -q '^- mode: resume$' "$BOX/hook.md"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
