"""Exact facts and operation counts, not machine-speed thresholds."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

box = Path(sys.argv[1]).resolve(); root = Path(sys.argv[2]); prefix = box/'prefix'
work = box/'work'; work.mkdir(); cli = str(prefix/'bin/cord-plg'); checks = []
for args in [('init','-q'), ('config','user.email','x@y'), ('config','user.name','x')]:
    subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)
(work/'f').write_text('base\n')
for args in [('add','f'),('commit','-qm','base')]:
    subprocess.run(['git',*args],cwd=work,check=True,capture_output=True)

def check(name, ok, detail=''):
    checks.append(bool(ok)); print(('ok ' if ok else 'not ok ')+name+((' -- '+str(detail)[:500]) if not ok and detail else ''),flush=True)

def call(args, payload=None, wid=None, label=None):
    env = dict(os.environ, CORD_PLG_TIMING='1')
    if wid: env['CORD_PLG_WORK_ID'] = wid
    began=time.monotonic()
    p = subprocess.run([cli,*args], cwd=work,env=env,input=None if payload is None else json.dumps(payload),text=True,capture_output=True,timeout=180)
    p.wall_seconds=time.monotonic()-began
    if label:
        (box/(label+'.stdout')).write_text(p.stdout); (box/(label+'.stderr')).write_text(p.stderr)
    return p

def obj(p): return json.loads(p.stdout)
def counts(p):
    traces=[json.loads(l) for l in p.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return traces[-1].get('counters',{}) if traces else {}
def raw_sources():
    return {str(p):hashlib.sha256(p.read_bytes()).hexdigest() for name in ('events.jsonl','meta.json') for p in (prefix/'sessions').glob('*/'+name)}
def start(label=None): return call(['--json','start'],wid=wid,label=label)
def report(label=None): return call(['--json','memory','report'],wid=wid,label=label)
def hook(kind, more=None):
    body=dict(session_id='native-session',cwd=str(work),work_id=wid,**(more or {}))
    return call(['hook',kind],body,wid=wid)

wid=obj(call(['--json','start','--new-task']))['work_id']
assert call(['--json','memory','save'],dict(objective='contribution fixture',constraints=[],stage='first',unresolved=['open'],evidenceRefs=[],next='continue'),wid).returncode==0
p=call(['start','--agent'],wid=wid)
check('read_only_start_does_not_create_writer_index',p.returncode==0 and not (prefix/'sessions/.active-index').exists(),p.stdout)
s=call(['start','--hook'],dict(session_id='native-session',cwd=str(work),work_id=wid,hook_event_name='SessionStart'),wid)
assert (prefix/'sessions/native-session/events.jsonl').exists(),s.stdout+s.stderr
# Real append owner, followed by report in another process.
assert hook('user-prompt',dict(prompt='Please inspect the fixture.')).returncode==0
p=hook('post-tool',dict(tool_name='Bash',tool_use_id='test-1',tool_input={'command':'python3 -m unittest -q'},tool_response={'stdout':'Ran 3 tests in 0.01s\n\nOK\n','exit_code':0},duration_ms=123))
assert p.returncode==0,p.stdout+p.stderr
cold=report('cold'); hot=report('hot')
check('cross_process_report_exact_facts',cold.returncode==0 and hot.returncode==0 and obj(cold)==obj(hot))
check('hot_report_reclassifies_no_old_events',counts(hot).get('session.events_classified',0)==0 and counts(cold).get('session.events_classified',0)>0,counts(hot))
check('hot_report_reads_no_old_source_bytes',counts(hot).get('session.events_bytes',0)==0,counts(hot))
# The first screen omits `unassigned` when nothing is unassigned and the source read passed.
def first_screen(p): return obj(p).get('unassigned') or {'status':'pass','matched':0}
base=raw_sources(); s0=first_screen(start('summary-hot')); report()
check('queries_do_not_rewrite_authoritative_sources',raw_sources()==base)
p=hook('post-tool',dict(tool_name='Read',tool_use_id='test-2',tool_input={'file_path':str(work/'f')},tool_response={'content':'base'}))
tail=report('tail');again=report()
check('managed_append_only_classifies_tail',p.returncode==0 and tail.returncode==0 and 0<counts(tail).get('session.events_classified',0)<=2,counts(tail))
check('new_tail_visible_and_next_query_stable',obj(tail)==obj(again) and obj(tail)!=obj(hot))
check('managed_append_preserves_discovery',counts(tail).get('session.catalog_rebuilds',0)==0,counts(tail))
# The source is still the authority; no hot-cache error becomes partial success.
log=prefix/'sessions/native-session/events.jsonl'; original=log.read_bytes()
with log.open('ab') as f: f.write(b'{"x":1,"x":2}\n')
stale=start()
check('hot_summary_rejects_changed_member_before_report',obj(stale).get('unassigned',{}).get('status')=='inconclusive' and obj(stale)['unassigned'].get('matched') is None,stale.stdout)
bad=report('bad')
check('invalid_original_refuses_complete_report',bad.returncode!=0 and 'result_part' not in obj(bad))
log.write_bytes(original); healed=first_screen(start())
check('hot_summary_recovers_after_source_repair_without_report',healed.get('status')=='pass' and healed.get('matched')==s0.get('matched'),(healed,s0))
with log.open('ab') as f: f.write(b'{"kind":"prompt","text":"legacy writer","attribution":"unassigned","ts":"2000-01-01T00:00:00Z"}\n')
grown=first_screen(start())
check('hot_summary_counts_valid_external_append_without_report',grown.get('status')=='pass' and grown.get('matched')==s0['matched']+1,(grown,s0))
log.write_bytes(original); assert first_screen(start())['matched']==s0['matched']
repaired=report()
check('source_repair_recovers_identical_report',repaired.returncode==0 and obj(repaired)==obj(again))
header=log.parent/'.report-inputs/current.json'
v=json.loads(header.read_text())['value']; chunk=log.parent/'.report-inputs'/v['cache']/'0.json'
chunk.write_text('{broken')
rebuilt=report()
check('corrupt_contribution_rebuilds_from_original',rebuilt.returncode==0 and obj(rebuilt)==obj(again) and counts(rebuilt).get('session.contribution_rebuilds',0)>0)
# Unannounced writer metadata/source changes must not be blessed by a later
# managed writer. Directory deletion and legacy marker changes force discovery.
cat=prefix/'sessions/.active-index/catalog/current.json'
a=obj(start()); assert cat.exists()
idx=prefix/'sessions/.active-index/candidates.json'; idx.write_bytes(idx.read_bytes())
legacy=start()
check('legacy_writer_stamp_forces_discovery',legacy.returncode==0 and counts(legacy).get('session.catalog_rebuilds',0)>0,counts(legacy))
# A fixture-only legacy session has no origin record; it is read by the real
# compatibility path, not by a second implementation of the classifier.
def legacy_session(sid, workspace, events):
    d=prefix/'sessions'/sid; d.mkdir()
    meta=dict(schema='cord-plg-session/v1',session_id=sid,workspace=workspace,host='fixture',source='startup',started='2000-01-01T00:00:00Z',ended='2000-01-01T00:00:01Z',end_kind='stopped',events=len(events))
    (d/'meta.json').write_text(json.dumps(meta)); (d/'events.jsonl').write_text(''.join(json.dumps(e)+'\n' for e in events)); return d
u=legacy_session('unassigned',str(work),[
    dict(kind='tool',name='Bash',command='true',attribution='unassigned',attribution_error='fixture',exit_code=0,ts='2000-01-01T00:00:00Z'),
    dict(kind='prompt',text='unassigned words',attribution='unassigned',ts='2000-01-01T00:00:01Z')])
us=start(); ur=report(); expected=dict(obj(ur)['unassigned']); expected.pop('entries'); expected['shown']=0
check('cumulative_world_summary_matches_complete_query',obj(us).get('unassigned')==expected,(obj(us).get('unassigned'),expected))
audit=call(['--json','memory','audit','--session','unassigned'])
check('explicit_source_audit_invalidates_cumulative_generation',audit.returncode==0 and counts(start()).get('session.catalog_rebuilds',0)>0,audit.stdout)
shutil.rmtree(u)
extra=legacy_session('extra',str(work),[]); discovery=start()
check('new_legacy_directory_invalidates_catalog',discovery.returncode==0 and counts(discovery).get('session.catalog_rebuilds',0)>0)
shutil.rmtree(extra); removed=start()
check('removed_directory_invalidates_catalog',removed.returncode==0 and counts(removed).get('session.catalog_rebuilds',0)>0)
# Damaged metadata cannot be hidden by the cached row.
extra=legacy_session('bad-meta',str(work),[]); start(); meta=(extra/'meta.json').read_bytes(); (extra/'meta.json').write_text('{bad')
stale=start()
check('hot_summary_rejects_changed_meta_before_report',obj(stale).get('unassigned',{}).get('status')=='inconclusive' and obj(stale)['unassigned'].get('matched') is None,stale.stdout)
broken=report()
check('malformed_metadata_is_not_empty_success',broken.returncode!=0 and 'result_part' not in obj(broken))
(extra/'meta.json').write_bytes(meta); start(); shutil.rmtree(extra)
# Legacy stale fold coverage must be validated once, not invalidate the
# same report input generation again on every metadata reread.
meta_path=log.parent/'meta.json'; legacy_meta=json.loads(meta_path.read_text())
legacy_meta.update(_cord_folded_bytes=0,_cord_coverage_stamp=[])
meta_path.write_text(json.dumps(legacy_meta))
fold_cold=report(); fold_hot=report()
check('legacy_fold_metadata_reuses_validated_report_inputs',fold_hot.returncode==0 and obj(fold_hot)==obj(fold_cold) and counts(fold_hot).get('session.events_bytes',0)==0 and counts(fold_hot).get('session.events_classified',0)==0,counts(fold_hot))
# Scale gates separate returned rows from global history. Both distribution
# shapes and both sizes use the same production entry and counters.
scale=[]
for concentrated in (False,True):
    for n in (1000,2000):
        lo=0 if n==1000 else 1000
        for i in range(lo,n):
            legacy_session(f'scale-{i:04}',str(work) if concentrated else str(box/f'other-{i%19}'),[])
        before=raw_sources(); c=start(f'scale-{concentrated}-{n}-cold'); h=start(f'scale-{concentrated}-{n}-hot')
        k=counts(h); scale.append(dict(concentrated=concentrated,n=n,cold=counts(c),hot=k,cold_wall_seconds=c.wall_seconds,hot_wall_seconds=h.wall_seconds))
        check(f'scale_{concentrated}_{n}_cold_hot_success',c.returncode==0 and h.returncode==0)
        check(f'scale_{concentrated}_{n}_no_global_enumeration',k.get('session.dirs_enumerated',0)==0,k)
        check(f'scale_{concentrated}_{n}_no_raw_history',k.get('session.events_bytes',0)==0 and k.get('session.events_classified',0)==0,k)
        members=sum(json.loads(p.read_text()).get('workspace')==str(work) for p in (prefix/'sessions').glob('*/meta.json'))
        check(f'scale_{concentrated}_{n}_checks_only_workspace_member_stamps',k.get('session.catalog_source_stats',0)==2*members,k)
        check(f'scale_{concentrated}_{n}_source_unchanged',raw_sources()==before)
        rh=report(f'scale-{concentrated}-{n}-report'); rk=counts(rh)
        check(f'scale_{concentrated}_{n}_report_skips_unrelated_sources',rh.returncode==0 and rk.get('session.events_bytes',0)==0 and rk.get('session.meta_reads',0)<10,rk)
    for d in (prefix/'sessions').glob('scale-*'): shutil.rmtree(d)
(box/'scale.json').write_text(json.dumps(scale,indent=2))
# Initialized MCP must exercise the same cache, not just shell start.
messages=[{'jsonrpc':'2.0','id':1,'method':'initialize','params':{}},
 {'jsonrpc':'2.0','id':2,'method':'tools/call','params':{'name':'memory_start','arguments':{'workspace':str(work),'work_id':wid}}},
 {'jsonrpc':'2.0','id':3,'method':'tools/call','params':{'name':'memory_save','arguments':{'workspace':str(work),'stage_note':'cached report through MCP','report':True}}}]
mcp=subprocess.run([cli,'mcp'],input=''.join(json.dumps(m)+'\n' for m in messages),cwd=work,env=dict(os.environ,CORD_PLG_MCP_DETAIL='full',CORD_PLG_TIMING='1'),text=True,capture_output=True,timeout=180)
replies={v['id']:v for v in map(json.loads,mcp.stdout.splitlines()) if 'id' in v}; r=replies.get(3,{}).get('result',{})
check('initialized_mcp_returns_new_progress',mcp.returncode==0 and not r.get('isError') and 'cached report through MCP' in r.get('structuredContent',{}).get('user_report',{}).get('text',''),r)
traces=[json.loads(l) for l in mcp.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
save_traces=[t for t in traces if 'memory_save' in t.get('context','')]
check('mcp_report_language_reuses_one_fact_window',len(save_traces)==1 and sum(s['name']=='report.lineage' for s in save_traces[0]['spans'])==1,[(t.get('context'),sum(s['name']=='report.lineage' for s in t['spans'])) for t in traces])
(box/'mcp.stderr').write_text(mcp.stderr)

# Pause the actual cold source read. The source writer and start must finish
# before release; a timing comparison is not proof of lock independence.
import platform
sys.path.insert(0, str(root/'tests/acceptance/fixtures'))
from ledger_projection_race import SHIM
race=box/'cold-race'; race.mkdir(); (race/'pause.c').write_text(SHIM)
lib=race/('pause.dylib' if platform.system()=='Darwin' else 'pause.so')
flags=['-dynamiclib'] if platform.system()=='Darwin' else ['-shared','-fPIC','-ldl']
subprocess.run(['cc','-O0',str(race/'pause.c'),*flags,'-o',str(lib)],check=True,capture_output=True)
# Neither source nor source-validation state is removed, only derived views.
cat.unlink(missing_ok=True); header.unlink(missing_ok=True)
(race/'release-2').touch()
env=dict(os.environ,CORD_PLG_TIMING='1',LEDGER_TEST_SOURCE=str(log),LEDGER_TEST_BARRIER=str(race),LEDGER_TEST_PHASE='read')
env['DYLD_INSERT_LIBRARIES' if platform.system()=='Darwin' else 'LD_PRELOAD']=str(lib)
with (race/'stdout').open('w') as out, (race/'stderr').open('w') as err:
    reader=subprocess.Popen([str(prefix/'bin/cord-plg-native'),'--prefix',str(prefix),'--mode','json','--work-id',wid,'report'],cwd=work,env=env,stdout=out,stderr=err)
    try:
        deadline=time.monotonic()+120
        while not (race/'ready-1').exists() and reader.poll() is None and time.monotonic()<deadline:
            time.sleep(.01)
        arrived=(race/'ready-1').exists(); check('cold_reader_reaches_real_source_barrier',arrived)
        if arrived:
            p=hook('post-tool',dict(tool_name='Read',tool_use_id='test-during-cold',tool_input={'file_path':str(work/'f')},tool_response={'content':'base'}))
            check('source_append_completes_while_cold_reader_paused',p.returncode==0 and reader.poll() is None)
            p=call(['--json','memory','save','--merge'],dict(stage_note='save while session reader paused'),wid)
            check('save_completes_while_cold_reader_paused',p.returncode==0 and reader.poll() is None,p.stdout)
            p=start(); check('start_completes_while_cold_reader_paused',p.returncode==0 and reader.poll() is None)
    finally:
        (race/'release-1').touch()
        try: reader.wait(timeout=120)
        except subprocess.TimeoutExpired: reader.kill(); reader.wait()
    check('changed_source_never_publishes_partial_report',reader.returncode==0 or 'result_part' not in json.loads((race/'stdout').read_text()))

inventory=call(['--json','memory','gc','--dry-run'])
check('inventory_recognizes_disposable_session_views',inventory.returncode==0 and obj(inventory).get('result')=='pass',inventory.stdout)

# Derived publication failure cannot reverse an accepted source write.
start(); cat.unlink(); cat.mkdir()
p=hook('post-tool',dict(tool_name='Read',tool_use_id='test-cache-fault',tool_input={'file_path':str(work/'f')},tool_response={'content':'base'}))
check('catalog_publication_failure_keeps_source_append',p.returncode==0 and 'test-cache-fault' in log.read_text())
shutil.rmtree(cat.parent); cat.parent.write_text('unavailable derived root')
p=report()
check('nonregular_catalog_root_falls_back_to_source',p.returncode==0 and obj(p).get('result')=='pass',p.stdout)
cat.parent.unlink(); outside=box/'unowned-cache'; outside.mkdir(); (outside/'keep').write_text('untouched')
cat.parent.symlink_to(outside,target_is_directory=True)
p=report()
check('catalog_symlink_never_read_or_written',p.returncode==0 and sorted(x.name for x in outside.iterdir())==['keep'],p.stdout)
cat.parent.unlink()
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}',flush=True)
raise SystemExit(0 if all(checks) else 1)
