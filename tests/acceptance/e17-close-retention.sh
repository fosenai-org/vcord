#!/bin/sh
# E17: a finished work closes (memory close / terminal workflow phase); the next
# session here starts fresh with the closed work retained and its carried-over
# obligations named; a save after close is new independent work; prune moves
# superseded capsules to archive/ where they stay readable.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/e17.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=e17\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"; STORE="$PREFIX/workspace-checkpoints"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
save() { printf '%s' "$1" | (cd "$WORK" && "$CLI" --json memory save); }
F='"objective":"work one","constraints":["c"],"evidenceRefs":[],"next":"n"'
save "{$F,\"stage\":\"s1\",\"unresolved\":[\"u1\"]}" >/dev/null
save "{$F,\"stage\":\"s2\",\"unresolved\":[\"u1\"]}" >/dev/null
save "{$F,\"stage\":\"s3\",\"unresolved\":[\"u1\"]}" >"$BOX/s3.json"

# 1. close needs carry-over when obligations are open; with it, the capsule is closed
set +e; out=$(cd "$WORK" && "$CLI" --json memory close); rc=$?; set -e
check close_refuses_open_obligations python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert sys.argv[2]!="0" and o["reason"]=="close_needs_carry_over"' "$out" "$rc"
out=$(cd "$WORK" && "$CLI" --json memory close --carry-over)
check close_with_carry_over python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="pass"' "$out"
CLOSED=$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["capsule_locator"][7:])' "$out")
check closed_capsule_marked python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["closed"]["carry_over"] is True and len(c["closed"]["head"])==40 and c["lineage"]["kind"]=="resume"' "$CLOSED"
check ls_marks_closed sh -c 'cd "$1" && "$2" memory ls | grep -q "closed"' _ "$WORK" "$CLI"
check ledger_origin_close grep -q '"origin":"memory_close"' "$PREFIX/ledger/projections.jsonl"

# 2. the next session here is fresh, with the finished work retained and obligations carried
(cd "$WORK" && "$CLI" --json start) >"$BOX/start.json"
check start_after_close_is_fresh python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="fresh" and "continuation" not in o' "$BOX/start.json"
check start_names_previous python3 -c 'import json,sys;p=json.load(open(sys.argv[1]))["previous"];assert p["carried_over"]==["u1"] and p["objective"]=="work one" and p["capsule_locator"].startswith("file://") and len(p["closed_head"])==12' "$BOX/start.json"
check start_retains_closed python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["retained_checkpoint"]["capsule_locator"][7:]==sys.argv[2]' "$BOX/start.json" "$CLOSED"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/agent.md"
check agent_view_previous_section sh -c 'grep -q "^## Previous work here is finished (nothing inherited)$" "$1" && grep -q "^  - u1$" "$1" && ! grep -q "^## Continuation" "$1"' _ "$BOX/agent.md"
check agent_previous_before_facts python3 -c 'import sys;t=open(sys.argv[1]).read();assert t.index("## Previous work")<t.index("## Fresh workspace facts")' "$BOX/agent.md"
out=$(cd "$WORK" && "$CLI" start --hook | wc -l | tr -d ' ')
check hook_not_silent_after_close test "$out" -gt 3
(cd "$WORK" && "$CLI" start) >"$BOX/human.txt"
check human_start_after_close grep -q 'previous work here is finished' "$BOX/human.txt"

# 3. saving after close is new, independent work; the closed capsule stays
save "{\"objective\":\"work two\",\"constraints\":[],\"stage\":\"s\",\"unresolved\":[\"u1 (carried)\"],\"evidenceRefs\":[],\"next\":\"n\"}" >"$BOX/two.json"
check save_after_close_pass python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["result"]=="pass"' "$BOX/two.json"
TWO=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/two.json")
check save_after_close_independent python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["lineage"]["kind"]=="independent" and "closed" not in c' "$TWO"
check closed_capsule_still_there test -f "$CLOSED"
(cd "$WORK" && "$CLI" --json start) >"$BOX/start2.json"
check new_work_resumes python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["mode"]=="resume" and "previous" not in o' "$BOX/start2.json"

# 4. a terminal workflow phase closes the capsule by itself
W2="$BOX/work2"; mkdir -p "$W2"; git -C "$W2" init -q; git -C "$W2" config user.email x@y; git -C "$W2" config user.name x
printf 'x\n' >"$W2/f"; git -C "$W2" add f; git -C "$W2" commit -qm base; printf 'plan\n' >"$W2/plan.md"
for p in frame plan execute verify; do
  printf '%s' "{\"phase\":\"$p\",\"objective\":\"o\",\"constraints\":[],\"stage\":\"s\",\"unresolved\":[\"p1\"],\"evidenceRefs\":[{\"locator\":\"plan.md\"}],\"next\":\"n\"}" | (cd "$W2" && "$CLI" --json memory save) >/dev/null
done
out=$(printf '%s' '{"phase":"finish","objective":"o","constraints":[],"stage":"done","unresolved":[],"evidenceRefs":[{"locator":"plan.md"},{"locator":"f","note":"tests"}],"next":"n"}' | (cd "$W2" && "$CLI" --json memory save))
FIN=$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["capsule_locator"][7:])' "$out")
check terminal_phase_closes python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["workflow"]["phase"]=="finish" and c["closed"]["carry_over"] is False' "$FIN"
(cd "$W2" && "$CLI" --json start) >"$BOX/start3.json"
check finished_workflow_starts_fresh python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["mode"]=="fresh" and o["previous"]["carried_over"]==[]' "$BOX/start3.json"

# 4b. a capsule left in a terminal phase before closing existed (no closed key): a plain save is new
# work, not a second close; only the transition into the terminal phase closes
W3="$BOX/work3"; mkdir -p "$W3"; git -C "$W3" init -q; git -C "$W3" config user.email x@y; git -C "$W3" config user.name x
printf 'x\n' >"$W3/f"; git -C "$W3" add f; git -C "$W3" commit -qm base
printf '%s' '{"phase":"frame","objective":"legacy","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$W3" && "$CLI" --json memory save) >"$BOX/w3.json"
W3CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/w3.json")
python3 - "$W3CAP" "$STORE" <<'PY'
import hashlib,json,os,shutil,sys,glob
cap,store=sys.argv[1:]; c=json.load(open(cap))
c["workflow"]["phase"]="finish"; c.pop("closed",None)   # simulate a pre-E17 finish without a closed key
raw=(json.dumps(c,sort_keys=True,separators=(",",":"),ensure_ascii=False)+"\n").encode()
sha=hashlib.sha256(raw).hexdigest(); d=os.path.join(store,sha); os.makedirs(d,mode=0o700); open(os.path.join(d,"capsule.json"),"wb").write(raw); os.chmod(os.path.join(d,"capsule.json"),0o600)
for ptr in glob.glob(os.path.join(store,"selections","*","*","active.json")):
    p=json.load(open(ptr))
    if p["capsule_path"]==cap:
        p["capsule_path"]=os.path.join(d,"capsule.json"); p["capsule_sha256"]="sha256:"+sha; open(ptr,"w").write(json.dumps(p,separators=(",",":")))
PY
out=$(printf '%s' '{"objective":"after legacy finish","constraints":[],"stage":"s","unresolved":["open"],"evidenceRefs":[],"next":"n"}' | (cd "$W3" && "$CLI" --json memory save))
check legacy_terminal_parent_plain_save_is_new_work python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="pass" and "workflow" not in o, o' "$out"
L3=$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["capsule_locator"][7:])' "$out")
check legacy_terminal_parent_new_work_independent python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert c["lineage"]["kind"]=="independent" and "closed" not in c and "workflow" not in c' "$L3"

# 5. retention: prune moves superseded capsules to archive/; referenced ones stay; archived stay readable
(cd "$WORK" && "$CLI" --json memory prune --keep 1 --dry-run) >"$BOX/dry.json"
check prune_dry_run_counts python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["dry_run"] is True and o["archived"]>=1' "$BOX/dry.json"
check prune_dry_run_moves_nothing sh -c '! test -d "$1/archive"' _ "$STORE"
N_BEFORE=$(ls -d "$STORE"/*/ | grep -v selections | wc -l | tr -d ' ')
(cd "$WORK" && "$CLI" --json memory prune --keep 1) >"$BOX/prune.json"
check prune_archives python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["archived"]>=1 and o["result"]=="pass"' "$BOX/prune.json"
check prune_keeps_referenced test -f "$TWO" -a -f "$FIN"
check prune_nothing_deleted test "$(ls -d "$STORE"/*/ "$STORE"/archive/*/ 2>/dev/null | grep -v selections | grep -v 'archive/$' | wc -l | tr -d ' ')" = "$N_BEFORE"
ARCH=$(ls "$STORE/archive" | head -1)
check archived_show_works sh -c 'cd "$1" && "$2" --json memory show "$3" | grep -q "\"result\":\"pass\""' _ "$WORK" "$CLI" "$(printf '%s' "$ARCH" | cut -c1-12)"
check archived_not_in_ls python3 -c 'import json,sys,subprocess;rows=json.loads(subprocess.run([sys.argv[1],"--json","memory","ls"],capture_output=True,text=True,cwd=sys.argv[2],env={**__import__("os").environ,"CORD_PLG_PREFIX":sys.argv[3]}).stdout)["workspaces"];assert all(not r["capsule_sha256"].endswith(sys.argv[4]) for r in rows)' "$CLI" "$WORK" "$PREFIX" "$ARCH"
(cd "$WORK" && "$CLI" --json start) >"$BOX/start4.json"
check start_unaffected_by_prune python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["mode"]=="resume"' "$BOX/start4.json"
# 6. native route only (C8 step 3): start --fresh closes open work and starts;
# plain-text and empty saves are refused; a stored v2 (summary-only) capsule resumes.
if [ -x "$PREFIX/bin/cord-plg-native" ]; then
  W6="$BOX/w6"; mkdir -p "$W6"; git -C "$W6" init -q; git -C "$W6" config user.email x@y; git -C "$W6" config user.name x
  printf 'x\n' >"$W6/f"; git -C "$W6" add f; git -C "$W6" commit -qm base
  printf '%s' '{"objective":"w6 old","constraints":[],"stage":"s","unresolved":["w6u"],"evidenceRefs":[],"next":"n"}' \
    | (cd "$W6" && "$CLI" --json memory save) >/dev/null
  count() { find "$STORE" -maxdepth 1 -type d -name '[0-9a-f]*' | wc -l | tr -d ' '; }
  before=$(count)
  (cd "$W6" && "$CLI" --json start --fresh </dev/null) >"$BOX/fresh1.json"
  check fresh_closes_open_work python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="fresh" and o["previous"]["carried_over"]==["w6u"] and o["previous"]["objective"]=="w6 old"' "$BOX/fresh1.json"
  after_one=$(count)
  (cd "$W6" && "$CLI" --json start --fresh </dev/null) >/dev/null
  check fresh_again_adds_nothing test "$(count)" = "$after_one"
  check fresh_wrote_one_closed_capsule test "$after_one" = "$((before + 1))"
  check fresh_writes_no_fresh_selection sh -c '! grep -rq "workspace-fresh-selection" "$1"' _ "$STORE"
  set +e
  out=$(printf 'plain words\n' | (cd "$W6" && "$CLI" --json memory save)); prc=$?
  eout=$( (cd "$W6" && "$CLI" --json memory save) </dev/null ); erc=$?
  set -e
  check plain_save_refused python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert sys.argv[2]!="0" and o["result"]=="failed" and o["reason"].startswith("fields_json_invalid: plain-text and empty saves are retired")' "$out" "$prc"
  check empty_save_refused python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert sys.argv[2]!="0" and o["reason"].startswith("fields_json_invalid")' "$eout" "$erc"
  # A v2 capsule, as older installs wrote it (the frozen writer in tests/oracle).
  W7="$BOX/w7"; mkdir -p "$W7"; git -C "$W7" init -q; git -C "$W7" config user.email x@y; git -C "$W7" config user.name x
  printf 'x\n' >"$W7/f"; git -C "$W7" add f; git -C "$W7" commit -qm base
  W7=$(CDPATH= cd -- "$W7" && pwd -P)
  sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$W7" text 'Implement the parser next' >"$BOX/v2.json"
  check v2_written python3 -c 'import json,sys;c=json.load(open(json.load(open(sys.argv[1]))["capsule_path"]));assert c["schema_version"].endswith("/v2")' "$BOX/v2.json"
  (cd "$W7" && "$CLI" --json start) >"$BOX/v2-start.json"
  check v2_resumes_on_native python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="resume" and o["continuation"]["summary"]=="Implement the parser next"' "$BOX/v2-start.json"
  printf '%s' '{"stage_note":"after v2"}' | (cd "$W7" && "$CLI" --json memory save --merge) >"$BOX/after-v2.json"
  check v2_parent_then_v3 python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));c=json.load(open(o["capsule_locator"][7:]));assert o["result"]=="pass" and c["schema_version"].endswith("/v3") and c["lineage"]["kind"]=="resume"' "$BOX/after-v2.json"
  # A fresh-selection record (older `start --fresh`): kept, never continued.
  # Plain start refuses with the way out; --fresh starts; a save replaces it.
  W8="$BOX/w8"; mkdir -p "$W8"; git -C "$W8" init -q; git -C "$W8" config user.email x@y; git -C "$W8" config user.name x
  printf 'x\n' >"$W8/f"; git -C "$W8" add f; git -C "$W8" commit -qm base
  W8=$(CDPATH= cd -- "$W8" && pwd -P)
  sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$W8" fresh >"$BOX/fresh-record.json"
  set +e; out=$(cd "$W8" && "$CLI" --json start); rc=$?; set -e
  check retired_record_refused_with_way_out python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert sys.argv[2]!="0" and o["reason_class"]=="checkpoint_format_retired" and "start --fresh" in o["next"] and o["retained_checkpoint"]["capsule_sha256"].startswith("sha256:")' "$out" "$rc"
  out=$(cd "$W8" && "$CLI" --json start --fresh)
  check retired_record_fresh_starts python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="ready" and o["mode"]=="fresh" and "retained_checkpoint" in o' "$out"
  printf '%s' '{"objective":"new work","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$W8" && "$CLI" --json memory save) >"$BOX/replace.json"
  check retired_record_replaced_by_new_work python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));c=json.load(open(o["capsule_locator"][7:]));assert o["result"]=="pass" and c["lineage"]["kind"]=="independent"' "$BOX/replace.json"
  out=$(cd "$W8" && "$CLI" --json start)
  check retired_record_then_resumes_new_work python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="ready" and o["mode"]=="resume"' "$out"
  # The root history rewritten in place: the earlier work belongs to another
  # identity here. Start refuses; --fresh records new work and names the old;
  # saves then continue on a new line; the old capsule is untouched.
  W9="$BOX/w9"; mkdir -p "$W9"; git -C "$W9" init -q; git -C "$W9" config user.email x@y; git -C "$W9" config user.name x
  printf 'a\n' >"$W9/f"; git -C "$W9" add f; git -C "$W9" commit -qm root
  printf '%s' '{"objective":"before rewrite","constraints":[],"stage":"s","unresolved":["u9"],"evidenceRefs":[],"next":"n"}' \
    | (cd "$W9" && "$CLI" --json memory save) >"$BOX/w9-old.json"
  OLD9=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/w9-old.json")
  cp "$OLD9" "$BOX/w9-old.bytes"
  printf 'b\n' >"$W9/f"; git -C "$W9" add f; git -C "$W9" commit -q --amend -m "root rewritten"
  set +e; out=$(cd "$W9" && "$CLI" --json start); rc=$?; set -e
  check rewritten_root_start_refuses python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert sys.argv[2]!="0" and o["reason_class"]=="workspace_identity_drift"' "$out" "$rc"
  out=$(cd "$W9" && "$CLI" --json start --fresh)
  check rewritten_root_fresh_names_old python3 -c 'import json,sys;o=json.loads(sys.argv[1]);old=json.load(open(sys.argv[2]));assert o["result"]=="ready" and o["mode"]=="fresh" and o["retained_checkpoint"]["capsule_sha256"]==old["capsule_sha256"]' "$out" "$BOX/w9-old.json"
  printf '%s' '{"objective":"after rewrite","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
    | (cd "$W9" && "$CLI" --json memory save) >"$BOX/w9-new.json"
  check rewritten_root_then_saves python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["result"]=="pass"' "$BOX/w9-new.json"
  check rewritten_root_old_untouched cmp -s "$OLD9" "$BOX/w9-old.bytes"
fi

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
