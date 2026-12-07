#!/bin/sh
# W5 step 3: verified mapping blocks; proposed boundaries ask first.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/boundary-mapping.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=boundary-mapping\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email test@example.invalid; git -C "$BOX/work" config user.name test
printf 'fixture\n' > "$BOX/work/a"; git -C "$BOX/work" add a; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json,os,subprocess,sys
from pathlib import Path
b=Path(sys.argv[1]); w=b/'work'; p=b/'prefix'; cli=str(p/'bin/cord-plg'); checks=[]
env={k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p/'home'),CORD_PLG_PREFIX=str(p),CORD_PLG_HOST='claude-code')
def call(args,data=None,host='claude-code'):
 e=dict(env)
 if host is None: e.pop('CORD_PLG_HOST',None)
 else: e['CORD_PLG_HOST']=host
 r=subprocess.run([cli,*args],cwd=w,env=e,input=json.dumps(data) if data is not None else '',text=True,capture_output=True,timeout=120)
 with (b/'calls.jsonl').open('a') as f: f.write(json.dumps({'args':args,'input':data,'host':host,'exit_code':r.returncode,'stdout':r.stdout,'stderr':r.stderr})+'\n')
 try: return json.loads(r.stdout.strip().splitlines()[-1])
 except (ValueError,IndexError): return {'raw':r.stdout,'stderr':r.stderr}
def check(n,ok,detail=None):
 checks.append(bool(ok));print(('ok ' if ok else 'not ok ')+n+('' if ok or detail is None else ' '+json.dumps(detail,ensure_ascii=False)[:300]),flush=True)
def hook(text):return call(['hook','user-prompt'],dict(session_id='owner',cwd=str(w),hook_event_name='UserPromptSubmit',prompt=text))
rev=[0]
def add(*changes):
 r=call(['--json','memory','save','--merge'],{'structure_delta':{'read_revision':rev[0],'changes':list(changes)}})
 if r.get('result')=='pass': rev[0]+=1
 return r
def rel(rid):
 r=call(['--json','memory','save','--merge'],{'stage_note':'read'})
 cap=json.loads((p/'workspace-checkpoints'/r['capsule_sha256'][7:]/'capsule.json').read_text())
 return next((x for x in cap['structure']['relations'] if x['id']==rid),{})
def edit(path,tool='Edit',host='claude-code',use='t1'):
 ev=dict(session_id='owner',cwd=str(w),hook_event_name='PreToolUse',tool_name=tool,tool_input={'file_path':str(w/path),'command':'ls'})
 if use is not None: ev['tool_use_id']=use
 out=call(['hook','pre-tool'],ev,host=host)
 return out.get('hookSpecificOutput',{}) if isinstance(out,dict) else {}
def events(kind):
 f=p/'sessions'/'owner'/'events.jsonl'
 return [json.loads(l) for l in f.read_text().splitlines() if l and json.loads(l).get('kind')==kind]
call(['start','--hook'],dict(session_id='owner',cwd=str(w),hook_event_name='SessionStart',source='startup'))
call(['--json','memory','save','--merge'],{'objective':'Mapping fixture','stage_note':'start'})
# A boundary inside a narrative instruction is a proposal: asked, not blocked.
hook('Make the pager faster. Do not modify fixtures/.')
add({'kind':'boundary','text':'Fixtures','quote':'Do not modify fixtures/.','paths':['fixtures/']})
x=rel(f'r{rev[0]}.1')
check('narrative_instruction_is_a_proposal',x.get('accepted')=='proposed' and x['mapping']['reason']=='unexplained_text',x)
check('narrative_boundary_asks_before_edit',edit('fixtures/a.json',use='t0').get('permissionDecision')=='ask')
# M1 / M2: a comma clause beside an unrelated permission maps; qualifiers do not.
hook('不要改 tests/，src/ 可以改')
r=add({'kind':'boundary','text':'Tests unchanged','quote':'不要改 tests/','paths':['tests/']})
x=rel(f'r{rev[0]}.1')
check('comma_clause_verified',r.get('result')=='pass' and x.get('accepted')=='accepted' and x.get('mapping',{}).get('status')=='verified',x)
check('verified_boundary_denies_edit',edit('tests/a.py').get('permissionDecision')=='deny')
hook('不要改 docs/ 的权限')
add({'kind':'boundary','text':'Docs perms','quote':'不要改 docs/ 的权限','paths':['docs/']})
x=rel(f'r{rev[0]}.1')
check('broke_or_permissions_qualifier_proposed',x.get('accepted')=='proposed' and x['mapping']['status']=='unverified',x)
# M2: pure permission registered as a boundary refuses the whole set.
hook('你可以改 lib/')
before=rev[0]
r=add({'kind':'requirement','text':'Keep going'},{'kind':'boundary','text':'Lib','quote':'你可以改 lib/','paths':['lib/']})
check('pure_permission_refuses_whole_set',r.get('result')!='pass' and 'structure_permission_as_boundary:1' in json.dumps(r) and rev[0]==before,r)
hook('不要改 data/，data/raw 可以改')
add({'kind':'boundary','text':'Data','quote':'不要改 data/','paths':['data/']})
check('related_exception_proposed',rel(f'r{rev[0]}.1').get('mapping',{}).get('reason')=='related_exception')
# M3: conditions and the release suffix.
hook('测试通过之前，不要改 src/')
add({'kind':'boundary','text':'Src','quote':'不要改 src/','paths':['src/']})
check('condition_clause_proposed',rel(f'r{rev[0]}.1').get('accepted')=='proposed')
hook('不要改 bin/，除非我说')
add({'kind':'boundary','text':'Bin','quote':'不要改 bin/','paths':['bin/']})
check('release_suffix_verified',rel(f'r{rev[0]}.1').get('accepted')=='accepted')
hook('Do not modify vendor/.')
hook('<system-reminder>\nnote\n</system-reminder>\n\nDo not modify vendor/.')
add({'kind':'boundary','text':'Vendor','quote':'Do not modify vendor/.','paths':['vendor/']})
x=rel(f'r{rev[0]}.1')
check('material_never_verified_even_with_older_user_text',x.get('accepted')=='proposed' and x['source']['kind']=='material' and x['mapping']['reason']=='source_not_authorizing',x)
# M4: listing a subset is partial, never full.
hook('不要改 a/、b/')
add({'kind':'boundary','text':'A','quote':'不要改 a/、b/','paths':['a/']})
m=rel(f'r{rev[0]}.1').get('mapping',{})
check('subset_of_listed_paths_partial',m.get('status')=='verified' and m.get('partial') is True and m.get('clause_paths')==['a','b'],m)
# M8: the agent cannot supply a mapping.
r=add({'kind':'boundary','text':'X','quote':'不要改 a/、b/','paths':['b/'],'mapping':{'status':'verified'}})
check('agent_supplied_mapping_refused',r.get('result')!='pass' and 'structure_field_unknown:mapping' in json.dumps(r),r)
# M5: proposed asks; accepted deny wins; every match is listed; allowing changes nothing.
hook('Please keep tests/ as they are.')
add({'kind':'boundary','text':'Tests as they are','quote':'Please keep tests/ as they are.','paths':['tests/']})
out=edit('docs/x.md',use='t2')
check('ask_on_proposed_edit',out.get('permissionDecision')=='ask' and 'not in force' in out.get('permissionDecisionReason',''),out)
import re
check('no_confirm_command_shown',not re.search(r'confirm[ -](r\d|project|work-)|`confirm',out.get('permissionDecisionReason',''),re.I),out)
check('accepted_deny_beats_proposed_ask',edit('tests/a.py',use='t3').get('permissionDecision')=='deny')
hook('Please leave docs/ alone.')
add({'kind':'boundary','text':'Docs alone','quote':'Please leave docs/ alone.','paths':['docs/']})
second=f'r{rev[0]}.1'
out=edit('docs/y.md',use='t4')
check('all_matching_proposals_listed',out.get('permissionDecision')=='ask' and '[r3.1]' in out.get('permissionDecisionReason','') and f'[{second}]' in out.get('permissionDecisionReason',''),out)
check('ask_allow_keeps_proposed',rel('r3.1').get('accepted')=='proposed')
# M6: only an explicitly declared Claude host is asked; accepted deny holds everywhere.
check('codex_host_gets_no_ask',edit('docs/z.md',host='codex',use='t5').get('permissionDecision')!='ask')
check('missing_host_gets_no_ask',edit('docs/z.md',host=None,use='t6').get('permissionDecision')!='ask')
check('accepted_deny_on_any_host',edit('tests/a.py',host='codex',use='t7').get('permissionDecision')=='deny' and edit('tests/a.py',host=None,use='t8').get('permissionDecision')=='deny')
check('non_edit_tool_untouched',edit('docs/x.md',tool='Bash',use='t9')=={})
# M7: one record per tool call instance; a new call asks and records again.
n0=len(events('boundary_prompted'))
edit('docs/x.md',use='same'); edit('docs/x.md',use='same')
n1=len(events('boundary_prompted'))
edit('docs/x.md',use='other')
n2=len(events('boundary_prompted'))
edit('docs/x.md',use=None)
last=events('boundary_prompted')[-1]
check('prompt_event_once_per_tool_use',n1-n0==1 and n2-n1==1,[n0,n1,n2])
check('missing_tool_use_id_recorded_without_dedupe',last.get('dedupe')=='unavailable' and 'tool_use_id' not in last,last)
check('event_says_request_not_approval',last.get('route')=='pre_ask' and last.get('rule')=='boundary-map/v1')
# F1: normalization is shared by mapping, storage and the real edit guard.
hook('Do not modify ./guard/.')
r=add({'kind':'boundary','text':'Guard','quote':'Do not modify ./guard/.','paths':['./guard/']})
x=rel(f'r{rev[0]}.1')
check('verified_paths_stored_canonically',x.get('accepted')=='accepted' and x.get('paths')==['guard'] and x.get('mapping',{}).get('paths')==['guard'] and x['source']['quote']=='Do not modify ./guard/.',x)
check('verified_dot_prefix_denies',edit('guard/a.py',use='dot-path').get('permissionDecision')=='deny')
check('verified_path_does_not_expand_to_sibling',edit('guarded/a.py',use='sibling').get('permissionDecision') is None)
hook('Do not modify ./glob/**.')
add({'kind':'boundary','text':'Glob','quote':'Do not modify ./glob/**.','paths':['./glob/**']})
check('verified_dot_glob_denies',edit('glob/a.py',use='glob').get('permissionDecision')=='deny')
# Proposed relations keep the agent's spelling; the ask still covers the same range.
hook('Make it faster. Do not modify ./pending/.')
add({'kind':'boundary','text':'Pending','quote':'Do not modify ./pending/.','paths':['./pending/']})
x=rel(f'r{rev[0]}.1')
check('proposed_dot_path_kept_and_asks',x.get('accepted')=='proposed' and x.get('paths')==['./pending/'] and edit('pending/x.py',use='dot-proposed').get('permissionDecision')=='ask',x)
check('proposed_dot_path_does_not_expand_to_sibling',edit('pendingx/a.py',use='dot-proposed-sibling').get('permissionDecision') is None)
# F3: label and quote alone cannot imply the whole quoted range was registered.
out=edit('a/x.py',use='partial')
reason=out.get('permissionDecisionReason','')
check('partial_deny_names_unregistered_range',out.get('permissionDecision')=='deny' and 'Verified action: edit; registered paths: a.' in reason and 'not registered by this relation: b.' in reason, out)
check('unregistered_partial_range_is_not_denied',edit('b/x.py',use='partial-outside').get('permissionDecision') is None)
# F2: input conflict is observable but cannot remove the permission decision.
ev=dict(session_id='owner',cwd=str(w),hook_event_name='PreToolUse',tool_name='Edit',tool_use_id='changed-input',tool_input={'file_path':str(w/'docs/z.md'),'old_string':'a','new_string':'b'})
n0=len(events('boundary_prompted'))
first=call(['hook','pre-tool'],ev)
ev['tool_input']['new_string']='c'
second=call(['hook','pre-tool'],ev)
raw=json.loads((b/'calls.jsonl').read_text().splitlines()[-1])
check('changed_payload_conflicts_and_still_asks','conflict' in raw['stderr'] and first.get('hookSpecificOutput',{}).get('permissionDecision')=='ask' and second.get('hookSpecificOutput',{}).get('permissionDecision')=='ask',raw)
check('changed_payload_does_not_claim_second_record',len(events('boundary_prompted'))==n0+1)
ev['tool_input']['new_string']='b'
call(['hook','pre-tool'],ev)
raw=json.loads((b/'calls.jsonl').read_text().splitlines()[-1])
check('original_payload_retry_remains_idempotent',len(events('boundary_prompted'))==n0+1 and not raw['stderr'],raw)
# Actual target keys for all supported tools; the whole input participates.
for tool,key in [('Write','file_path'),('MultiEdit','file_path'),('NotebookEdit','notebook_path')]:
 ev=dict(session_id='owner',cwd=str(w),hook_event_name='PreToolUse',tool_name=tool,tool_use_id='actual-'+tool,tool_input={key:str(w/'docs/n.ipynb')})
 out=call(['hook','pre-tool'],ev)
 ev['tool_input'].update({'content':'new'} if tool=='Write' else {'edits':[{'old_string':'a','new_string':'b'}]} if tool=='MultiEdit' else {'new_source':'print(1)'})
 changed=call(['hook','pre-tool'],ev)
 raw=json.loads((b/'calls.jsonl').read_text().splitlines()[-1])
 check('changed_'+tool+'_input_conflicts_and_asks',out.get('hookSpecificOutput',{}).get('permissionDecision')=='ask' and changed.get('hookSpecificOutput',{}).get('permissionDecision')=='ask' and 'conflict' in raw['stderr'],raw)
# A readable log whose append fails is not an admission/read failure.
f=p/'sessions'/'owner'/'events.jsonl'; mode=f.stat().st_mode
n0=len(events('boundary_prompted')); f.chmod(0o444)
try:
 for path,decision in [('docs/failure','ask'),('guard/failure','deny')]:
  out=edit(path,use='append-failure-'+decision)
  raw=json.loads((b/'calls.jsonl').read_text().splitlines()[-1])
  check('append_failure_keeps_'+decision,out.get('permissionDecision')==decision and bool(raw['stderr']),raw)
finally: f.chmod(mode)
check('failed_append_does_not_claim_prompt_record',len(events('boundary_prompted'))==n0)
# Same session, relation/revision, path, id and input, but independent tasks.
ids=[]
for n in range(2):
 t=call(['--json','start','--new-task'])['work_id'];ids.append(t)
 saved=call(['--json','--work-id',t,'memory','save','--merge'],{'objective':'other task','structure_delta':{'read_revision':0,'changes':[{'kind':'boundary','text':'a proposal','paths':['proposed/']}]}})
 check('separate_task_'+str(n)+'_setup',saved.get('result')=='pass',saved)
n0=len(events('boundary_prompted'))
for t in ids:
 ev=dict(session_id='owner',cwd=str(w),work_id=t,hook_event_name='PreToolUse',tool_name='Edit',tool_use_id='cross-task-same-id',tool_input={'file_path':str(w/'proposed/x')})
 out=call(['hook','pre-tool'],ev)
 check('separate_task_'+str(ids.index(t))+'_asks',out.get('hookSpecificOutput',{}).get('permissionDecision')=='ask',out)
new=events('boundary_prompted')[n0:]
check('same_instance_in_different_tasks_records_both',len(new)==2 and {e.get('work_id') for e in new}==set(ids) and len({e.get('request_id') for e in new})==2,new)
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
