#!/bin/sh
# Production CLI coverage for cross-process default-generation projection.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d)")
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
. "$ROOT/tests/acceptance/lib/prefix.sh"
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=generation-projection\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_WORK_ID CORD_PLG_TIMING
python3 -B - "$BOX" <<'PY'
import copy, hashlib, json, os, subprocess, sys
from pathlib import Path
box=Path(sys.argv[1]); prefix=box/'prefix'; work=box/'work';work.mkdir()
cli=str(prefix/'bin/cord-plg'); checks=[]; observed=[]
def check(name, condition):
    checks.append((name,bool(condition)))
    print(('ok ' if condition else 'not ok ')+name,flush=True)
def call(args, payload=None):
    p=subprocess.run([cli,'--json',*args],cwd=work,env={**os.environ,'CORD_PLG_TIMING':'1'},
        input=None if payload is None else json.dumps(payload),text=True,capture_output=True,timeout=180)
    observed.append((args,p))
    return p
def obj(p):
    try:return json.loads(p.stdout)
    except ValueError:return {}
def counters(p):
    traces=[]
    for line in p.stderr.splitlines():
        try:t=json.loads(line)
        except ValueError:continue
        if t.get('schema')=='cord-plg-timing/v1':traces.append(t)
    assert traces and traces[-1].get('complete'),p.stderr
    return traces[-1].get('counters',{})
for args in [('init','-q'),('config','user.email','x@y'),('config','user.name','x')]:
    subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)
(work/'f').write_text('base\n');subprocess.run(['git','add','f'],cwd=work,check=True)
subprocess.run(['git','commit','-qm','base'],cwd=work,check=True)
saved=call(['memory','save'],dict(objective='generation fixture',constraints=[],stage='progress',unresolved=['still open'],evidenceRefs=[],next='continue'))
assert saved.returncode==0,saved.stdout
initial=obj(saved)['capsule_sha256']; store=prefix/'workspace-checkpoints'
def location(d):return store/d[7:]/'capsule.json'
pointers=[]
for p in store.rglob('*.json'):
    try:v=json.loads(p.read_text())
    except (ValueError,OSError):continue
    if v.get('schema_version')=='cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256')==initial:pointers.append(p)
assert pointers
base=json.loads(location(initial).read_text())
def put(c):
    raw=(json.dumps(c,ensure_ascii=False,sort_keys=True,separators=(',',':'))+'\n').encode()
    d='sha256:'+hashlib.sha256(raw).hexdigest();p=location(d);p.parent.mkdir(mode=0o700,exist_ok=True);p.write_bytes(raw);p.chmod(0o600);return d
def select(d):
    for p in pointers:
        v=json.loads(p.read_text());v.update(capsule_sha256=d,capsule_path=str(location(d)))
        p.write_text(json.dumps(v)+'\n');p.chmod(0o600)
base['summary']='separate scale root'
base['lineage']={'kind':'independent','parent_capsule_sha256':None,'parent_head':None}
ids=[put(base)]
for i in range(1,2000):
    c=copy.deepcopy(base);c['summary']='node '+str(i)
    c['lineage']={'kind':'resume','parent_capsule_sha256':ids[-1],'parent_head':base['workspace_identity']['head']}
    ids.append(put(c))
expected='work-'+hashlib.sha256(('cord-default-task/v1\0'+ids[0]).encode()).hexdigest()[:32]
def task(p):return obj(p).get('task',{}).get('work_id',obj(p).get('work_id'))
for n, correct, suffix, restart in [(1000, 'generation_1000_correct', 'generation_1000_only_new_suffix', 'generation_1000_restart_no_old_reads'), (2000, 'generation_2000_correct', 'generation_2000_only_new_suffix', 'generation_2000_restart_no_old_reads')]:
    select(ids[n-1]); cold=call(['start']); counts=counters(cold)
    check(correct,cold.returncode==0 and task(cold)==expected)
    check(suffix,counts.get('generation.source_reads')==1000)
    warm=call(['start']); counts=counters(warm)
    check(restart,warm.returncode==0 and task(warm)==expected and counts.get('generation.source_reads')==0 and counts.get('generation.hits',0)>0)
# A normal source save publishes the root derivation, without another cold walk.
select(ids[999])
p=call(['memory','save','--merge'],{'stage_note':'new progress','next':'continue'})
check('save_extends_same_generation',p.returncode==0)
head=obj(p).get('capsule_sha256')
# Keep whole-entry controls below the separately retained report node limit.
select(ids[999]); p=call(['memory','save','--merge'],{'stage_note':'incremental progress','next':'continue'})
head=obj(p).get('capsule_sha256'); warm=call(['start'])
check('published_generation_is_warm',p.returncode==0 and warm.returncode==0 and task(warm)==expected and counters(warm).get('generation.source_reads')==0)
view=store/'.task-generation-v1'/f'{head[7:]}.json'
view.write_text('broken cache')
rebuilt=call(['start'])
check('damaged_view_rebuilds_one_node',rebuilt.returncode==0 and task(rebuilt)==expected and counters(rebuilt).get('generation.source_reads')==1)
audit=call(['memory','audit-generation'])
check('explicit_audit_reads_sources',audit.returncode==0 and obj(audit).get('nodes',0)>=2000)
old=location(ids[0]); original=old.read_bytes();old.write_bytes(original.replace(b'separate scale root',b'corrupted scale root'))
bad=call(['memory','audit-generation'])
check('audit_detects_historical_damage',bad.returncode!=0 and 'task_generation_audit_failed' in bad.stdout)
# A damaged retired generation must not block a separate current task.
other=copy.deepcopy(base);other['summary']='healthy independent task';other_id=put(other)
select(other_id); other_start=call(['start'])
check('failed_old_generation_allows_independent_start',other_start.returncode==0 and task(other_start)!=expected)
other_save=call(['memory','save','--merge'],{'stage_note':'other task progresses','next':'continue'})
check('failed_old_generation_allows_independent_save',other_save.returncode==0)
select(head)
# Deleting disposable views cannot remove the separate audit latch.
import shutil
shutil.rmtree(store/'.task-generation-v1')
refused=call(['start'])
check('dropping_views_does_not_clear_failed_audit',refused.returncode!=0 and 'task_generation_audit_required' in refused.stdout)
select(other_id); after_clear=call(['start'])
check('failed_scope_survives_cache_loss_without_global_refusal',after_clear.returncode==0)
other_warm=call(['start'])
check('independent_recovery_remains_warm',other_warm.returncode==0 and counters(other_warm).get('generation.source_reads')==0)
select(head); old.write_bytes(original)
still_refused=call(['start'])
check('repair_without_audit_stays_rejected',still_refused.returncode!=0 and 'task_generation_audit_required' in still_refused.stdout)
repaired=call(['memory','audit-generation']); recovered=call(['start'])
check('repaired_sources_require_successful_audit',repaired.returncode==0 and recovered.returncode==0 and task(recovered)==expected)
new=copy.deepcopy(base);new['summary']='another independent generation';new_id=put(new);select(new_id)
p=call(['start'])
check('independent_root_changes_generation',p.returncode==0 and task(p)!=expected)
check('audit_does_not_change_selection',all(json.loads(p.read_text())['capsule_sha256']==new_id for p in pointers))
# Deterministic cross-process contention: hold the actual per-head rebuild
# lease in this process, then exercise the native child through public start.
import fcntl
leases=store/'.task-generation-builds-v1'; leases.mkdir(mode=0o700,exist_ok=True)
lease=leases/new_id[7:]
fd=os.open(lease,os.O_CREAT|os.O_RDWR,0o600)
try:
    fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
    warm=call(['start'])
    check('warm_process_does_not_wait_for_rebuild_lease',warm.returncode==0 and counters(warm).get('generation.source_reads')==0)
    (store/'.task-generation-v1'/f'{new_id[7:]}.json').unlink()
    busy=call(['start'])
    check('cold_process_returns_retry_without_second_builder',busy.returncode!=0 and 'task_generation_rebuilding' in busy.stdout and all(json.loads(p.read_text())['capsule_sha256']==new_id for p in pointers))
finally:
    os.close(fd)
rebuilt=call(['start'])
check('cold_process_recovers_when_builder_releases',rebuilt.returncode==0 and counters(rebuilt).get('generation.source_reads')==1)
# Hold the actual audit lock in the parent, exercise separate CLI/MCP children.
# A pending record alone is not a failure while its auditor is alive.
fd=os.open(store/'.task-generation-v1.lock',os.O_CREAT|os.O_RDWR,0o600)
marker=store/'.task-generation-audit-required-v1.json'
state={'failures':[], 'pending':{'head':new_id,'generation':new_id}}
def marker_write():
    marker.write_text(json.dumps({'rule':'task-generation-audit/v2','state':state}));marker.chmod(0o600)
def mcp_start(detail):
    messages=[{'jsonrpc':'2.0','id':1,'method':'initialize','params':{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'acceptance','version':'0'}}},
        {'jsonrpc':'2.0','method':'notifications/initialized'},
        {'jsonrpc':'2.0','id':2,'method':'tools/call','params':{'name':'memory_start','arguments':{'workspace':str(work)}}}]
    p=subprocess.run([cli,'mcp'],cwd=work,env={**os.environ,'CORD_PLG_MCP_DETAIL':detail},
        input=''.join(json.dumps(m)+'\n' for m in messages),text=True,capture_output=True,timeout=180)
    replies=[json.loads(line) for line in p.stdout.splitlines()]
    response=next((r for r in replies if r.get('id')==2),{})
    result=response.get('result',{})
    return p.returncode==0 and not result.get('isError') and result.get('structuredContent',{}).get('result')=='ready'
try:
    fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
    marker_write(); before=marker.read_bytes()
    view=store/'.task-generation-v1'/f'{new_id[7:]}.json'; saved_view=view.read_bytes()
    during=call(['start'])
    check('live_audit_start_uses_original_bytes',during.returncode==0 and counters(during).get('generation.source_reads')==1)
    check('live_audit_fallback_does_not_publish_or_clear_marker',view.read_bytes()==saved_view and marker.read_bytes()==before)
    check('live_audit_mcp_full_ready',mcp_start('full'))
    check('live_audit_mcp_compact_ready',mcp_start('compact'))
    # Even intact originals cannot waive a previously recorded failure.
    state['failures']=[{'head':new_id,'generation':new_id}];marker_write()
    known_failure=call(['start'])
    check('live_audit_does_not_bypass_known_failure',known_failure.returncode!=0 and 'task_generation_audit_required' in known_failure.stdout)
    state['failures']=[];marker_write()
    new_path=location(new_id); intact=new_path.read_bytes();new_path.write_bytes(b'damaged')
    damaged=call(['start'])
    check('live_audit_damaged_current_source_still_rejected',damaged.returncode!=0)
    new_path.write_bytes(intact)
finally:
    os.close(fd)
interrupted=call(['start'])
check('interrupted_audit_requires_successful_retry',interrupted.returncode!=0 and 'task_generation_audit_required' in interrupted.stdout)
retry=call(['memory','audit-generation']); resumed=call(['start'])
check('interrupted_audit_recovers_by_verified_retry',retry.returncode==0 and resumed.returncode==0)
failed=sum(not ok for _,ok in checks)
for args,p in observed:
    traces=[]
    for line in p.stderr.splitlines():
        try:trace=json.loads(line)
        except ValueError:continue
        if trace.get('schema')=='cord-plg-timing/v1':traces.append(trace)
    trace=traces[-1] if traces else {}
    counts=trace.get('counters',{})
    print('# dynamic-entry '+json.dumps({'entry':args,'exit_code':p.returncode,
        'trace_complete':trace.get('complete'),
        'generation':{k:v for k,v in counts.items() if k.startswith('generation.')}}),flush=True)
print(f'summary pass={len(checks)-failed} failed={failed}')
raise SystemExit(bool(failed))
PY
