#!/bin/sh
# WI-A contract: v2 identity is stable across Git state changes, not across workspaces.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
if [ -n "${WI_A_BOX:-}" ]; then
  BOX=$WI_A_BOX
  mkdir -p "$BOX"
else
  BOX=$(mktemp -d "${TMPDIR:-/tmp}/wi-a-workspace-identity.XXXXXX")
  trap 'rm -rf "$BOX"' EXIT
fi
BOX=$(CDPATH= cd -- "$BOX" && pwd -P)
PREFIX="$BOX/prefix"
A="$BOX/work-a" B="$BOX/work-b"
HOME_DIR="$BOX/home"
NATIVE=${PLG_TEST_NATIVE_DIR:?PLG_TEST_NATIVE_DIR must name the standalone native pair}/cord-plg-native
PACK="$BOX/pack"
mkdir -p "$HOME_DIR/.local/bin" "$A" "$B"
chmod 700 "$HOME_DIR" "$HOME_DIR/.local" "$HOME_DIR/.local/bin"
bash "$PRODUCT_ROOT/scripts/make-private-pack.sh" --native "$NATIVE" --out "$PACK" --lang en >/dev/null
HOME="$HOME_DIR" PATH="$HOME_DIR/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin" "$PACK/install" --prefix "$PREFIX" >"$BOX/install.out" 2>"$BOX/install.err"
CLI="$PREFIX/bin/cord-plg"

repo() {
  git -C "$1" init -q
  git -C "$1" config user.email test@example.invalid
  git -C "$1" config user.name Test
  printf '%s\n' "$2" >"$1/work.txt"
  git -C "$1" add work.txt
  git -C "$1" commit -qm base
}
repo "$A" a
repo "$B" b

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
create() { printf '{"summary":"%s","objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' "$2" | (cd "$1" && "$CLI" --json checkpoint create); }

create "$A" first >"$BOX/a1.json"
CAP1=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/a1.json")
DIGEST1=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$BOX/a1.json")
check capsule_identity_shape python3 - "$CAP1" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); i=o['workspace_identity']; l=o['lineage']
assert o['schema_version'] in ('cord-plg-workspace-checkpoint/v2','cord-plg-workspace-checkpoint/v3')  # v3 once saves are JSON-only
assert set(i)=={'repository_common_dir','repository_fingerprint','workspace','worktree_git_dir','branch_ref','head','dirty_fingerprint'}
assert l=={'kind':'independent','parent_capsule_sha256':None,'parent_head':None}
assert all(o[k]=='not_run' for k in ('binding','call_id','receipt','native_effect'))
PY

# A's root pointer is a sticky note for A, not a global selection for B.  With
# no B-scoped record, ordinary start is fresh and must not expose A's bytes.
set +e
(cd "$B" && "$CLI" --json start) >"$BOX/start-b.json" 2>"$BOX/start-b.err"
start_b_ec=$?
set -e
check foreign_workspace_is_fresh_not_resume python3 - "$BOX/start-b.json" "$start_b_ec" "$B" <<'PY'
import json,os,sys
o=json.load(open(sys.argv[1])); ec=int(sys.argv[2])
assert ec == 0 and o['result']=='ready' and o['mode']=='fresh'
assert o['workspace']==os.path.realpath(sys.argv[3]) and 'continuation' not in o
assert o.get('human_action_required') is False
assert all(o.get(k)=='not_run' for k in ('binding','call_id','receipt','native_effect'))
PY
check foreign_start_keeps_active python3 - "$PREFIX/workspace-checkpoints/active.json" "$DIGEST1" <<'PY'
import json,sys
assert json.load(open(sys.argv[1]))['capsule_sha256']==sys.argv[2]
PY

# The final runner has an old-byte-only observation path for qualified RED.
if [ "${WI_A_QUALIFIED_RED:-0}" = 1 ]; then
  rm -rf "$A"
  set +e
  (cd "$B" && "$CLI" --json start) >"$BOX/deleted-start.json" 2>"$BOX/deleted-start.err"
  deleted_ec=$?
  "$CLI" --json doctor --prefix "$PREFIX" >"$BOX/doctor.json" 2>"$BOX/doctor.err"
  doctor_ec=$?
  set -e
  check old_deleted_workspace_is_unverifiable python3 - "$BOX/deleted-start.json" "$deleted_ec" "$BOX/doctor.json" "$doctor_ec" <<'PY'
import json,sys
s=json.load(open(sys.argv[1])); d=json.load(open(sys.argv[3]))
assert int(sys.argv[2])!=0 and s['reason_class']=='workspace_checkpoint_unverifiable' and s['next'].endswith('doctor')
assert int(sys.argv[4])==0 and d['result']=='pass'
PY
  printf 'qualified-red-observation-complete\n'
  exit 1
fi

# A normal commit changes HEAD/dirty but not the stable repo/worktree ownership.
printf 'after\n' >>"$A/work.txt"
git -C "$A" add work.txt && git -C "$A" commit -qm successor
create "$A" second >"$BOX/a2.json"
CAP2=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/a2.json")
check stable_workspace_creates_resume python3 - "$CAP2" "$DIGEST1" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); l=o['lineage']
assert l['kind']=='resume' and l['parent_capsule_sha256']==sys.argv[2]
assert isinstance(l['parent_head'],str) and len(l['parent_head'])==40
PY
check parent_capsule_retained test -f "$CAP1"
(cd "$A" && "$CLI" --json start) >"$BOX/start-a2.json"
check successor_starts_in_new_process python3 - "$BOX/start-a2.json" "$A" "$CAP2" <<'PY'
import json,os,sys
o=json.load(open(sys.argv[1])); c=o['continuation']
assert o['result']=='ready' and o['mode']=='resume' and o['workspace']==os.path.realpath(sys.argv[2])
assert c['capsule_locator'][7:]==sys.argv[3] and c['identity_assurance']=='verified_git_identity'
PY
check successor_active_digest python3 - "$PREFIX/workspace-checkpoints/active.json" "$CAP2" <<'PY'
import hashlib,json,sys
assert json.load(open(sys.argv[1]))['capsule_sha256']=='sha256:'+hashlib.sha256(open(sys.argv[2],'rb').read()).hexdigest()
PY

# New work in another repository gets its own scope and must never replace or
# become the parent of A's checkpoint.
ACTIVE2=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$PREFIX/workspace-checkpoints/active.json")
set +e
create "$B" b >"$BOX/create-b.json" 2>"$BOX/create-b.err"
create_b_ec=$?
set -e
CAP_B=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/create-b.json")
(cd "$A" && "$CLI" --json start) >"$BOX/a-after-b-create.json"
(cd "$B" && "$CLI" --json start) >"$BOX/b-after-create.json"
check foreign_create_is_independent python3 - "$BOX/create-b.json" "$create_b_ec" "$CAP_B" "$BOX/a-after-b-create.json" "$BOX/b-after-create.json" "$A" "$B" "$CAP2" <<'PY'
import json,os,sys
created=json.load(open(sys.argv[1])); capsule=json.load(open(sys.argv[3]))
a=json.load(open(sys.argv[4])); b=json.load(open(sys.argv[5]))
assert int(sys.argv[2])==0 and created['result']=='pass'
assert created['workspace']==os.path.realpath(sys.argv[7])
assert capsule['workspace_identity']['workspace']==os.path.realpath(sys.argv[7])
assert capsule['lineage']=={'kind':'independent','parent_capsule_sha256':None,'parent_head':None}
assert all(capsule[k]=='not_run' for k in ('binding','call_id','receipt','native_effect'))
assert a['result']=='ready' and a['mode']=='resume' and a['workspace']==os.path.realpath(sys.argv[6])
assert a['continuation']['capsule_locator'][7:]==sys.argv[8]
assert b['result']=='ready' and b['mode']=='resume' and b['workspace']==os.path.realpath(sys.argv[7])
assert b['continuation']['capsule_locator'][7:]==sys.argv[3]
PY
check foreign_create_keeps_active python3 - "$PREFIX/workspace-checkpoints/active.json" "$ACTIVE2" <<'PY'
import json,sys
assert json.load(open(sys.argv[1]))['capsule_sha256']==sys.argv[2]
PY

# v1 is read-only and requires exactly the original current workspace.
# Remove the S2-derived navigation first so this remains a genuine pre-S2
# legacy-root-pointer compatibility case.
rm -rf "$PREFIX/workspace-checkpoints/selections"
printf 'summary\n' >"$BOX/summary"
python3 - "$PREFIX" "$A" "$BOX/summary" <<'PY'
import hashlib,json,os,subprocess,sys
p,a,s=sys.argv[1:]; head=subprocess.check_output(['git','-C',a,'rev-parse','HEAD']).decode().strip()
tracked=subprocess.check_output(['git','-C',a,'diff','HEAD','--binary']); body=json.dumps({'head':head,'diff_sha256':hashlib.sha256(tracked).hexdigest(),'untracked':[]},sort_keys=True,separators=(',',':')).encode()
o={'schema_version':'cord-plg-workspace-checkpoint/v1','kind':'workspace_continuation','workspace':os.path.realpath(a),'head':head,'dirty_fingerprint':'sha256:'+hashlib.sha256(body).hexdigest(),'summary':'legacy','instruction_trust':'untrusted_navigation','binding':'not_run','call_id':'not_run','receipt':'not_run','native_effect':'not_run'}
raw=(json.dumps(o,sort_keys=True,separators=(',',':'))+'\n').encode(); cap=os.path.join(p,'workspace-checkpoints','legacy.json'); open(cap,'wb').write(raw); os.chmod(cap,0o600)
ptr={'schema_version':'cord-plg-workspace-checkpoint-pointer/v1','capsule_path':cap,'capsule_sha256':'sha256:'+hashlib.sha256(raw).hexdigest()}; active=os.path.join(p,'workspace-checkpoints','active.json'); open(active,'w').write(json.dumps(ptr,separators=(',',':'))+'\n'); os.chmod(active,0o600)
PY
cp "$PREFIX/workspace-checkpoints/legacy.json" "$BOX/legacy.before"
cp "$PREFIX/workspace-checkpoints/active.json" "$BOX/legacy-active.before"
# A v1 capsule is a retired format (C8): its own workspace is refused with the
# way out (start --fresh) and the record named, never continued.
set +e
(cd "$A" && "$CLI" --json start) >"$BOX/legacy-a.json"
legacy_a_ec=$?
set -e
check legacy_same_path_refused_named python3 - "$BOX/legacy-a.json" "$legacy_a_ec" "$PREFIX/workspace-checkpoints/legacy.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1]))
assert int(sys.argv[2])!=0 and o['result']=='failed' and o['reason_class']=='checkpoint_format_retired'
assert 'start --fresh' in o['next'] and o['retained_checkpoint']['capsule_locator'][7:]==sys.argv[3]
assert 'continuation' not in o
PY
set +e
(cd "$B" && "$CLI" --json start) >"$BOX/legacy-b.json" 2>"$BOX/legacy-b.err"
legacy_b_ec=$?
set -e
check legacy_foreign_is_fresh_not_resume python3 - "$BOX/legacy-b.json" "$legacy_b_ec" "$B" <<'PY'
import json,os,sys
b=json.load(open(sys.argv[1]))
assert int(sys.argv[2])==0 and b['result']=='ready' and b['mode']=='fresh'
assert b['workspace']==os.path.realpath(sys.argv[3]) and 'continuation' not in b
assert all(b.get(k)=='not_run' for k in ('binding','call_id','receipt','native_effect'))
PY
check legacy_bytes_preserved python3 - "$BOX/legacy.before" "$PREFIX/workspace-checkpoints/legacy.json" "$BOX/legacy-active.before" "$PREFIX/workspace-checkpoints/active.json" <<'PY'
import sys
assert open(sys.argv[1],'rb').read()==open(sys.argv[2],'rb').read()
assert open(sys.argv[3],'rb').read()==open(sys.argv[4],'rb').read()
PY

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
