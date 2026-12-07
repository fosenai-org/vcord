#!/bin/sh
# PreToolUse fault semantics: a record failure never cancels the edit check;
# what cannot be verified pauses the edit, and nothing is repaired or rebound.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/pretool-fault.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=pretool-fault\n' > "$PREFIX/owner"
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
 r=subprocess.run([cli,*args],cwd=w if w.exists() else b,env=e,input=json.dumps(data) if data is not None else '',text=True,capture_output=True,timeout=120)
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
import hashlib,shutil
def decision(path,**kw):return edit(path,**kw).get('permissionDecision')
def full(path,tool='Edit',host='claude-code',use='f',key='file_path'):
 ev=dict(session_id='owner',cwd=str(w),hook_event_name='PreToolUse',tool_name=tool,tool_use_id=use,tool_input={key:path if path.startswith('/') else str(w/path)})
 out=call(['hook','pre-tool'],ev,host=host); raw=json.loads((b/'calls.jsonl').read_text().splitlines()[-1])
 return (out.get('hookSpecificOutput',{}) if isinstance(out,dict) else {}),raw
def tree(*roots):
 h=hashlib.sha256()
 for root in roots:
  for f in sorted(Path(root).rglob('*')):
   if f.is_file(): h.update(str(f.relative_to(p)).encode()+b'\0'+f.read_bytes())
 return h.hexdigest()
sess=p/'sessions'/'owner'; log=sess/'events.jsonl'
hook('Do not modify tests/.')
add({'kind':'boundary','text':'Tests','quote':'Do not modify tests/.','paths':['tests/']})
hook('Make it faster. Do not modify docs/.')
add({'kind':'boundary','text':'Docs','quote':'Do not modify docs/.','paths':['docs/']})
# PF01: the normal three outcomes, the baseline every fault is compared with.
check('pf01_accepted_denies',decision('tests/a.py',use='n1')=='deny')
check('pf01_proposed_asks',decision('docs/a.md',use='n2')=='ask')
check('pf01_unrelated_untouched',decision('src/a.py',use='n3') is None)
# PF03: the log is a directory, so admission fails; the task's own binding
# and structure still decide, the cause is visible, and nothing is recorded.
state_before=tree(p/'hook-state',p/'workspace-checkpoints')
log.rename(sess/'events.saved'); log.mkdir()
try:
 out,raw=full('tests/a.py',use='pf03a')
 check('pf03_bad_log_still_denies_accepted',out.get('permissionDecision')=='deny' and 'boundary [' in out.get('permissionDecisionReason','') and 'session' in raw['stderr'],raw)
 out,raw=full('docs/a.md',use='pf03b')
 check('pf03_bad_log_still_asks_proposed',out.get('permissionDecision')=='ask' and 'not recorded' in raw['stderr'],raw)
 check('pf03_bad_log_unrelated_untouched',full('src/a.py',use='pf03c')[0].get('permissionDecision') is None)
 # PF15: every supported edit tool and its real target key.
 for tool,key in [('Write','file_path'),('MultiEdit','file_path'),('NotebookEdit','notebook_path')]:
  check('pf15_'+tool+'_denied_with_bad_log',full('tests/n.ipynb',tool=tool,key=key,use='pf15'+tool)[0].get('permissionDecision')=='deny')
 check('pf15_read_tool_untouched',full('tests/a.py',tool='Read',use='pf15r')[0]=={})
 # PF16: hosts without an ask still get the accepted deny, never an ask.
 check('pf16_codex_host_deny_kept',full('tests/a.py',host='codex',use='pf16a')[0].get('permissionDecision')=='deny')
 check('pf16_codex_host_no_ask',full('docs/a.md',host='codex',use='pf16b')[0].get('permissionDecision') is None)
 check('pf16_missing_host_no_ask',full('docs/a.md',host=None,use='pf16c')[0].get('permissionDecision') is None)
 # PF18: read-only diagnosis works on the broken log and changes nothing.
 r=subprocess.run([cli,'doctor'],cwd=w,env=env,text=True,capture_output=True,timeout=120)
 check('pf18_doctor_runs_with_bad_log',r.returncode in (0,1) and r.stdout.strip()!='',{'rc':r.returncode,'out':r.stdout[-300:],'err':r.stderr[-300:]})
 check('pf18_no_repair_or_rebind',tree(p/'hook-state',p/'workspace-checkpoints')==state_before and log.is_dir() and not any(log.iterdir()))
finally:
 log.rmdir(); (sess/'events.saved').rename(log)
# PF13: once the log is back, normal decisions and recording return.
n0=len(events('boundary_blocked'))
check('pf13_recovered_denies_and_records',decision('tests/a.py',use='pf13')=='deny' and len(events('boundary_blocked'))==n0+1)
# PF07: metadata that no longer matches this workspace is not written into
# (the event goes to a separate per-workspace log, as before).
meta=sess/'meta.json'; saved_meta=meta.read_bytes(); size=log.stat().st_size
m=json.loads(saved_meta); m['workspace']=str(b/'elsewhere'); meta.write_text(json.dumps(m))
try:
 out,raw=full('tests/a.py',use='pf07')
 check('pf07_mismatched_meta_still_denies_without_writing',out.get('permissionDecision')=='deny' and log.stat().st_size==size and meta.read_text()==json.dumps(m),raw)
finally: meta.write_bytes(saved_meta)
# PF09: an unreadable structure is not "no structure".
cp=p/'workspace-checkpoints'; mode=cp.stat().st_mode; cp.chmod(0)
try:
 out,raw=full('src/a.py',use='pf09')
 check('pf09_unreadable_structure_pauses_edit',out.get('permissionDecision')=='deny' and 'pre_tool_policy_unavailable:' in out.get('permissionDecisionReason','') and 'not a boundary set by the user' in out.get('permissionDecisionReason',''),raw)
finally: cp.chmod(mode)
# PF14: a target that cannot be placed is not "outside" when boundaries exist.
out,raw=full('missing/../tests/a.py',use='pf14a')
check('pf14_unresolvable_target_pauses_edit',out.get('permissionDecision')=='deny' and 'target_unresolvable' in out.get('permissionDecisionReason',''),out)
check('pf14_outside_target_untouched',full(str(b/'outside.txt'),use='pf14b')[0].get('permissionDecision') is None)
# PF05: an unreadable binding is not "unbound" (no fallback to the default).
hs=next((p/'hook-state').glob('owner*.json')); saved_hs=hs.read_bytes(); hs.write_text('{broken')
try:
 out,raw=full('src/a.py',use='pf05')
 check('pf05_unreadable_binding_pauses_edit',out.get('permissionDecision')=='deny' and 'task_binding_unreadable' in out.get('permissionDecisionReason',''),out)
 check('pf05_binding_file_not_rewritten',hs.read_text()=='{broken')
finally: hs.write_bytes(saved_hs)
check('pf05_restored_binding_normal',decision('src/a.py',use='pf05b') is None)
# The same policy applies when cwd is outside Git but the edit is inside.
outside=b/'knowledge'; outside.mkdir()
def remote(target,tool='Edit',sid='owner',work=None):
 ev=dict(session_id=sid,cwd=str(outside),hook_event_name='PreToolUse',tool_name=tool,
         tool_use_id='remote',tool_input={'file_path':str(target)})
 if work is not None: ev['work_id']=work
 out=call(['hook','pre-tool'],ev)
 return out.get('hookSpecificOutput',{})
check('pf14_remote_valid_binding_denies',remote(w/'tests/a.py').get('permissionDecision')=='deny')
check('pf14_remote_proposal_asks',remote(w/'docs/a.md').get('permissionDecision')=='ask')
check('pf14_remote_unresolvable_pauses', 'target_unresolvable' in remote(w/'missing/../tests/a.py').get('permissionDecisionReason',''))
check('pf14_remote_outside_untouched',remote(outside/'notes.md')=={})
check('pf06_remote_never_bound_untouched',remote(w/'tests/a.py',sid='never-bound')=={})
hs.write_text('{broken')
try:
 out=remote(w/'tests/a.py')
 check('pf05_remote_bad_binding_pauses','task_binding_unreadable' in out.get('permissionDecisionReason','') and out.get('permissionDecision')=='deny',out)
 check('pf05_remote_bad_binding_outside_untouched',remote(outside/'notes.md')=={})
 check('pf05_remote_bad_binding_read_untouched',remote(w/'tests/a.py',tool='Read')=={})
 dataset=b/'dataset'; (dataset/'nested').mkdir(parents=True); (dataset/'cord-basis.json').write_text('{}')
 check('pf05_bad_binding_nested_dataset_not_outside',remote(dataset/'nested/a.csv').get('permissionDecision')=='deny')
 check('pf05_remote_bad_binding_preserved',hs.read_text()=='{broken')
finally: hs.write_bytes(saved_hs)
# PF19: a session may outlive a removed worktree. Its old locator stays
# protected; unrelated notes do not inherit the resource's failure.
binding_before=hs.read_bytes(); checkpoints_before=tree(p/'workspace-checkpoints')
alias=b/'parent-alias'; alias.symlink_to(b, target_is_directory=True)
notes_alias=b/'notes-alias'; notes_alias.symlink_to(outside, target_is_directory=True)
moved=b/'work-moved'; w.rename(moved)
try:
 check('pf19_gone_notes_untouched',remote(outside/'notes.md')=={})
 check('pf19_gone_outside_file_untouched',remote(b/'tmp-out.txt')=={})
 check('pf19_gone_sibling_prefix_untouched',remote(b/'work-other/a.py')=={})
 check('pf19_gone_old_locator_pauses',remote(w/'tests/a.py').get('permissionDecision')=='deny')
 check('pf19_gone_parent_alias_pauses',remote(alias/'work/tests/a.py').get('permissionDecision')=='deny')
 check('pf19_gone_notes_alias_untouched',remote(notes_alias/'new.md')=={})
 check('pf19_gone_moved_repository_pauses',remote(moved/'src/a.py').get('permissionDecision')=='deny')
 check('pf19_gone_dataset_pauses',remote(dataset/'nested/a.csv').get('permissionDecision')=='deny')
 check('pf19_gone_unresolvable_pauses','target_unresolvable' in remote(w/'missing/../a.py').get('permissionDecisionReason',''))
 check('pf19_gone_read_untouched',remote(w/'tests/a.py',tool='Read')=={})
 # Recreating Git at the old address does not make the old binding valid.
 w.mkdir(); subprocess.run(['git','init','-q',str(w)],check=True)
 check('pf19_recreated_repository_pauses',remote(w/'src/a.py').get('permissionDecision')=='deny')
 check('pf19_recreated_outside_untouched',remote(outside/'notes.md')=={})
 shutil.rmtree(w) # isolated fixture only
 check('pf19_no_rebind_or_checkpoint_write',hs.read_bytes()==binding_before and tree(p/'workspace-checkpoints')==checkpoints_before)
finally:
 if w.exists(): shutil.rmtree(w)
 moved.rename(w)
check('pf19_restored_boundary_denies',remote(w/'tests/a.py').get('permissionDecision')=='deny')
check('pf19_restored_proposal_asks',remote(w/'docs/a.md').get('permissionDecision')=='ask')
# A genuine writer-lock failure must retain each actual permission decision.
import fcntl
with (sess/'.session-v1.lock').open('a') as locked:
 fcntl.flock(locked,fcntl.LOCK_EX|fcntl.LOCK_NB)
 out,raw=full('tests/a.py',use='busy-deny')
 check('pf17_lock_busy_deny_kept',out.get('permissionDecision')=='deny' and 'cannot lock session' in raw['stderr'],raw)
 out,raw=full('docs/a.md',use='busy-ask')
 check('pf17_lock_busy_ask_kept',out.get('permissionDecision')=='ask' and 'cannot lock session' in raw['stderr'],raw)
 fcntl.flock(locked,fcntl.LOCK_UN)
# PF08: the default task is replaced elsewhere; this session's edits pause
# instead of borrowing the new task's (empty) boundaries.
call(['--json','start','--fresh'])
out,raw=full('src/a.py',use='pf08a')
check('pf08_stale_binding_pauses_edit',out.get('permissionDecision')=='deny' and 'task_binding_stale' in out.get('permissionDecisionReason','') and 'select a task explicitly' in out.get('permissionDecisionReason',''),out)
check('pf08_stale_outside_untouched',full(str(b/'outside.txt'),use='pf08b')[0].get('permissionDecision') is None)
check('pf08_stale_read_untouched',full('src/a.py',tool='Read',use='pf08c')[0]=={})
# JSON parsing alone does not establish a binding. Do not borrow the default
# task when an existing object is incomplete or a named selection fails.
for field in ('workspace','work_id','storage_work_id'):
 broken=json.loads(saved_hs)
 if field=='storage_work_id': broken['task_binding'][field]=False
 else: del broken['task_binding'][field]
 hs.write_text(json.dumps(broken))
 out,raw=full('src/a.py',use='malformed-'+field)
 check('pf05_malformed_'+field+'_pauses','task_binding_malformed' in out.get('permissionDecisionReason','') and out.get('permissionDecision')=='deny',out)
 check('pf05_remote_malformed_'+field+'_pauses',remote(w/'src/a.py').get('permissionDecision')=='deny')
 check('pf05_malformed_'+field+'_preserved',json.loads(hs.read_text())==broken)
hs.write_bytes(saved_hs)
def named(work,path='src/a.py',cli_work=None):
 ev=dict(session_id='owner',cwd=str(w),hook_event_name='PreToolUse',tool_name='Edit',
         tool_use_id='named',work_id=work,tool_input={'file_path':str(w/path)})
 args=['hook','pre-tool']
 if cli_work: args=['--work-id',cli_work,*args]
 return call(args,ev).get('hookSpecificOutput',{})
unknown='work-'+'0'*32
out=named(unknown)
check('pf04_unknown_explicit_task_pauses',out.get('permissionDecision')=='deny' and 'work_id_unknown' in out.get('permissionDecisionReason','') and 'requested task' in out.get('permissionDecisionReason',''),out)
out=named(unknown,'tests/a.py')
check('pf04_unknown_does_not_borrow_default_boundary','pre_tool_policy_unavailable:' in out.get('permissionDecisionReason','') and 'boundary [r' not in out.get('permissionDecisionReason',''),out)
created=call(['--json','start','--new-task']); selected=created.get('work_id') or created.get('task',{}).get('work_id')
check('pf04_explicit_control_created',isinstance(selected,str),created)
if selected:
 check('pf04_valid_explicit_not_default',named(selected,'tests/a.py')=={})
 check('pf10_remote_no_structure_unresolvable_untouched',remote(w/'missing/../tests/a.py',work=selected)=={})
 out=named(selected,cli_work=unknown)
 check('pf04_conflicting_selection_pauses',out.get('permissionDecision')=='deny' and 'work_id_conflict' in out.get('permissionDecisionReason',''),out)
# PF10: a workspace with no task at all is not damaged: no Cord decision.
w2=b/'work2'; w2.mkdir(); subprocess.run(['git','init','-q',str(w2)],check=True)
ev=dict(session_id='fresh2',cwd=str(w2),hook_event_name='PreToolUse',tool_name='Edit',tool_use_id='pf10',tool_input={'file_path':str(w2/'tests/a.py')})
out=call(['hook','pre-tool'],ev)
check('pf10_no_task_no_decision',not (isinstance(out,dict) and out.get('hookSpecificOutput')),out)
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
