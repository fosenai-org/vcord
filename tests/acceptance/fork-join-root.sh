#!/bin/sh
# Fork/join admission reads a task's lineage root from the generation facts:
# no ancestor walk under the publication lock, strict fallback otherwise.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d)")
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
. "$ROOT/tests/acceptance/lib/prefix.sh"
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=fork-join-root\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_WORK_ID CORD_PLG_TIMING
python3 -B - "$BOX" <<'PY'
import copy, fcntl, hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
box=Path(sys.argv[1]); prefix=box/'prefix'; work=box/'work'; work.mkdir()
cli=str(prefix/'bin/cord-plg'); store=prefix/'workspace-checkpoints'; facts=store/'.task-generation-v1'
checks=[]
def check(name, condition):
    checks.append((name,bool(condition)))
    print(('ok ' if condition else 'not ok ')+name,flush=True)
def call(args, payload=None, wid=None):
    return subprocess.run([cli,'--json',*([] if wid is None else ['--work-id',wid]),*args],cwd=work,
        env={**os.environ,'CORD_PLG_TIMING':'1'},input=None if payload is None else json.dumps(payload),
        text=True,capture_output=True,timeout=300)
def obj(p):
    try:return json.loads(p.stdout)
    except ValueError:return {}
def counters(p):
    traces=[]
    for line in p.stderr.splitlines():
        try:t=json.loads(line)
        except ValueError:continue
        if isinstance(t,dict) and t.get('schema')=='cord-plg-timing/v1':traces.append(t)
    return traces[-1].get('counters',{}) if traces else {}
def ok(p):return p.returncode==0 and obj(p).get('result',obj(p).get('status'))=='pass'
def head(wid):
    data=obj(call(['start'],wid=wid))
    for key in ('continuation','retained_checkpoint'):
        if data.get(key,{}).get('capsule_sha256'):return data[key]['capsule_sha256']
def location(d):return store/d[7:]/'capsule.json'
def save(wid, note):return call(['memory','save','--merge'],{'stage_note':note},wid)
for args in [('init','-q'),('config','user.email','x@y'),('config','user.name','x')]:
    subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)
(work/'f').write_text('base\n');subprocess.run(['git','add','f'],cwd=work,check=True)
subprocess.run(['git','commit','-qm','base'],cwd=work,check=True)
parent=obj(call(['start','--new-task']))['work_id']
assert ok(call(['memory','save'],dict(objective='root fixture',constraints=[],stage='s',unresolved=[],evidenceRefs=[],next='n'),parent))
forked=call(['memory','fork'],{'kind':'fork','expected_parent':head(parent)},parent)
assert ok(forked),forked.stdout
child=obj(forked)['work_id']
assert ok(save(child,'child progress 1'))

p=save(child,'child progress 2'); c=counters(p)
check('child_save_reads_root_from_generation',ok(p) and c.get('fork_join.generation_roots',0)>=1
      and c.get('fork_join.chain_reads',0)==0 and c.get('fork_join.chain_fallbacks',0)==0)

# A valid-looking fact that names another task's root must not hide the child
# from the parent's completion check: the work_id cross-check refuses it.
prior=json.loads(location(head(child)).read_text())['lineage']['parent_capsule_sha256']
parent_head=head(parent)
# Another task's genuine lineage root: passes every check except the work_id one.
parent_root=json.loads((facts/f'{parent_head[7:]}.json').read_bytes())['body']['generation']
assert 'kind' in json.loads(location(parent_root).read_text())['lineage']
assert json.loads(location(parent_root).read_text())['lineage']['kind'] not in ('resume','join')
# Same bytes the native writes (key order included); only the root changes.
forged=facts/f'{prior[7:]}.json'; genuine=forged.read_bytes()
body=json.loads(genuine)['body']; assert body['head']==prior and body['generation']!=parent_root
body['generation']=parent_root
raw=json.dumps(body,separators=(',',':')).encode()
forged.write_text(json.dumps({'sha256':'sha256:'+hashlib.sha256(raw).hexdigest(),'body':body},separators=(',',':')));forged.chmod(0o600)
closed=call(['memory','close'],wid=parent); c=counters(closed)
# The forged fact was accepted as a fact (only the cross-check refuses it).
check('forged_root_of_another_task_cannot_hide_open_child',closed.returncode!=0
      and 'child_tasks_not_returned' in closed.stdout+closed.stderr and head(parent)==parent_head
      and c.get('fork_join.chain_fallbacks',0)==1)
forged.write_bytes(genuine)

# Cold facts (gc, upgrade, a skipped publication) are settled before the lock.
shutil.rmtree(facts)
p=save(child,'after cache loss'); c=counters(p)
check('cold_child_parent_is_settled_before_the_lock',ok(p) and c.get('generation.rebuilds',0)>=1
      and c.get('fork_join.generation_roots',0)>=1 and c.get('fork_join.chain_reads',0)==0)
p=save(child,'warm again'); c=counters(p)
check('settled_child_stays_warm',ok(p) and c.get('generation.source_reads',0)==0 and c.get('fork_join.chain_reads',0)==0)

# A long child chain: one settling walk, then saves read no ancestors.
tip=head(child); base=json.loads(location(tip).read_text())
pointers=[q for q in store.rglob('*.json') if q.is_file() and (lambda v: isinstance(v,dict) and v.get('schema_version')=='cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256')==tip)((lambda t: json.loads(t) if t.startswith('{') else {})(q.read_text()))]
assert pointers
def put(c):
    raw=(json.dumps(c,ensure_ascii=False,sort_keys=True,separators=(',',':'))+'\n').encode()
    d='sha256:'+hashlib.sha256(raw).hexdigest();q=location(d);q.parent.mkdir(mode=0o700,exist_ok=True);q.write_bytes(raw);q.chmod(0o600);return d
ids=[tip]
for i in range(300):
    c=copy.deepcopy(base);c['summary']='synthetic child node %d'%i
    c['lineage']={'kind':'resume','parent_capsule_sha256':ids[-1],'parent_head':base['workspace_identity']['head']}
    ids.append(put(c))
for q in pointers:
    v=json.loads(q.read_text());v.update(capsule_sha256=ids[-1],capsule_path=str(location(ids[-1])));q.write_text(json.dumps(v)+'\n');q.chmod(0o600)
# Interrupt the settle deterministically: node 150's fact path cannot be written.
# Facts are published root first, so the root side survives and the next
# settle resumes above it instead of starting over (a killed host call too).
fact=lambda d: facts/f'{d[7:]}.json'
blocker=fact(ids[150]); blocker.mkdir(mode=0o700); (blocker/'occupied').write_text('x')
p=save(child,'long chain first save'); c=counters(p)
check('interrupted_settle_keeps_root_side_progress',ok(p) and c.get('generation.publication_failures',0)>=1
      and fact(ids[149]).is_file() and not fact(ids[151]).exists() and not fact(ids[300]).exists())
shutil.rmtree(blocker)
p=save(child,'long chain resumed settle'); c=counters(p)
# 152 originals in batches of 64: three durability barriers, not 152.
check('settle_makes_originals_durable_in_batches',c.get('generation.settle_barriers',0)==3)
check('next_settle_resumes_above_progress',ok(p) and c.get('generation.source_reads',0)==152
      and c.get('fork_join.chain_reads',0)==0 and c.get('fork_join.generation_roots',0)>=1)
p=save(child,'long chain warm save'); c=counters(p)
check('long_chain_save_reads_no_ancestor',ok(p) and c.get('generation.source_reads',0)==0
      and c.get('fork_join.chain_reads',0)==0 and c.get('fork_join.generation_roots',0)>=1)

# A live audit holds the facts lock: the save walks the chain instead of waiting.
fd=os.open(store/'.task-generation-v1.lock',os.O_CREAT|os.O_RDWR,0o600)
try:
    fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
    p=save(child,'during audit'); c=counters(p)
    check('live_audit_save_falls_back_to_chain',ok(p) and c.get('fork_join.chain_fallbacks',0)>=1
          and c.get('fork_join.chain_reads',0)>=300)
finally:
    os.close(fd)
p=save(child,'after audit'); c=counters(p)
check('after_audit_save_is_warm_again',ok(p) and c.get('fork_join.chain_reads',0)==0 and c.get('fork_join.generation_roots',0)>=1)

# Saves no longer re-verify every ancestor; damage is the audit's to report.
middle=location(ids[150]); kept=middle.read_bytes(); middle.unlink()
p=save(child,'middle ancestor missing')
check('missing_middle_ancestor_does_not_fail_warm_save',ok(p))
audit=call(['memory','audit-generation'])
check('audit_reports_missing_middle_ancestor',audit.returncode!=0 and 'task_generation_audit_failed' in audit.stdout)
p=save(child,'after failed audit')
check('failed_audit_routes_save_to_strict_walk',p.returncode!=0)
middle.write_bytes(kept);middle.chmod(0o600)
repaired=call(['memory','audit-generation'])
p=save(child,'repaired'); c=counters(p)
check('repaired_and_audited_save_is_warm',repaired.returncode==0 and ok(p) and c.get('fork_join.chain_reads',0)==0)

# Join: each child's origin is read from its facts too.
assert call(['memory','close','--carry-over'],wid=child).returncode==0
joined=call(['memory','join'],{'kind':'join','expected_parent':head(parent),'children':[{'work_id':child,'capsule_sha256':head(child)}]},parent)
c=counters(joined)
# Join's own history reads (consumed, the child's chain) stay linear until B1b.
check('join_reads_child_origin_from_generation',ok(joined) and c.get('fork_join.generation_roots',0)>=2
      and c.get('fork_join.chain_fallbacks',0)==0)
p=call(['memory','close'],wid=parent)
check('returned_child_lets_parent_close',p.returncode==0)
# Too large is monotone: once a head is known oversize, warming never re-walks
# it, and a head above it is judged with one read (here: the node limit).
big=obj(call(['start','--new-task']))['work_id']
assert ok(call(['memory','save'],dict(objective='oversize fixture',constraints=[],stage='s',unresolved=[],evidenceRefs=[],next='n'),big))
low=head(big); seed=json.loads(location(low).read_text())
selected=[q for q in store.rglob('*.json') if q.is_file() and (lambda t: t.startswith('{') and json.loads(t).get('schema_version')=='cord-plg-workspace-checkpoint-pointer/v1' and json.loads(t).get('capsule_sha256')==low)(q.read_text())]
assert selected
chain_ids=[low]
for i in range(8300):  # above the shared node limit (8192)
    c=copy.deepcopy(seed);c['summary']='oversize node %d'%i
    c['lineage']={'kind':'resume','parent_capsule_sha256':chain_ids[-1],'parent_head':seed['workspace_identity']['head']}
    chain_ids.append(put(c))
def select_big(d):
    for q in selected:
        v=json.loads(q.read_text());v.update(capsule_sha256=d,capsule_path=str(location(d)));q.write_text(json.dumps(v)+'\n');q.chmod(0o600)
select_big(chain_ids[-1])
first=save(big,'oversize first'); c=counters(first)
marker=facts/f'{chain_ids[-1][7:]}.oversize'
check('oversize_head_is_marked_once',c.get('generation.warm_oversize',0)==1 and marker.is_file())
again=save(big,'oversize again'); c=counters(again)
check('marked_oversize_head_is_not_walked_again',c.get('generation.source_reads',0)==0 and c.get('generation.rebuilds',0)==0)
above=copy.deepcopy(seed);above['summary']='above oversize'
above['lineage']={'kind':'resume','parent_capsule_sha256':chain_ids[-1],'parent_head':seed['workspace_identity']['head']}
select_big(put(above))
third=save(big,'above oversize'); c=counters(third)
check('head_above_oversize_parent_is_judged_with_one_read',c.get('generation.warm_oversize',0)==1
      and c.get('generation.source_reads',0)==0 and c.get('generation.rebuilds',0)==0)
failed=sum(not v for _,v in checks)
print(f'summary pass={len(checks)-failed} failed={failed}')
raise SystemExit(bool(failed))
PY
