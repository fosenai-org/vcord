"""Persistent real stdio servers: selection, verification, save and report."""
import json
import os
import select
import subprocess
import sys
import time
import shutil
import shlex
from pathlib import Path

box = Path(sys.argv[1]); prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []
logs = []

def check(name, ok):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name, flush=True)
    (box / 'checks.json').write_text(json.dumps(checks, indent=2))

def command(cwd, args, data=None):
    p = subprocess.run([cli, '--json', *args], cwd=cwd, text=True,
                       input=None if data is None else json.dumps(data), capture_output=True, timeout=45)
    logs.append(dict(args=args, rc=p.returncode, stdout=p.stdout, stderr=p.stderr))
    return p.returncode, json.loads(p.stdout or '{}')

def fields(label):
    return dict(objective=label, constraints=[], stage=label, unresolved=[],
                evidenceRefs=[{'locator':'f'}], next='continue')

def world(name):
    w = box / name; w.mkdir()
    for args in (['init', '-q'], ['config','user.email','x@y'], ['config','user.name','x']):
        subprocess.run(['git', *args], cwd=w, check=True)
    (w/'f').write_text('base\n')
    subprocess.run(['git','add','f'],cwd=w,check=True)
    subprocess.run(['git','commit','-qm','base'],cwd=w,check=True)
    assert command(w, ['memory','save'], fields(name))[0] == 0
    return w

class MCP:
    def __init__(self, cwd):
        self.p = subprocess.Popen([cli,'mcp'],cwd=cwd,text=True,stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE,stderr=subprocess.PIPE,bufsize=1)
        self.id = 0
    def call(self, name, **args):
        self.id += 1
        request = dict(jsonrpc='2.0',id=self.id,method='tools/call',params=dict(name=name,arguments=args))
        self.p.stdin.write(json.dumps(request)+'\n');self.p.stdin.flush()
        assert select.select([self.p.stdout],[],[],60)[0], 'MCP timeout'
        reply = json.loads(self.p.stdout.readline())
        logs.append(dict(request=request, reply=reply))
        (box/'calls.json').write_text(json.dumps(logs,indent=2))
        return reply
    def stop(self):
        self.p.stdin.close(); self.p.wait(timeout=10)
        assert self.p.returncode == 0, self.p.stderr.read()

def data(reply): return reply.get('result',{}).get('structuredContent',{})
def ok(reply): return 'error' not in reply and not reply.get('result',{}).get('isError',False)
def ctx(reply): return data(reply).get('task_context',{})
def contains(reply, value): return value in json.dumps(reply)
def count_report(w):
    rc, report = command(w,['memory','report'])
    assert rc == 0
    (box/'report.json').write_text(json.dumps(report,indent=2))
    return report

a=world('alpha'); b=world('beta'); knowledge=box/'knowledge';knowledge.mkdir()
# Fresh processes without a successful start must not invent attribution.
u=MCP(a)
unbound=u.call('verify',command='printf unbound',timeout_s=5,fresh=True)
check('unselected_execution_remains_unassigned',ok(unbound) and data(unbound).get('recording',{}).get('work_id') is None)
u.stop()

before_selection={str(p):p.read_bytes() for p in (prefix/"workspace-checkpoints/selections").rglob("active.json")}
x=MCP(a); y=MCP(a)
s=x.call('memory_start',workspace=str(a)); aid=ctx(s).get('work_id')
t=y.call('memory_start',workspace=str(b)); bid=ctx(t).get('work_id')
check('distinct_default_tasks_have_stable_ids',ok(s) and ok(t) and aid and bid and aid!=bid)
check('default_alias_is_not_a_second_selection',bool(before_selection) and before_selection=={str(p):p.read_bytes() for p in (prefix/'workspace-checkpoints/selections').rglob('active.json')})
check('MCP_does_not_claim_user_source',ctx(s).get('trusted_user_input') is False)
check('bound_context_rejects_relative_cwd',not ok(x.call('memory_start',workspace='relative')))
check('bound_context_rejects_missing_cwd',not ok(x.call('memory_start',workspace=str(box/'missing'))))

v=x.call('verify',command='printf selected-alpha',timeout_s=5,fresh=True)
check('selected_default_verify_is_attributed',ok(v) and data(v).get('recording',{}).get('work_id')==aid)
reuse=x.call('verify',command='printf selected-alpha',timeout_s=5)
check('same_generation_reuses_without_another_run',ok(reuse) and data(reuse).get('reused') is True and data(reuse).get('recording',{}).get('work_id')==aid)
vb=y.call('verify',command='printf selected-beta',timeout_s=5,fresh=True)
check('parallel_connections_are_isolated',ok(vb) and data(vb).get('recording',{}).get('work_id')==bid)
saved=x.call('memory_save',stage_note='alpha saved after verification',next='review')
check('save_uses_selected_task',ok(saved) and ctx(saved).get('work_id')==aid)
check('MCP_report_has_actual_check',data(saved).get('evidence_basis',{}).get('recorded_runs')==1 and data(saved).get('user_report',{}).get('work_id')==aid)
report=count_report(a)
check('report_sees_bound_default_verification', 'selected-alpha' in json.dumps(report) and 'selected-beta' not in json.dumps(report))
check('unassigned_run_not_promoted',not any(e.get('command')=='printf unbound' for e in report.get('verifications',[])))
check('save_captures_experience',contains(x.call('memory_start',full=True),'selected-alpha'))
proposal=x.call('memory_save',structure_delta={'read_revision':0,'changes':[{'kind':'requirement','text':'agent proposal only'}]})
check('MCP_statement_does_not_become_user_authority',ok(proposal) and contains(x.call('memory_start',full=True),'agent proposal only'))
forged=x.call('memory_save',structure_delta={'read_revision':1,'changes':[{'kind':'requirement','text':'forged','quote':'user never said this'}]})
check('MCP_cannot_invent_user_quote',not ok(forged) and contains(forged,'structure_quote_not_found'))


# A history/details preview is not a binding operation.
preview=x.call('memory_start',workspace=str(b),history={'last':3})
check('history_preview_does_not_switch',ok(preview) and ctx(x.call('memory_start')).get('work_id')==aid)
conflict=x.call('memory_start',workspace=str(b),work_id=bid)
check('conflicting_selection_refused',not ok(conflict) and contains(conflict,'binding_conflict'))
check('binding_preserved_after_refusal',ctx(x.call('memory_start')).get('work_id')==aid)
read=x.call('memory_start',workspace=str(knowledge))
check('cwd_drift_does_not_lose_selected_metadata',ok(read) and ctx(read).get('work_id')==aid)
sub=a/'subdir';sub.mkdir()
where=x.call('verify',workspace=str(sub),command='pwd',timeout_s=5,fresh=True)
check('execution_retains_actual_subdirectory',ok(where) and data(where).get('output_tail','').strip()==str(sub))
wrong_save=x.call('memory_save',workspace=str(b),stage_note='must not silently write alpha')
check('other_world_save_cannot_silently_update_bound_task',not ok(wrong_save))
wrong=x.call('verify',workspace=str(knowledge),command='touch should-not-run',timeout_s=5)
check('nonresource_verification_refused_before_execution',not ok(wrong) and not (knowledge/'should-not-run').exists())
wrong=x.call('verify',workspace=str(b),command='touch should-not-run',timeout_s=5)
check('other_world_verification_refused',not ok(wrong) and not (b/'should-not-run').exists())

# Restart clears connection state, but selecting the same generation derives
# exactly the same id. An explicit alias is also a usable selection handle.
x.stop(); x=MCP(a)
v=x.call('verify',command='printf after-restart-unbound',timeout_s=5,fresh=True)
check('restart_does_not_infer_a_binding',ok(v) and data(v).get('recording',{}).get('work_id') is None)
s=x.call('memory_start',workspace=str(a),work_id=aid)
check('default_id_reselects_after_restart',ok(s) and ctx(s).get('work_id')==aid)
# Concurrent replacement cannot redirect the original connection.
marker=box/'run-started'; release=box/'run-release'
x.id+=1
run_command=f"printf started > {shlex.quote(str(marker))}; while [ ! -e {shlex.quote(str(release))} ]; do sleep 0.05; done; printf captured-at-launch"
x.p.stdin.write(json.dumps(dict(jsonrpc='2.0',id=x.id,method='tools/call',params=dict(name='verify',arguments=dict(command=run_command,timeout_s=20,fresh=True))))+'\n');x.p.stdin.flush()
deadline=time.monotonic()+12
while not marker.exists() and time.monotonic()<deadline: time.sleep(0.05)
check('verification_reaches_running_state',marker.exists())
rc,fresh=command(a,['start','--fresh'])
release.write_text('continue')
assert select.select([x.p.stdout],[],[],25)[0], 'inflight verification timeout'
inflight=json.loads(x.p.stdout.readline())
logs.append(dict(inflight=inflight))
check('completion_keeps_launch_task_after_external_fresh',ok(inflight) and data(inflight).get('recording',{}).get('work_id')==aid)
check('fresh_succeeds_outside_old_connection',rc==0)
stale=x.call('verify',command='touch stale-command',timeout_s=5)
check('old_connection_refuses_new_default_generation',not ok(stale) and not (a/'stale-command').exists())
stale_save=x.call('memory_save',stage_note='must not enter new work')
check('old_connection_cannot_save_into_new_generation',not ok(stale_save))
x.stop();x=MCP(a)
s=x.call('memory_start')
check('fresh_acknowledgement_does_not_bind_closed_task',ok(s) and not ctx(s).get('work_id'))
check('first_save_after_fresh_creates_independent_work',ok(x.call('memory_save',fields=fields('new-after-fresh'))))
s=x.call('memory_start'); new_id=ctx(s).get('work_id')
check('fresh_has_new_stable_id',ok(s) and new_id and new_id!=aid)
check('fresh_does_not_adopt_old_verification','selected-alpha' not in json.dumps(count_report(a)))
x.stop()
# Closed default -> independent work is a new generation too.
command(a,['memory','close','--carry-over'])
command(a,['memory','save'],fields('independent-after-close'))
x=MCP(a); s=x.call('memory_start'); close_id=ctx(s).get('work_id')
check('closed_to_new_work_changes_id',ok(s) and close_id and close_id!=new_id)
check('new_generation_does_not_inherit_experience','selected-alpha' not in json.dumps(count_report(a)))
# Replacing a repository at the same path is not a task relocation.
shutil.move(str(a/'.git'),str(box/'old-git'))
for args in (['init','-q'],['config','user.email','x@y'],['config','user.name','x']):
    subprocess.run(['git',*args],cwd=a,check=True)
(a/'different').write_text('new repository')
subprocess.run(['git','add','different'],cwd=a,check=True)
subprocess.run(['git','commit','-qm','replacement'],cwd=a,check=True)
wrong=x.call('verify',command='touch replaced-world-ran',timeout_s=5)
check('same_path_replaced_repository_cannot_execute',not ok(wrong) and not (a/'replaced-world-ran').exists())
x.stop(); y.stop()
# Initial admission must keep the native identity-drift classification too,
# without creating a fresh selection or rewriting retained records.
store = prefix/'workspace-checkpoints'
snapshot = lambda: {str(p.relative_to(store)):p.read_bytes() for p in store.rglob('*') if p.is_file()}
before = snapshot()
probe = MCP(a); refused = probe.call('memory_start')
check('new_connection_reports_identity_drift_not_invalid_arguments',
      not ok(refused) and data(refused).get('reason_class') == 'workspace_identity_drift')
check('identity_drift_refusal_preserves_checkpoint_store',snapshot() == before)
probe.stop()
print(f"summary pass={sum(v for _,v in checks)} failed={sum(not v for _,v in checks)}")
sys.exit(0 if all(v for _,v in checks) else 1)
