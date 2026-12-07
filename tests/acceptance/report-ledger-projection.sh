#!/bin/sh
# Real native writers/readers across processes; all data belongs to this fixture.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d)
trap 'result=$?; if [ "$result" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=report-ledger-projection\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
export CORD_PLG_PREFIX="$PREFIX" HOME="$PREFIX/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export PLG_PROJECTION_FIXTURES="$ROOT/tests/acceptance/fixtures"
unset CORD_PLG_WORK_ID CORD_PLG_SESSION_ID CORD_PLG_TIMING
python3 -B - "$BOX" <<'PY'
import json, os, shutil, subprocess, sys
from pathlib import Path
box=Path(sys.argv[1]).resolve();prefix=box/'prefix';work=box/'work';work.mkdir()
cli=str(prefix/'bin/cord-plg');checks=[]
def check(name,ok):
    checks.append(bool(ok));print(('ok ' if ok else 'not ok ')+name,flush=True)
def call(args,payload=None,wid=None):
    env=dict(os.environ,CORD_PLG_TIMING='1')
    if wid:env['CORD_PLG_WORK_ID']=wid
    p=subprocess.run([cli,'--json',*args],cwd=work,env=env,input=None if payload is None else json.dumps(payload),text=True,capture_output=True,timeout=120)
    return p
def obj(p):return json.loads(p.stdout)
def counts(p):
    traces=[json.loads(l) for l in p.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return traces[-1].get('counters',{}) if traces else {}
for args in [('init','-q'),('config','user.email','x@y'),('config','user.name','x')]:subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)
(work/'f').write_text('base\n');subprocess.run(['git','add','f'],cwd=work,check=True);subprocess.run(['git','commit','-qm','base'],cwd=work,check=True)
wid=obj(call(['start','--new-task']))['work_id']
p=call(['memory','save'],dict(objective='ledger fixture',constraints=[],stage='first progress',unresolved=['open'],evidenceRefs=[],next='continue'),wid)
assert p.returncode==0,p.stdout
ledger=prefix/'ledger/projections.jsonl';view=ledger.parent/'.report-fold-v1';hint=ledger.parent/'.append-coverage-v1.json'
# Representative irrelevant projection rows: must be checked on cold build,
# never classified repeatedly on a warm cross-process report.
with ledger.open('ab') as f:
    for i in range(500):f.write((json.dumps(dict(kind='projection',payload='x'*4096,index=i))+'\n').encode())
expected_rows=len(ledger.read_bytes().splitlines())
cold=call(['memory','report'],wid=wid);warm=call(['memory','report'],wid=wid)
check('cold_build_checks_every_source_row',cold.returncode==0 and counts(cold).get('ledger.source_rows')==expected_rows)
check('cross_process_warm_report_reads_no_source_rows',warm.returncode==0 and counts(warm).get('ledger.source_rows',0)==0)
check('cold_warm_complete_report_identical',obj(cold)==obj(warm))
head_before=(view/'HEAD.json').stat().st_ino;hint_before=hint.stat().st_ino
idle=call(['memory','report'],wid=wid)
check('idle_report_does_not_republish_view',idle.returncode==0 and (view/'HEAD.json').stat().st_ino==head_before and hint.stat().st_ino==hint_before)
epoch=json.loads((view/'HEAD.json').read_text())['body']['epoch']
p=call(['memory','save','--merge'],dict(stage_note='second progress'),wid)
tail=call(['memory','report'],wid=wid)
check('managed_save_preserves_epoch_and_new_progress',p.returncode==0 and tail.returncode==0 and 'second progress' in tail.stdout and json.loads((view/'HEAD.json').read_text())['body']['epoch']==epoch)
check('managed_save_tail_does_not_reparse_full_source',counts(p).get('ledger.source_rows',0)+counts(tail).get('ledger.source_rows',0)<20)
with ledger.open('ab') as f:f.write(b'{"kind":"unmanaged_writer"}\n')
legacy=call(['memory','report'],wid=wid)
check('old_writer_forces_full_rebuild',legacy.returncode==0 and counts(legacy).get('ledger.source_rows')==len(ledger.read_bytes().splitlines()))
refs=json.loads((view/'HEAD.json').read_text())['body']['buckets'];assert refs
first=next(iter(refs));(view/(first+'.json')).write_text('{}')
repaired=call(['memory','report'],wid=wid)
check('broken_derived_bucket_rebuilds_from_source',repaired.returncode==0 and counts(repaired).get('ledger.source_rows')==len(ledger.read_bytes().splitlines()) and obj(repaired)==obj(legacy))
raw=ledger.read_bytes();ledger.write_bytes(raw+b'{"a":1,"a":2}\n')
bad=call(['memory','report'],wid=wid)
check('bad_tail_not_partial_success',bad.returncode!=0 and 'invalid_line:' in bad.stdout and 'result_part' not in obj(bad))
ledger.write_bytes(raw)
audit=call(['memory','audit-ledger'])
check('explicit_audit_reads_all_bytes_once',audit.returncode==0 and obj(audit)['source_bytes']==len(raw) and counts(audit).get('ledger.source_bytes')==len(raw))
check('audit_rejects_fresh_escape',call(['--fresh','memory','audit-ledger']).returncode!=0)
# Audit detects an equal-length mutation even in ignored rows. Hot metadata
# invalidation is not claimed to be an adversarial authentication mechanism.
changed=raw.replace(b'"unmanaged_writer"',b'"unmanaged_writeX"');assert changed!=raw and len(changed)==len(raw)
ledger.write_bytes(changed);failed=call(['memory','audit-ledger'])
check('audit_detects_changed_covered_bytes',failed.returncode!=0 and 'audit_diverged' in failed.stdout)
blocked=call(['memory','report'],wid=wid)
check('known_audit_failure_blocks_hot_report',blocked.returncode!=0 and 'audit_required' in blocked.stdout)
head_raw=(view/'HEAD.json').read_bytes();(view/'HEAD.json').unlink()
lost=call(['memory','audit-ledger'])
check('lost_checkpoint_does_not_clear_known_audit_failure',lost.returncode!=0 and 'audit_recovery_checkpoint_unavailable' in lost.stdout)
(view/'HEAD.json').write_bytes(head_raw)
ledger.write_bytes(raw);recover=call(['memory','audit-ledger']);after=call(['memory','report'],wid=wid)
check('repaired_original_audit_restores_reports',recover.returncode==0 and after.returncode==0)
# Initialized MCP shares this exact reader; a default save still does not
# provide a report, while an explicit report returns the newly saved progress.
messages=[{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}},
 {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_start","arguments":{"workspace":str(work),"work_id":wid}}},
 {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_save","arguments":{"workspace":str(work),"stage_note":"MCP without report"}}},
 {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_save","arguments":{"workspace":str(work),"stage_note":"MCP requested report","report":True}}}]
mcp=subprocess.run([cli,'mcp'],input=''.join(json.dumps(m)+'\n' for m in messages),cwd=work,env=dict(os.environ,CORD_PLG_MCP_DETAIL='full'),text=True,capture_output=True,timeout=120)
replies={v['id']:v for v in map(json.loads,mcp.stdout.splitlines()) if 'id' in v}
r3=replies.get(3,{}).get('result',{});r4=replies.get(4,{}).get('result',{})
check('mcp_default_save_still_provides_no_report',mcp.returncode==0 and not r3.get('isError') and r3.get('structuredContent',{}).get('user_report',{}).get('report_status')=='not_requested')
check('mcp_requested_report_contains_new_progress',not r4.get('isError') and 'MCP requested report' in r4.get('structuredContent',{}).get('user_report',{}).get('text',''))
# Pause the actual cold reader before parsing and syncing. Source writers must
# finish before it resumes; no elapsed-time speedup assertion substitutes for it.
sys.path.insert(0, str(Path(os.environ['PLG_PROJECTION_FIXTURES'])))
from ledger_projection_race import run as projection_races
checks.extend(ok for _,ok in projection_races(box,prefix,work,wid))
# No writable derived directory: source success is still source success.
shutil.rmtree(view);view.write_text('blocked')
saved=call(['memory','save','--merge'],dict(stage_note='accepted without cache'),wid)
uncached=call(['memory','report'],wid=wid)
check('cache_failure_does_not_refuse_saved_progress',saved.returncode==0 and uncached.returncode==0 and 'accepted without cache' in uncached.stdout)
# Management audit has no report provision side effect.
provided_before=list((prefix/'sessions').rglob('events.jsonl')) if (prefix/'sessions').exists() else []
provided_before={str(p):p.read_bytes() for p in provided_before}
call(['memory','audit-ledger'])
check('audit_does_not_create_or_advance_report_provision',provided_before=={str(p):p.read_bytes() for p in (prefix/'sessions').rglob('events.jsonl')})
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}',flush=True)
raise SystemExit(0 if all(checks) else 1)
PY
