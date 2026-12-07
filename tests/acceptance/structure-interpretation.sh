#!/bin/sh
# W5 step 2: who gave a reading, and what retract may withdraw.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/structure-interpretation.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=structure-interpretation\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email test@example.invalid; git -C "$BOX/work" config user.name test
printf 'fixture\n' > "$BOX/work/a"; git -C "$BOX/work" add a; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json,os,subprocess,sys
from pathlib import Path
b=Path(sys.argv[1]); w=b/'work'; p=b/'prefix'; cli=str(p/'bin/cord-plg'); checks=[]
env={k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p/'home'),CORD_PLG_PREFIX=str(p),CORD_PLG_HOST='claude-code')
def call(args,data=None):
 r=subprocess.run([cli,*args],cwd=w,env=env,input=json.dumps(data) if data is not None else '',text=True,capture_output=True,timeout=120)
 with (b/'calls.jsonl').open('a') as f: f.write(json.dumps({'args':args,'input':data,'exit_code':r.returncode,'stdout':r.stdout,'stderr':r.stderr})+'\n')
 try: return json.loads(r.stdout.strip().splitlines()[-1])
 except (ValueError,IndexError): return {'raw':r.stdout,'stderr':r.stderr}
def check(n,ok,detail=None):
 checks.append(bool(ok));print(('ok ' if ok else 'not ok ')+n+('' if ok or detail is None else ' '+json.dumps(detail)[:300]),flush=True)
def hook(text):return call(['hook','user-prompt'],dict(session_id='owner',cwd=str(w),hook_event_name='UserPromptSubmit',prompt=text))
def save(**a):return call(['--json','memory','save','--merge'],a)
def rel(reply,rid):
 cap=json.loads((p/'workspace-checkpoints'/reply['capsule_sha256'][7:]/'capsule.json').read_text())
 return next((r for r in cap['structure']['relations'] if r['id']==rid),{})
call(['start','--hook'],dict(session_id='owner',cwd=str(w),hook_event_name='SessionStart',source='startup'))
check('task_saved',save(objective='Interpretation fixture',stage_note='start').get('result')=='pass')
hook('Keep the public API stable. You could also rename the helper.')
r=save(structure_delta={'read_revision':0,'changes':[
 {'kind':'requirement','text':'Public API stays stable','quote':'Keep the public API stable.'},
 {'kind':'suggestion','text':'Rename the helper','quote':'You could also rename the helper.'},
 {'kind':'requirement','text':'Agent reading without a quote'}]})
check('registered',r.get('result')=='pass',r)
check('user_words_accepted_are_the_users_reading',rel(r,'r1.1').get('accepted')=='accepted' and rel(r,'r1.1').get('interpretation')=='user')
check('user_quoted_suggestion_is_the_agents_reading',rel(r,'r1.2').get('accepted')=='proposed' and rel(r,'r1.2').get('interpretation')=='agent' and rel(r,'r1.2')['source']['kind']=='user')
# F4: the agent withdraws its own inactive reading even when it cites the user.
x=save(structure_delta={'read_revision':1,'changes':[{'op':'retract','target':'r1.2'}]})
gone=rel(x,'r1.2') if x.get('result')=='pass' else {}
check('agent_retracts_user_quoted_proposal',x.get('result')=='pass' and gone.get('accepted')=='revoked',x)
check('retract_keeps_the_users_source',gone.get('source',{}).get('quote')=='You could also rename the helper.' and gone.get('source',{}).get('prompt_sha256','').startswith('sha256:'))
h=call(['--json','memory','history','--kind','prompt','--grep','rename the helper'])
check('instruction_still_in_history',len(h.get('entries',[]))==1,h)
y=save(structure_delta={'read_revision':2,'changes':[{'op':'retract','target':'r1.1'}]})
check('active_user_relation_cannot_be_retracted',y.get('result')!='pass' and 'structure_retract_not_authorized' in json.dumps(y),y)
z=save(structure_delta={'read_revision':2,'changes':[{'op':'retract','target':'r1.3'}]})
check('agent_proposal_without_quote_still_retracts',z.get('result')=='pass',z)
# One of two writers at the same read revision wins; the other is refused whole.
hook('Keep logs quiet.')
a=save(structure_delta={'read_revision':3,'changes':[{'kind':'suggestion','text':'Quiet logs','quote':'Keep logs quiet.'}]})
r1=save(structure_delta={'read_revision':4,'changes':[{'op':'retract','target':'r4.1'}]})
r2=save(structure_delta={'read_revision':4,'changes':[{'op':'retract','target':'r4.1'}]})
check('retract_race_has_one_winner',a.get('result')=='pass' and r1.get('result')=='pass' and r2.get('result')!='pass' and 'structure_stale_read' in json.dumps(r2),[a.get('result'),r1.get('result'),r2])
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
