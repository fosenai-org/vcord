#!/bin/sh
# Isolated stored-history fault fixtures, queried through the installed entry.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d)")
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
mkdir -p "$BOX/prefix/home"
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=report-chain\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_WORK_ID CORD_PLG_TIMING
python3 -B - "$BOX" "$ROOT" <<'PY'
import copy, hashlib, json, os, subprocess, sys
from pathlib import Path
box=Path(sys.argv[1]); prefix=box/'prefix'; work=box/'work';work.mkdir()
cli=str(prefix/'bin/cord-plg'); checks=[]
def check(name, condition):
    checks.append((name,bool(condition))); print(('ok ' if condition else 'not ok ')+name,flush=True)
def call(args, payload=None, wid=None, timing=False):
    env=dict(os.environ)
    if wid:env['CORD_PLG_WORK_ID']=wid
    if timing:env['CORD_PLG_TIMING']='1'
    return subprocess.run([cli,'--json',*args],cwd=work,env=env,input=None if payload is None else json.dumps(payload),text=True,capture_output=True,timeout=120)
def obj(p):
    return json.loads(p.stdout)
for args in [('init','-q'),('config','user.email','x@y'),('config','user.name','x')]:subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)
(work/'f').write_text('base\n')
subprocess.run(['git','add','f'],cwd=work,check=True,capture_output=True);subprocess.run(['git','commit','-qm','base'],cwd=work,check=True,capture_output=True)
wid=obj(call(['start','--new-task']))['work_id']
saved=call(['memory','save'],dict(objective='history fixture',constraints=[],stage='progress',unresolved=['still open'],evidenceRefs=[],next='continue'),wid)
assert saved.returncode==0,saved.stdout
initial=obj(saved)['capsule_sha256'];store=prefix/'workspace-checkpoints'
def location(d):return store/d[7:]/'capsule.json'
# Only disposable fixture pointers are rewritten. All queries use production code.
pointers=[]
for p in store.rglob('*.json'):
    try:v=json.loads(p.read_text())
    except (ValueError,OSError):continue
    if v.get('schema_version')=='cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256')==initial:pointers.append(p)
assert pointers
base=json.loads(location(initial).read_text())
# This suite constructs legacy stored history, not registration proofs. New
# explicit tasks are now registered, so restore only this disposable fixture's
# legacy selector and omit addressing from the synthetic capsule template.
# Registered-root/proof validation is exercised by repo-task-addressing.
address=base.pop('task_address',None)
if address is not None:
    proof=json.loads((store/'registration-proofs/v1'/address['proof_sha256'][7:]/'proof.json').read_text())
    registered=store/'repo-selections/v1'/address['repo_key']/wid/'active.json'
    legacy=store/'selections/v1'/proof['source_scope']/'active.json'
    assert pointers==[registered] and legacy.is_file()
    registered.unlink()
    pointers=[legacy]
    check('synthetic_legacy_history_has_no_registered_head',not registered.exists()
          and 'task_address' not in base)
def put(c):
    raw=(json.dumps(c,ensure_ascii=False,sort_keys=True,separators=(',',':'))+'\n').encode()
    d='sha256:'+hashlib.sha256(raw).hexdigest();p=location(d);p.parent.mkdir(mode=0o700,exist_ok=True);p.write_bytes(raw);p.chmod(0o600);return d
base['lineage']={'kind':'independent','parent_capsule_sha256':None,'parent_head':None}
digests=[put(base)]
for i in range(1,8001):
    c=copy.deepcopy(base);c['summary']='node '+str(i);c['lineage']={'kind':'resume','parent_capsule_sha256':digests[-1],'parent_head':base['workspace_identity']['head']};digests.append(put(c))
def select(d):
    for p in pointers:
        v=json.loads(p.read_text());v.update(capsule_sha256=d,capsule_path=str(location(d)));p.write_text(json.dumps(v)+'\n');p.chmod(0o600)
import resource
select(digests[7999]);p=call(['memory','report'],wid=wid,timing=True)
# Observation only (A2 stopgap): peak resident size of report children so far.
print('# report max rss (children so far):',resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,flush=True)
check('exact_limit_task_root_is_complete',p.returncode==0 and obj(p).get('work',{}).get('checkpoints')==8000)
traces=[json.loads(l) for l in p.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
counts=traces[-1].get('counters',{}) if traces else {}
check('chain_nodes_read_hashed_and_decoded_once',all(counts.get('capsule.query_'+k)==8000 for k in ('reads','hashes','parses')))
check('ordinary_chain_has_no_rotation_content_hashes',counts.get('capsule.query_rotation_hashes')==0)
# Same selected task and real report entry: changing only repository fingerprint
# is a legal rotation; a rotation cannot smuggle any other state change.
old=copy.deepcopy(base)
old['workspace_identity']['repository_fingerprint']='sha256:'+'d'*64
old_digest=put(old)
rotated=copy.deepcopy(base)
rotated['lineage']={'kind':'resume','parent_capsule_sha256':old_digest,'parent_head':base['workspace_identity']['head']}
rotated_digest=put(rotated)
select(rotated_digest);rot=call(['memory','report'],wid=wid,timing=True)
rt=[json.loads(l) for l in rot.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
rc=rt[-1].get('counters',{}) if rt else {}
check('rotation_report_keeps_complete_history',rot.returncode==0 and obj(rot).get('work',{}).get('checkpoints')==2)
check('rotation_hashes_only_its_two_nodes',rc.get('capsule.query_rotation_hashes')==2)
for field, name in [('summary','rotation_cannot_change_summary'),('stage','rotation_cannot_change_stage'),('evidenceRefs','rotation_cannot_change_evidenceRefs')]:
    bad=copy.deepcopy(rotated)
    if field=='summary':bad[field]='changed state'
    elif field=='stage':bad['fields'][field]={'state':'known','value':'changed stage'}
    else:bad['fields'][field]={'state':'known','value':[{'locator':'proof','sha256':'sha256:'+'a'*64}]}
    select(put(bad));refused=call(['memory','report'],wid=wid)
    check(name,refused.returncode!=0 and 'checkpoint_lineage_identity_mismatch' in refused.stdout and 'result_part' not in obj(refused))
select(digests[8000]);p=call(['memory','report'],wid=wid)
check('more_than_limit_is_not_successful_partial_report',p.returncode!=0 and 'task_history_incomplete:node_limit' in p.stdout and 'result_part' not in obj(p))
select(digests[9]);p=call(['memory','report'],wid=wid)
check('short_complete_history_control',p.returncode==0 and obj(p).get('work',{}).get('checkpoints')==10)
# Register a real display hook in this fixture; failed history cannot advance provision.
settings=prefix/'home/.claude/settings.json';settings.parent.mkdir()
settings.write_text(json.dumps({'hooks':{'MessageDisplay':[{'matcher':'','hooks':[{'type':'command','command':f'env CORD_PLG_HOST=claude-code {prefix}/bin/cord-plg-native --prefix {prefix} --mode hook hook message-display','timeout':10}]}]}}))
os.environ['CORD_PLG_HOST']='claude-code'
sid='chain-delivery'
call(['start','--hook'],dict(session_id=sid,cwd=str(work),work_id=wid,hook_event_name='SessionStart',source='startup'),wid)
def events():
    path=prefix/'sessions'/sid/'events.jsonl'
    return [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []
def show(message='chain-message'):
    return call(['hook','message-display'],dict(session_id=sid,cwd=str(work),work_id=wid,hook_event_name='MessageDisplay',turn_id='chain-turn',message_id=message,final=True,delta='Cord report:'),wid)
# Break an old ancestor outside the selected head's immediate validation.
old=location(digests[2]);raw=old.read_bytes();old.write_bytes(raw.replace(b'history fixture',b'history fixturX'))
p=call(['memory','report'],wid=wid)
check('old_bad_digest_never_becomes_partial_report',p.returncode!=0 and 'task_history_unavailable:parent_capsule_digest_mismatch' in p.stdout and 'result_part' not in obj(p))
failed_display=show()
check('broken_history_display_no_provision',failed_display.returncode==0 and 'unavailable' in failed_display.stdout.lower() and not any(e.get('kind')=='report_delivered' for e in events()))
check('broken_history_display_failure_recorded',any(e.get('kind')=='notice' and e.get('notice_id')=='report_generation_failed' for e in events()))
old.write_bytes(raw);old.chmod(0o644);p=call(['memory','report'],wid=wid)
check('old_bad_permissions_never_become_partial_report',p.returncode!=0 and 'task_history_unavailable:' in p.stdout)
old.chmod(0o600)
# Archive-only recovery is accepted, but missing historical bytes are not.
arch=store/'archive'/digests[2][7:]/'capsule.json';arch.parent.mkdir(parents=True,mode=0o700);arch.parent.parent.chmod(0o700);old.rename(arch)
p=call(['memory','report'],wid=wid)
check('partial_live_entry_does_not_hide_behind_archive',p.returncode!=0 and 'capsule_live_entry_incomplete' in p.stdout)
old.parent.rmdir()
p=call(['memory','report'],wid=wid)
check('archived_ancestor_is_verified',p.returncode==0 and obj(p).get('work',{}).get('checkpoints')==10)
old.parent.mkdir(mode=0o700);arch.rename(old);old.unlink();p=call(['memory','report'],wid=wid)
check('missing_ancestor_never_becomes_partial_report',p.returncode!=0 and 'task_history_unavailable:' in p.stdout)
old.write_bytes(raw);old.chmod(0o600);p=call(['memory','report'],wid=wid)
check('restored_history_recovers_without_cached_failure',p.returncode==0 and obj(p).get('work',{}).get('checkpoints')==10)
recovered_display=show()
check('history_recovery_same_message_provides_once',recovered_display.returncode==0 and len([e for e in events() if e.get('kind')=='report_delivered'])==1)
# Synthetic arrival: rewinding the selection and removing a save's bytes stands for
# a save unreadable after gc, archiving or rollback (the walk meets candidate_unreadable).
# A report whose own saves cannot be read in full says so; it does not show
# "no progress" and does not advance the provided range for a transient reason.
# A real save X is observed through the hook (an accepted Bash save receipt),
# then the selection is rewound and X's bytes are removed: the chain the report
# reads is complete, only this window's save is unreadable.
def delivered():
    return [e for e in events() if e.get('kind')=='report_delivered']
def saves_line(p):
    return next((l for l in p.stdout.splitlines() if 'could not be read in full' in l),'')
head_before=digests[9]
saved_x=call(['memory','save','--merge'],dict(stage_note='window save that will be unreadable'),wid)
assert saved_x.returncode==0,saved_x.stdout
x=json.loads(saved_x.stdout.strip().splitlines()[-1])['capsule_sha256']
observed=call(['hook','post-tool'],dict(session_id=sid,cwd=str(work),work_id=wid,hook_event_name='PostToolUse',tool_name='Bash',
    tool_input={'command':'cord-plg --json memory save --merge'},tool_response={'stdout':saved_x.stdout,'stderr':'','interrupted':False}),wid)
check('window_save_is_observed',observed.returncode==0 and any(e.get('save_accepted') is True and e.get('capsule_sha256')==x for e in events()))
select(head_before);x_raw=location(x).read_bytes();location(x).unlink()
first=show('unreadable-1')
check('unreadable_window_save_is_said_not_hidden','task_history_unavailable:candidate_unreadable' in saves_line(first) and 'next report retries' in saves_line(first) and 'No new progress statement recorded' not in first.stdout and 'Cannot tell' in first.stdout)
check('unreadable_window_save_record_holds_range',delivered()[-1].get('saves_unavailable','').endswith('candidate_unreadable') and 'saves_given_up' not in delivered()[-1])
first_record=delivered()[-1]
# The agent repeats the report in its reply: Stop records an assistant echo of
# the same provision, which must carry its fields and not advance the range.
echo=call(['hook','stop'],dict(session_id=sid,cwd=str(work),work_id=wid,hook_event_name='Stop',
    last_assistant_message='**Cord report**\n'+first_record['text']),wid)
echo_record=delivered()[-1]
check('echoed_unreadable_report_keeps_its_fields',echo.returncode==0 and echo_record.get('channel')=='assistant'
      and echo_record.get('saves_unavailable')==first_record.get('saves_unavailable') and 'saves_given_up' not in echo_record)
second=show('unreadable-2')
check('second_unreadable_report_still_retries','next report retries' in saves_line(second) and delivered()[-1]['scope']['start']==first_record['scope']['start'])
third=show('unreadable-3')
check('third_unreadable_report_gives_up','will not be retried or reported later' in saves_line(third) and delivered()[-1].get('saves_given_up') is True)
after=show('after-give-up')
check('after_giving_up_the_range_moves_on',after.returncode==0 and saves_line(after)=='' and delivered()[-2].get('saves_given_up') is True and delivered()[-1]['scope']['start']>delivered()[-2]['scope']['start'])
location(x).write_bytes(x_raw);location(x).chmod(0o600)
# Q5/Q6: a complete capsule chain does not make incomplete ledger facts valid.
ledger=prefix/'ledger/projections.jsonl'
ledger_raw=ledger.read_bytes()
before_provisions=len([e for e in events() if e.get('kind')=='report_delivered'])
for name, suffix in [('bad-json', b'not-json\n'), ('partial-row', b'{"kind":"checkpoint"}'),
                     ('duplicate-key', b'{"kind":"checkpoint","kind":"other"}\n'),
                     ('nonobject', b'[]\n'), ('invalid-utf8', b'\xff\n')]:
    ledger.write_bytes(ledger_raw+suffix)
    p=call(['memory','report'],wid=wid)
    check('ledger_'+name+'_not_partial_success',p.returncode!=0 and 'report_ledger_unavailable:' in p.stdout and 'result_part' not in obj(p))
    p=show('ledger-'+name)
    check('ledger_'+name+'_display_no_provision',p.returncode==0 and 'unavailable' in p.stdout.lower() and len([e for e in events() if e.get('kind')=='report_delivered'])==before_provisions)
    ledger.write_bytes(ledger_raw)
ledger.unlink()
p=call(['memory','report'],wid=wid)
check('missing_ledger_not_empty_counts',p.returncode!=0 and 'report_ledger_unavailable:' in p.stdout)
ledger.mkdir()
p=call(['memory','report'],wid=wid)
check('nonregular_ledger_not_empty_counts',p.returncode!=0 and 'report_ledger_unavailable:' in p.stdout)
ledger.rmdir();ledger.write_bytes(ledger_raw)
p=call(['memory','report'],wid=wid)
check('restored_ledger_full_report',p.returncode==0 and obj(p).get('work',{}).get('checkpoints')==10)
p=show('ledger-bad-json')
check('ledger_recovery_same_message_provides_once',p.returncode==0 and len([e for e in events() if e.get('kind')=='report_delivered'])==before_provisions+1)
# Saving is a separate operation: unavailable report facts cannot undo a
# published continuation or make default receipt generation require a report.
ledger.write_bytes(ledger_raw+b'broken\n')
p=call(['memory','save','--merge'],dict(stage_note='progress survives unavailable report',next='continue after source repair'),wid)
check('ordinary_save_not_rolled_back_by_bad_report_source',p.returncode==0 and bool(obj(p).get('capsule_sha256')))
ledger.write_bytes(ledger_raw)
sys.path.insert(0,str(Path(sys.argv[2])/'tests/acceptance/fixtures'))
from ledger_read_race import run as ledger_races
checks.extend(ledger_races(box,prefix,work,wid))
passed=sum(ok for _,ok in checks);print(f'summary pass={passed} failed={len(checks)-passed}')
sys.exit(0 if passed==len(checks) else 1)
PY
