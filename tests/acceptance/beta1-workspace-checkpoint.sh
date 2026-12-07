#!/bin/sh
# User/Agent-facing workspace checkpoint: no Binding or CallId is required.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-workspace-checkpoint.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"
WORK="$BOX/work"
mkdir -p "$PREFIX" "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q
git -C "$WORK" config user.email test@example.invalid
git -C "$WORK" config user.name Test
printf 'one\n' >"$WORK/work.txt"
git -C "$WORK" add work.txt
git -C "$WORK" commit -qm base
CLI="$PREFIX/bin/cord-plg"

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
prefix_seal() {
  python3 - "$1" <<'PY'
import hashlib,os,stat,sys
root=os.path.realpath(sys.argv[1]); h=hashlib.sha256()
for base,dirs,files in os.walk(root,topdown=True,followlinks=False):
    dirs.sort(); files.sort()
    for name in dirs+files:
        path=os.path.join(base,name); rel=os.path.relpath(path,root); st=os.lstat(path)
        h.update(rel.encode()+b"\0"+str(stat.S_IFMT(st.st_mode)).encode()+b"\0"+format(stat.S_IMODE(st.st_mode),"o").encode()+b"\0")
        if stat.S_ISLNK(st.st_mode): h.update(os.readlink(path).encode())
        elif stat.S_ISREG(st.st_mode): h.update(open(path,"rb").read())
        h.update(b"\0")
print(h.hexdigest())
PY
}

printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/create.json" 2>"$BOX/create.err"
check create_without_private_args python3 - "$BOX/create.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["command"]=="checkpoint_create" and o["result"]=="pass"
assert o["checkpoint_kind"]=="workspace_continuation"
assert o["call_id"]=="not_run" and o["receipt"]=="not_run"
assert o["binding"]=="not_run" and o["native_effect"]=="not_run"
assert o["human_action_required"] is False
PY
check create_does_not_create_core_truth sh -c '! find "$1/home" -type f | grep -q .' _ "$PREFIX"

STORE="$PREFIX/workspace-checkpoints"
rm -f "$STORE/.selection-scope-v1.lock"
mkdir "$STORE/.selection-scope-v1.lock"
set +e
(cd "$WORK" && "$CLI" --json start --fresh) >"$BOX/fresh-unavailable.json" 2>"$BOX/fresh-unavailable.err"
fresh_unavailable_ec=$?
set -e
rmdir "$STORE/.selection-scope-v1.lock"
check fresh_storage_unavailable_has_exact_retry python3 - "$BOX/fresh-unavailable.json" "$fresh_unavailable_ec" "$STORE" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert int(sys.argv[2]) != 0
assert o["reason_class"] == "checkpoint_storage_unavailable"
expected = "restore access to the installer-owned Cord PLG checkpoint store %s, then retry cord-plg --json start --fresh" % sys.argv[3]
if len(expected.encode("utf-8")) <= 240:
    assert o["next"] == expected
else:
    assert o["checkpoint_store_scope"] == sys.argv[3]
    assert "checkpoint_store_scope" in o["next"]
    assert o["next"].endswith("then retry cord-plg --json start --fresh")
    assert len(o["next"].encode("utf-8")) <= 240
assert all(o[name] == "not_run" for name in ("binding","call_id","receipt","native_effect"))
PY

rm -rf "$PREFIX/workspace-checkpoints"
chmod 0555 "$PREFIX"
set +e
printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/permission.json" 2>"$BOX/permission.err"
permission_ec=$?
set -e
chmod 0755 "$PREFIX"
check permission_denied_is_retryable_not_doctor python3 - "$BOX/permission.json" "$permission_ec" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert int(sys.argv[2]) != 0
assert o["command"] == "checkpoint_create" and o["result"] == "failed"
assert o["reason"] == "checkpoint_storage_permission_denied"
assert o["human_action_required"] is True
assert o["next"].startswith("grant this host access only to the installer-owned Cord PLG checkpoint store ")
assert "cord-plg --json checkpoint create" in o["next"]
assert "doctor" not in o["next"]
assert all(o[name] == "not_run" for name in ("binding","call_id","receipt","native_effect"))
PY
check permission_denied_does_not_publish test ! -e "$PREFIX/workspace-checkpoints"

printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/permission-retry.json" 2>"$BOX/permission-retry.err"
check same_command_retries_after_prefix_write_access python3 - "$BOX/permission-retry.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["command"] == "checkpoint_create" and o["result"] == "pass"
assert o["checkpoint_kind"] == "workspace_continuation"
assert o["human_action_required"] is False
PY

(cd "$WORK" && "$CLI" --json start) >"$BOX/start.json" 2>"$BOX/start.err"
check receiver_gets_verified_resume python3 - "$BOX/start.json" "$WORK" <<'PY'
import json,os,sys
o=json.load(open(sys.argv[1]))
assert o["command"]=="start" and o["result"]=="ready" and o["mode"]=="resume"
assert o["workspace"]==os.path.realpath(sys.argv[2])
c=o["continuation"]
assert c["kind"]=="workspace_continuation"
assert c["summary"]=="Implement the parser next; tests are already frozen."
assert c["call_id"]=="not_run" and c["receipt"]=="not_run" and c["binding"]=="not_run"
assert c["capsule_locator"].startswith("file://") and c["capsule_sha256"].startswith("sha256:")
PY

ACTIVE="$PREFIX/workspace-checkpoints/active.json"
rm -f "$ACTIVE"
mkdir "$ACTIVE"
set +e
printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/storage.json" 2>"$BOX/storage.err"
storage_ec=$?
set -e
check storage_unavailable_is_retryable_not_doctor python3 - "$BOX/storage.json" "$storage_ec" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert int(sys.argv[2]) != 0
assert o["command"] == "checkpoint_create" and o["result"] == "failed"
assert o["reason"] == "checkpoint_storage_unavailable"
assert o["human_action_required"] is True
assert o["next"].startswith("restore access to the installer-owned Cord PLG checkpoint store ")
assert "cord-plg --json checkpoint create" in o["next"]
assert "doctor" not in o["next"]
assert all(o[name] == "not_run" for name in ("binding","call_id","receipt","native_effect"))
PY
check storage_unavailable_does_not_publish_active_pointer test -d "$ACTIVE"
rmdir "$ACTIVE"
printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/storage-retry.json" 2>"$BOX/storage-retry.err"
check same_command_retries_after_storage_restored python3 - "$BOX/storage-retry.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["command"] == "checkpoint_create" and o["result"] == "pass"
assert o["checkpoint_kind"] == "workspace_continuation"
assert o["human_action_required"] is False
PY

python3 - "$PREFIX" <<'PY'
import hashlib,json,os,sys
p=sys.argv[1]; d=os.path.join(p,"handoffs"); os.mkdir(d,0o700)
cap=os.path.join(d,"protected-capsule.json"); req=os.path.join(d,"protected-request.json")
open(cap,"w").write("{}\n"); open(req,"w").write("{}\n"); os.chmod(cap,0o600); os.chmod(req,0o600)
o={"schema_version":"plg-active-handoff/v1","capsule_path":cap,
   "capsule_sha256":"sha256:"+hashlib.sha256(open(cap,"rb").read()).hexdigest(),"request_path":req}
active=os.path.join(d,"active.json"); open(active,"w").write(json.dumps(o,sort_keys=True,separators=(",",":"))+"\n"); os.chmod(active,0o600)
PY
prefix_seal "$PREFIX" >"$BOX/protected-prefix.before.sha256"
set +e
printf '%s' '{"summary":"replacement","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/conflict-create.json" 2>"$BOX/conflict-create.err"
conflict_create_ec=$?
(cd "$WORK" && "$CLI" --json start) >"$BOX/conflict-start.json" 2>"$BOX/conflict-start.err"
conflict_start_ec=$?
set -e
prefix_seal "$PREFIX" >"$BOX/protected-prefix.after.sha256"
check protected_workspace_create_conflict test "$conflict_create_ec" -ne 0
check protected_workspace_create_conflict_is_truthful python3 - "$BOX/conflict-create.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["reason"] == "legacy Core or protected handoff state is present; migration is not supported"
assert o["human_action_required"] is True
assert all(name not in o for name in ("binding","call_id","receipt","native_effect"))
PY
check dual_active_start_fails_closed test "$conflict_start_ec" -ne 0
check protected_handoff_refusals_preserve_prefix cmp -s "$BOX/protected-prefix.before.sha256" "$BOX/protected-prefix.after.sha256"
rm -rf "$PREFIX/handoffs"

printf 'two\n' >>"$WORK/work.txt"
set +e
(cd "$WORK" && "$CLI" --json start) >"$BOX/drift.json" 2>"$BOX/drift.err"
drift_ec=$?
set -e
# M2 ⓪: uncommitted edits are the basis moving forward — a resume that names it
check dirty_resumes_named test "$drift_ec" -eq 0
check dirty_resume_shape python3 - "$BOX/drift.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["result"]=="ready" and o["mode"]=="resume" and o["human_action_required"] is False
assert o["continuation"]["basis_moved"]["reason"]=="workspace_dirty_drift"
PY

set +e
(cd "$WORK" && "$CLI" checkpoint create --request "$BOX/missing.json") >"$BOX/partial.out" 2>"$BOX/partial.err"
partial_ec=$?
set -e
check partial_private_args_rejected test "$partial_ec" -ne 0

"$CLI" --lang en checkpoint create --help >"$BOX/help.out" 2>"$BOX/help.err"
check subcommand_help_names_zero_arg sh -c 'grep -q "It only writes PLG continuation memory" "$1" && grep -q "external action. An Agent may pipe one UTF-8 summary" "$1"' _ "$BOX/help.out"
"$CLI" --json checkpoint create --help >"$BOX/help.json" 2>"$BOX/help-json.err"
check json_help_is_one_machine_result python3 - "$BOX/help.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert o["command"]=="checkpoint_create_help" and o["result"]=="pass"
assert "no arguments" in o["reason"] and "cord-plg --json start" in o["reason"]
PY
"$CLI" --lang zh checkpoint create --help >"$BOX/help-zh.out" 2>"$BOX/help-zh.err"
check zh_help_names_zero_arg sh -c 'grep -q "不执行外部操作" "$1" && grep -q "命令不需要参数" "$1" && grep -q "cord-plg --json start" "$1"' _ "$BOX/help-zh.out"
# The native checkpoint/create/start checks above remain the behavioral contract.
check shared_skill_not_distributed sh -c 'test ! -e "$1" && test ! -L "$1" && test ! -e "$2" && test ! -L "$2"' _ "$ROOT/skills/cord-plg/SKILL.md" "$PREFIX/share/skills/cord-plg/SKILL.md"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
