#!/bin/sh
# Project publication, authorization, adoption and read context, installed route.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/project-context.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=project-context\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email test@example.invalid; git -C "$BOX/work" config user.name test
printf 'fixture\n' > "$BOX/work/a"; git -C "$BOX/work" add a; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import hashlib,json,os,subprocess,sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
b=Path(sys.argv[1]); w=b/'work'; p=b/'prefix'; cli=str(p/'bin/cord-plg'); checks=[]
env={k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p/'home'),CORD_PLG_PREFIX=str(p),CORD_PLG_HOST='claude-code')
def call(args,data=None,cwd=None):
 r=subprocess.run([cli,*args],cwd=cwd or w,env=env,input=json.dumps(data) if data is not None else '',text=True,capture_output=True,timeout=120)
 try: v=json.loads(r.stdout.strip().splitlines()[-1])
 except (ValueError,IndexError): v={'raw':r.stdout,'stderr':r.stderr}
 with (b/'calls.jsonl').open('a') as f: f.write(json.dumps({'args':args,'input':data,'exit_code':r.returncode,'stdout':r.stdout,'stderr':r.stderr})+'\n')
 return v

def check(n,ok):
 checks.append(bool(ok));print(('ok ' if ok else 'not ok ')+n,flush=True)
def project(**args):return call(['--json','memory','project'],args)
def save(**args):return call(['--json','memory','save','--merge'],args)
def hook(sid,text):
 event=dict(session_id=sid,cwd=str(w),hook_event_name='UserPromptSubmit',prompt=text)
 if sid=='other':event['work_id']=tid
 return call(['hook','user-prompt'],event)
def boot(sid):return call(['start','--hook'],dict(session_id=sid,cwd=str(w),hook_event_name='SessionStart',source='startup'))
def props(goal,project_id=None,expected=None):return project(op='propose',workspace=str(w),work_id=None,project_id=project_id,expected=expected,goal_text=goal)
def confirm(v,sid,text=None):
 text=text if text is not None else v['confirmation_command'];hook(sid,text)
 return project(op='confirm',proposal_digest=v['proposal_digest'],source={'session':sid,'sha256':'sha256:'+hashlib.sha256(text.encode()).hexdigest()})
def ctx(work_id=None):return project(op='context',workspace=str(w),work_id=work_id)
def pointers():return {f.name:f.read_bytes() for f in (p/'workspace-checkpoints/projects').glob('project-*.json')}
check('save_task',save(objective='Task one',stage_note='start').get('result')=='pass')
boot('owner')
check('unlinked_not_task_goal',ctx().get('status')=='unlinked')
a=props('One shared project goal')
check('proposal_not_effective',a.get('status')=='proposed' and not pointers())
for label,text in [('negated','Do not '+a['confirmation_command']),('conditional',a['confirmation_command']+' only if tests pass'),('quoted','FYI: '+a['confirmation_command']),('multiline',a['confirmation_command']+'\nNo.')]:
 r=confirm(a,'owner',text);check(label+'_cannot_confirm',r.get('result')!='pass' and not pointers())
check('missing_source_refused',project(op='confirm',proposal_digest=a['proposal_digest'],source={'session':'absent','sha256':'sha256:'+'0'*64}).get('result')!='pass' and not pointers())
r=confirm(a,'owner');check('complete_user_instruction_publishes',r.get('result')=='pass')
ref=r.get('project_ref',{})
check('reference_not_goal_copy',set(ref)=={'project_id','adopted_revision','adopted_digest'})
adoption=save(project_ref=ref)
check('adopt_in_task_save',adoption.get('result')=='pass')
c=ctx();before=pointers();check('adopted_context_current',c.get('status')=='current' and c.get('goal_text')=='One shared project goal')
check('query_read_only',ctx()==c and pointers()==before)
check('replayed_confirm_idempotent',confirm(a,'owner').get('replayed') is True and pointers()==before)
# Save a distinct task, preserving separate task objective and exact project ref.
t=call(['--json','start','--new-task']); tid=t.get('task',{}).get('work_id') or t.get('work_id')
check('second_task_created',bool(tid))
selection_error=call(['--json','--work-id',tid,'memory','project'],dict(op='context',workspace=str(w),work_id=None))
check('cli_task_selection_not_ignored',selection_error.get('result')=='failed' and '--work-id is unsupported' in json.dumps(selection_error))
if tid:
 first=call(['--json','--work-id',tid,'memory','save','--merge'],{'objective':'Task two','stage_note':'independent task'})
 check('independent_task_does_not_inherit_project',first.get('result')=='pass' and ctx(tid).get('status')=='unlinked')
 r=call(['--json','--work-id',tid,'memory','save','--merge'],{'project_ref':ref,'stage_note':'second task'})
 check('two_tasks_share_project',r.get('result')=='pass' and ctx(tid).get('goal_text')==c.get('goal_text'))
 def cap(reply):return json.loads((p/'workspace-checkpoints'/reply['capsule_sha256'][7:] / 'capsule.json').read_text())
 check('task_objectives_remain_distinct',cap(adoption)['fields']['objective']['value']=='Task one' and cap(r)['fields']['objective']['value']=='Task two' and cap(adoption)['project_ref']==cap(r)['project_ref'])
w2=b/'second-workspace'
subprocess.run(['git','clone','-q',str(w),str(w2)],env=env,check=True)
r2=call(['--json','memory','save','--merge'],{'objective':'Other workspace task','project_ref':ref,'stage_note':'linked from another location'},cwd=w2)
check('project_reference_crosses_workspace',r2.get('result')=='pass' and project(op='context',workspace=str(w2),work_id=None).get('goal_text')==c['goal_text'])
v=props('Changed project goal',ref.get('project_id'),ref.get('adopted_digest'))
r=confirm(v,'owner');check('project_revision_cas',r.get('result')=='pass' and r.get('project_ref',{}).get('adopted_revision')==2)
check('read_does_not_adopt_new_revision',ctx().get('status')=='needs_review' and ctx().get('adopted_revision')==1)
check('project_update_visible_in_other_workspace',project(op='context',workspace=str(w2),work_id=None).get('status')=='needs_review')
check('ordinary_save_preserves_adoption',save(stage_note='still task one').get('result')=='pass' and ctx().get('status')=='needs_review')
check('stale_adoption_refused',save(project_ref=ref,stage_note='must not publish').get('result')!='pass')
check('refused_save_has_no_partial_progress',all('must not publish' not in f.read_text() for f in (p/'workspace-checkpoints').glob('*/capsule.json')))
check('stale_proposal_refused',props('Stale rewrite',ref.get('project_id'),ref.get('adopted_digest')).get('result')!='pass')
newref=r.get('project_ref',{})
check('explicit_adoption_updates_only_task',save(project_ref=newref,stage_note='reviewed update').get('result')=='pass' and ctx().get('status')=='current' and (not tid or ctx(tid).get('status')=='needs_review'))
# Wrong source task can carry matching bytes, but cannot authorize this proposal.
z=props('Do not publish from wrong task',ref.get('project_id'),newref.get('adopted_digest'))
if tid:
 call(['--work-id',tid,'start','--hook'],dict(session_id='other',cwd=str(w),hook_event_name='SessionStart',work_id=tid))
 before=pointers();r=confirm(z,'other');check('other_task_confirmation_refused',r.get('result')!='pass' and pointers()==before)
# Both MCP receipt shapes accept the same adoption operation; no new tool.
for detail in ('full','compact'):
 messages=[{'jsonrpc':'2.0','id':1,'method':'tools/list'},
 {'jsonrpc':'2.0','id':2,'method':'tools/call','params':{'name':'memory_start','arguments':{'workspace':str(w)}}},
 {'jsonrpc':'2.0','id':3,'method':'tools/call','params':{'name':'memory_save','arguments':{'workspace':str(w),'project_ref':newref,'stage_note':'MCP adopted'}}}]
 run=subprocess.run([cli,'mcp'],cwd=w,env={**env,'CORD_PLG_MCP_DETAIL':detail},input=''.join(json.dumps(m)+'\n' for m in messages),text=True,capture_output=True,timeout=120)
 replies={r.get('id'):r for line in run.stdout.splitlines() if (r:=json.loads(line))}
 (b/('mcp-'+detail+'.json')).write_text(json.dumps(replies))
 check('mcp_adoption_'+detail,run.returncode==0 and replies.get(3,{}).get('result',{}).get('structuredContent',{}).get('result')=='pass' and ctx().get('status')=='current')
 if detail=='full':
  tool_bytes=len(json.dumps(replies.get(1,{}).get('result',{}),ensure_ascii=False,separators=(',',':')))
  check('tool_description_budget',tool_bytes<=10100)
# Rename is storage visibility, not protection from damage: do not fall back.
path=p/'workspace-checkpoints/projects'/f"{newref.get('adopted_digest','sha256:')[7:]}.json"
raw=path.read_bytes();path.write_bytes(raw+b' ')
check('corrupt_reference_unavailable',ctx().get('status')=='unavailable')
path.write_bytes(raw)
check('restored_object_resolves',ctx().get('status')=='current')
# Inventory sees the added directory without treating project objects as capsules.
before=pointers(); inventory=call(['--json','memory','gc','--dry-run'])
check('project_retained_by_inventory',inventory.get('result')=='pass' and pointers()==before and ctx().get('status')=='current')
# A linked capsule cannot travel without its project/source closure.
start=call(['--json','--work-id',tid,'start'])
sha=(start.get('continuation') or start.get('retained_checkpoint') or {}).get('capsule_sha256')
refname='refs/cord/local/'+'a'*32+'/'+tid
trans=call(['--json','--work-id',tid,'memory','transfer'],{'kind':'export','expected_source':sha,'ref':refname,'expected_ref':None})
check('linked_transfer_refused',trans.get('result')!='pass' and 'transfer_project_closure_unsupported' in json.dumps(trans))
# Two proposals from the same version cannot both publish.
u=props('Concurrent alternative one',ref['project_id'],newref['adopted_digest'])
v=props('Concurrent alternative two',ref['project_id'],newref['adopted_digest'])
for item in (u,v):hook('owner',item['confirmation_command'])
def publish(item):
 return project(op='confirm',proposal_digest=item['proposal_digest'],source={'session':'owner','sha256':'sha256:'+hashlib.sha256(item['confirmation_command'].encode()).hexdigest()})
with ThreadPoolExecutor(max_workers=2) as pool:results=list(pool.map(publish,(u,v)))
check('two_writers_one_publication',sum(r.get('result')=='pass' for r in results)==1 and ctx().get('revision')==3)
check('two_writers_loser_conflict',any('project_conflict' in json.dumps(r) for r in results))
failed=sum(not x for x in checks);print(f'summary pass={len(checks)-failed} failed={failed}');sys.exit(bool(failed))
PY
