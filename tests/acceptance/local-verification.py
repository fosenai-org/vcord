"""Real MCP/CLI, with release handshakes rather than a 300-second sleep."""
import hashlib
import json
import os
from pathlib import Path
import select
import shlex
import subprocess
import sys
import time
import concurrent.futures
import threading

box = Path(sys.argv[1]); prefix = box/'prefix'; work = box/'work'; work.mkdir()
cli = str(prefix/'bin/cord-plg'); native = str(prefix/'bin/cord-plg-native')
env = {k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(prefix/'home'), CORD_PLG_PREFIX=str(prefix), CORD_PLG_VERIFY_TIERS='0')
checks = []
def check(name, ok):
    checks.append(bool(ok)); print(('ok ' if ok else 'not ok ')+name, flush=True)
def trace(data):
    with (box/'calls.jsonl').open('a') as f: f.write(json.dumps(data)+'\n')
def run(args, value=None):
    p = subprocess.run([cli,*args],cwd=work,env=env,input=json.dumps(value) if value is not None else '',text=True,capture_output=True,timeout=120)
    trace(dict(cli=args,input=value,code=p.returncode,stdout=p.stdout,stderr=p.stderr))
    return p
def obj(p): return json.loads(p.stdout.splitlines()[-1])
class MCP:
    def __init__(self, compact=False):
        self.p=subprocess.Popen([cli,'mcp'],cwd=work,env=dict(env,CORD_PLG_MCP_DETAIL='compact' if compact else 'full'),stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=(box/'mcp.stderr').open('a'),text=True,bufsize=1)
        self.i=1
        request=dict(jsonrpc='2.0',id=1,method='initialize',params=dict(protocolVersion='2024-11-05',capabilities={},clientInfo=dict(name='local-verification-fixture',version='1')))
        self.p.stdin.write(json.dumps(request)+'\n');self.p.stdin.flush()
        assert select.select([self.p.stdout],[],[],120)[0], 'initialize timeout'
        response=json.loads(self.p.stdout.readline());assert 'result' in response,response
        trace(dict(request=request,reply=response))
        self.p.stdin.write(json.dumps(dict(jsonrpc='2.0',method='notifications/initialized'))+'\n');self.p.stdin.flush()
    def send(self,name,**args):
        self.i+=1
        request=dict(jsonrpc='2.0',id=self.i,method='tools/call',params=dict(name=name,arguments={"workspace":str(work),**args}))
        self.p.stdin.write(json.dumps(request)+'\n');self.p.stdin.flush()
        trace(dict(sent=request))
        return request
    def call(self,name,**args):
        request=self.send(name,**args)
        if not select.select([self.p.stdout],[],[],120)[0]: raise RuntimeError('MCP transport wait exceeded')
        reply=json.loads(self.p.stdout.readline())['result'];trace(dict(request=request,reply=reply))
        return reply.get('structuredContent',reply)
    def close(self): self.p.stdin.close(); self.p.wait(timeout=15)
def poll(m,next_call):
    until=time.monotonic()+90
    while time.monotonic()<until:
        value=m.call('verify',**next_call)
        if value.get('continuation',{}).get('execution_complete'): return value
        if value.get('continuation',{}).get('status')=='unavailable': raise AssertionError(value)
        time.sleep(.1)
    raise AssertionError(('no terminal result',value))
def command(tag):
    script=box/(tag+'.py'); gate=box/(tag+'.release'); entered=box/(tag+'.entered'); runs=box/(tag+'.runs')
    script.write_text('import pathlib,time\n'
        +f'p=pathlib.Path({str(runs)!r})\nwith p.open("a") as f: f.write("run\\n")\n'
        +f'pathlib.Path({str(entered)!r}).touch()\n'
        +f'while not pathlib.Path({str(gate)!r}).exists(): time.sleep(.02)\n'
        +'print("actual native result")\n')
    return shlex.join([sys.executable,str(script)]),gate,entered,runs
def entered(path):
    until=time.monotonic()+40
    while not path.exists() and time.monotonic()<until: time.sleep(.05)
    assert path.exists(),path
for args in (['init','-q'],['config','user.email','fixture@example.invalid'],['config','user.name','fixture']):
    subprocess.run(['git',*args],cwd=work,check=True)
(work/'f').write_text('base\n');subprocess.run(['git','add','.'],cwd=work,check=True);subprocess.run(['git','commit','-qm','base'],cwd=work,check=True)
assert obj(run(['--json','memory','save'],dict(objective='continuation fixture',stage='initial',next='continue',constraints=[],unresolved=[],evidenceRefs=[])))['result']=='pass'
m=MCP(); started=m.call('memory_start');task=started['task_context']['work_id']
missing=m.call('verify',command='printf should-not-run',operation='submit')
check('submit_requires_stable_request_identity','stable request_id' in json.dumps(missing))
cmd,gate,ready,runs=command('reconnect')
args=dict(command=cmd,request_id='stable',operation='submit',timeout_s=300)
a=m.call('verify',**args);next_call=a['continuation']['next_call'];sid=a['continuation']['execution_id']
check('submit_returns_before_command_completes',not gate.exists() and a['continuation']['execution_complete'] is False and a['result']!='pass')
entered(ready)
q=m.call('verify',**next_call)
check('same_connection_queries_while_command_waits',not gate.exists() and q['continuation']['execution_complete'] is False)
progress=m.call('memory_save',stage_note='Progress saved while verification waits')
check('same_connection_save_is_not_queued_behind_execution',progress.get('result')=='pass' and not gate.exists())
b=m.call('verify',**args)
check('same_request_replays_one_execution',b['continuation']['execution_id']==sid and runs.read_text()=='run\n')
bad=m.call('verify',**dict(args,command='printf different'))
check('changed_request_id_conflicts','verification_request_conflict' in json.dumps(bad))
peer=MCP();peer.call('memory_start')
b=peer.call('verify',**args)
check('second_connection_replays_same_request',b['continuation']['execution_id']==sid and runs.read_text()=='run\n')
peer.close()
m.close();m=MCP(compact=True)
q=m.call('verify',**next_call)
check('new_connection_compact_retains_query_handle',q['continuation']['next_call']==next_call and not gate.exists())
wrong=m.call('verify',**dict(next_call,work_id='work-foreign'))
check('foreign_task_cannot_query','verification_task_scope_mismatch' in json.dumps(wrong))
other=box/'other';other.mkdir()
wrong=m.call('verify',**dict(next_call,workspace=str(other)))
check('foreign_workspace_cannot_query','verification_workspace_scope_mismatch' in json.dumps(wrong))
gate.touch();done=poll(m,next_call)
check('reconnect_reads_original_native_result',done['exit_code']==0 and done['recording']['execution_id']==sid and done['output_tail']=='actual native result\n')
check('terminal_receipt_keeps_output_digest',done.get('facts_sha256') is not None)
run(['start','--hook'],dict(session_id='bound-reader',cwd=str(work),hook_event_name='SessionStart'))
run(['hook','user-prompt'],dict(session_id='bound-reader',cwd=str(work),hook_event_name='UserPromptSubmit',prompt='Observe the verification result.'))
run(['hook','post-tool'],dict(session_id='bound-reader',cwd=str(work),tool_name='mcp__cord-memory__verify',tool_use_id='completed-query',tool_input=next_call,tool_response=done))
observed=[json.loads(l) for l in (prefix/'sessions/bound-reader/events.jsonl').read_text().splitlines()]
check('query_locator_preserves_default_hook_binding',any(e.get('reference_status')=='resolved' and e.get('task_id')==task and not e.get('work_id') and not e.get('attribution_error') for e in observed))

check('pending_queries_are_not_execution_evidence','recording' not in a and 'exit_code' not in a)
# Repeated query/cancel and even a repeated worker invocation never execute again.
before=(prefix/'sessions'/sid/'events.jsonl').read_bytes()
m.call('verify',**next_call);m.call('verify',**dict(next_call,operation='cancel'))
subprocess.run([native,'--prefix',str(prefix),'verification-worker','--session',sid],cwd=work,env=env,check=True,timeout=30)
check('completed_queries_and_worker_replay_do_not_append',(prefix/'sessions'/sid/'events.jsonl').read_bytes()==before and runs.read_text()=='run\n')
rows=[json.loads(l) for l in before.splitlines()]
check('one_native_terminal_observation',sum(e.get('cord_verification',{}).get('role')=='execution' for e in rows)==1)
# Two live connections submit the same identity concurrently.
x=MCP();y=MCP();x.call('memory_start');y.call('memory_start')
co_cmd,co_gate,co_ready,co_runs=command('concurrent')
barrier=threading.Barrier(2)
def concurrent_submit(client):
    barrier.wait()
    return client.call('verify',command=co_cmd,operation='submit',request_id='concurrent',timeout_s=300)
with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
    replies=list(pool.map(concurrent_submit,(x,y)))
entered(co_ready)
# The judgment is unchanged: both replies carry a continuation for the same
# execution, and the command ran once. When it does not hold, what the two
# connections were told is printed: a reply without a continuation used to
# end the suite in a KeyError that kept neither reply.
held=[r for r in replies if isinstance(r.get('continuation'),dict)]
same=len(held)==2 and bool(held[0]['continuation'].get('execution_id')) and held[0]['continuation'].get('execution_id')==held[1]['continuation'].get('execution_id') and co_runs.read_text()=='run\n'
if not same:
    for index,reply in enumerate(replies):
        print('# concurrent reply %d: %s'%(index,json.dumps(reply,ensure_ascii=False,sort_keys=True)[:4000]),flush=True)
    print('# concurrent runs: %r'%(co_runs.read_text() if co_runs.exists() else None),flush=True)
check('concurrent_same_request_has_one_execution',same)
co_gate.touch()
if held: poll(x,held[0]['continuation']['next_call'])
x.close();y.close()
# Lose the submit reply entirely, then reconnect and replay the same request.
m.call('memory_start')
marker=box/'must-not-execute'
bad=m.call('verify',command='touch '+shlex.quote(str(marker)),operation='submit',request_id='bad-basis',expected_basis={})
check('submit_preserves_basis_admission','expected_basis differs' in json.dumps(bad) and not marker.exists())
lost_cmd,lost_gate,lost_ready,lost_runs=command('lost-response')
lost_args=dict(command=lost_cmd,operation='submit',request_id='lost-response',timeout_s=300)
m.send('verify',**lost_args);entered(lost_ready);m.close()
m=MCP();m.call('memory_start');lost=m.call('verify',**lost_args)
lost_gate.touch();lost_done=poll(m,lost['continuation']['next_call'])
check('lost_submit_response_replays_without_second_execution',lost_done['exit_code']==0 and lost_runs.read_text()=='run\n')
failure=m.call('verify',command='exit 7',request_id='failure',operation='submit',timeout_s=30)
failure=poll(m,failure['continuation']['next_call'])
check('native_failure_is_a_result_not_a_transport_failure',failure['result']=='fail' and failure['exit_code']==7 and failure['recording']['status']=='recorded')
m.close();m=MCP();m.call('memory_start')
cmd,gate,ready,runs=command('cancel')
a=m.call('verify',command=cmd,request_id='cancel',operation='submit',timeout_s=300);entered(ready)
c=a['continuation']['next_call'];m.call('verify',**dict(c,operation='cancel'));m.call('verify',**dict(c,operation='cancel'))
done=poll(m,c)
check('explicit_cancel_is_native_not_transport_cancel',done['cancelled'] and done['signal']==15 and done['exit_code']==143 and not gate.exists())
rows=[json.loads(l) for l in (prefix/'sessions'/c['execution_id']/'events.jsonl').read_text().splitlines()]
check('cancellation_is_idempotent',sum(e.get('action')=='cancel' for e in rows)==1 and runs.read_text()=='run\n')
# A default generation change after launch must not reattribute its terminal result.
cmd,gate,ready,runs=command('generation')
a=m.call('verify',command=cmd,request_id='generation',operation='submit',timeout_s=300);entered(ready);c=a['continuation']['next_call']
fresh=obj(run(['--json','start','--fresh']))
replacement=obj(run(['--json','memory','save'],dict(objective='replacement task',stage='new task',next='continue',constraints=[],unresolved=[],evidenceRefs=[])))
check('fresh_default_created',fresh.get('result')=='ready' and replacement.get('result')=='pass')
gate.touch();done=poll(m,c)
check('old_result_keeps_launch_task_after_fresh',done['recording']['work_id']==task)
m.close();m=MCP();new=m.call('memory_start')
check('replacement_has_different_canonical_task',new['task_context']['work_id']!=task)
wrong=m.call('verify',**c)
check('new_task_connection_cannot_consume_old_result','verification_task_scope_mismatch' in json.dumps(wrong))
m.close();m=MCP();q=m.call('verify',**c)
check('unbound_reconnect_can_explicitly_retrieve_old_task',q['recording']['work_id']==task)
# The same native facts remain usable by the existing hook resolver.
r=run(['hook','post-tool'],dict(session_id='receipt-consumer',cwd=str(work),tool_name='mcp__cord-memory__verify',tool_use_id='query',tool_input=c,tool_response=q))
observed=[json.loads(l) for l in (prefix/'sessions/receipt-consumer/events.jsonl').read_text().splitlines()]
check('query_receipt_keeps_resolvable_native_origin',r.returncode==0 and any(e.get('reference_status')=='resolved' for e in observed))
# Subdirectory execution retains the world-owned native source and its cwd.
m.call('memory_start')
sub=work/'sub';sub.mkdir()
a=m.call('verify',workspace=str(sub),command='printf subdirectory',request_id='subdirectory',operation='submit',timeout_s=30)
done=poll(m,a['continuation']['next_call'])
check('subdirectory_result_keeps_resolvable_world',done['exit_code']==0 and done['output_tail']=='subdirectory')
m.close()
# Ordinary synchronous and stateless callers keep their existing meaning.
raw=subprocess.run([native,'--prefix',str(prefix),'--mode','json','verify'],cwd=work,env=env,input=json.dumps(dict(command='printf wait',timeout_s=10,fresh=True)),text=True,capture_output=True,timeout=60)
trace(dict(native_wait=True,code=raw.returncode,stdout=raw.stdout,stderr=raw.stderr))
wait=json.loads(raw.stdout)
check('wait_compatibility',wait['exit_code']==0 and 'continuation' not in wait)
raw=subprocess.run([native,'--stateless','--mode','json','verify'],cwd=work,env=env,input=json.dumps(dict(command='printf stateless',fresh=True)),text=True,capture_output=True,timeout=30)
check('stateless_compatibility',raw.returncode==0 and json.loads(raw.stdout)['recording']['status']=='not_applicable')
# Strict source failure, not a manufactured completion or another command.
m=MCP()
events=prefix/'sessions'/sid/'events.jsonl'
rows=[json.loads(line) for line in before.splitlines()]
submit=next(row for row in rows if row.get('action')=='submit')
submit['payload']['request']['command']='changed command'
events.write_text(''.join(json.dumps(row)+'\n' for row in rows))
bad=m.call('verify',**next_call)
check('changed_control_body_with_old_digest_is_rejected','verification_control_digest_mismatch' in json.dumps(bad) and 'continuation' not in bad)
events.write_bytes(before+b'{broken\n')
bad=m.call('verify',**next_call)
check('corrupt_source_never_reports_completion','continuation' not in bad and bad.get('result')=='failed' and 'json_invalid' in bad.get('reason',''))
m.close()
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}',flush=True)
sys.exit(0 if all(checks) else 1)
