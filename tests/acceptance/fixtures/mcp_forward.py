"""D2 forwarding layer: a connection outlives the installation under it."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
work.mkdir()
cli = str(prefix / 'bin/cord-plg')
native = prefix / 'bin/cord-plg-native'
manifest = prefix / 'manifest.json'
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name +
          ((' -- ' + str(detail)[:900]) if not ok else ''), flush=True)


def digest(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def replace(path, data):
    tmp = str(path) + '.new'
    with open(tmp, 'wb') as f:
        f.write(data)
    os.chmod(tmp, 0o755)
    os.replace(tmp, path)


def set_manifest(**fields):
    m = json.loads(manifest.read_text())
    m.update(fields)
    manifest.write_text(json.dumps(m))


original = dict(native=native.read_bytes(), sidecar=(prefix / 'bin/cord-plg-native.sha256').read_bytes(),
                manifest=manifest.read_bytes())
original_digest = digest(native)


def upgrade(generation=1):
    """A real upgrade for the bootstrap: new file (a wrapper exec'ing the
    original bytes), new sidecar, new manifest digest."""
    real = str(native) + '.real'
    if not os.path.exists(real):
        shutil.copy2(native, real)
    # The new generation logs every time it answers: the proof that the
    # upgraded file, not the old process, serves the next call.
    replace(native, ('#!/bin/sh\n# generation %s\necho answered >> "%s"\nexec "%s" "$@"\n' % (generation, box / 'new-generation.log', real)).encode())
    d = digest(native)
    (prefix / 'bin/cord-plg-native.sha256').write_text(d + '\n')
    set_manifest(native_hotpath_sha256=d, install_id='forward-upgraded-' + str(generation))
    return d


def rollback():
    replace(native, original['native'])
    (prefix / 'bin/cord-plg-native.sha256').write_bytes(original['sidecar'])
    manifest.write_bytes(original['manifest'])


class Conn:
    def __init__(self, extra_env=None, client=None, cwd=None):
        e = dict(os.environ)
        e.update(extra_env or {})
        self.p = subprocess.Popen([cli, 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True, cwd=cwd or work, env=e)
        self.i = 0
        self.init = self.rpc('initialize', dict(protocolVersion='2025-06-18', capabilities={},
                                                clientInfo=client or dict(name='acceptance', version='0')))
        self.p.stdin.write(json.dumps(dict(jsonrpc='2.0', method='notifications/initialized')) + '\n')
        self.p.stdin.flush()

    def rpc(self, method, params):
        self.i += 1
        try:
            self.p.stdin.write(json.dumps(dict(jsonrpc='2.0', id=self.i, method=method, params=params)) + '\n')
            self.p.stdin.flush()
        except BrokenPipeError:
            return dict(dead=True)
        line = self.p.stdout.readline()
        return json.loads(line) if line else dict(dead=True)

    def call(self, name, args):
        return self.rpc('tools/call', dict(name=name, arguments=args)).get('result', {})

    def close(self):
        try:
            self.p.stdin.close()
        except BrokenPipeError:
            pass
        self.p.wait(timeout=120)
        return self.p.returncode, self.p.stderr.read()


def sc(result):
    return result.get('structuredContent', {}) if isinstance(result, dict) else {}


def answered():
    log = box / 'new-generation.log'
    return log.read_text().count('answered') if log.exists() else 0


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = subprocess.run([cli, '--json', 'memory', 'save'], cwd=work, text=True, capture_output=True,
                       input=json.dumps(dict(objective='forwarding', stage='initial', constraints=[],
                                             unresolved=[], evidenceRefs=[], next='read')))
assert saved.returncode == 0, saved.stdout + saved.stderr

# 1. The forwarder answers the protocol and forwards the first screen.
a = Conn()
check('forward_initialize', a.init.get('result', {}).get('protocolVersion') == '2025-06-18'
      and a.init['result'].get('serverInfo', {}).get('name') == 'cord-memory', a.init)
tools = a.rpc('tools/list', {}).get('result', {}).get('tools', [])
check('forward_tools_list', sorted(t.get('name') for t in tools) == ['memory_save', 'memory_start', 'verify'], tools)
start = a.call('memory_start', dict(workspace=str(work)))
s = sc(start)
work_id = s.get('task_context', {}).get('work_id')
check('forward_start_binds', not start.get('isError') and isinstance(work_id, str), (s.get('reason_class'), s.get('reason')))
check('forwarded_result_is_the_natives_byte_for_byte', '_meta' not in start and 'forwarded' not in s
      and json.loads(start['content'][0]['text']) == s if start.get('content', [{}])[0].get('text', '').startswith('{') else True, start.keys())
first = a.call('memory_save', dict(stage_note='before upgrade', report=True))
sha_before = sc(first).get('user_report', {}).get('text_sha256')
conn_before = sc(first).get('user_report', {}).get('connection_id')
check('forward_save_provides_report', not first.get('isError') and isinstance(sha_before, str), sc(first).get('reason_class'))

# 2. C06: the installation changes under the connection; the next call runs the new generation.
new_digest = upgrade()
served = answered()
after = a.call('memory_save', dict(stage_note='after upgrade', report=True))
s = sc(after)
check('c06_upgrade_keeps_the_connection', not after.get('isError') and s.get('task_context', {}).get('work_id') == work_id,
      (s.get('reason_class'), s.get('reason'), s.get('installation')))
check('c06_next_call_runs_the_new_generation', answered() > served, (answered(), served))
report = s.get('user_report', {})
check('g4_report_scope_continues_across_upgrade',
      report.get('connection_id') == conn_before and report.get('scope', {}).get('previous', {}).get('report_sha256') == sha_before,
      (report.get('connection_id'), conn_before, report.get('scope', {}).get('previous')))
# The saves changed the first screen, so the new generation sends it in full
# once; the repeat is then unchanged because the delivered cache crossed.
a.call('memory_start', dict(workspace=str(work)))
again = a.call('memory_start', dict(workspace=str(work)))
check('g4_delivered_screen_survives_upgrade', sc(again).get('agent_view', {}).get('reason_class') == 'unchanged_since_last_delivery'
      and sc(again).get('view_unchanged') is not None,
      sc(again).get('agent_view', {}).get('reason_class'))

# 3. G4: another connection on the same task gets its own full first screen.
b = Conn()
other = b.call('memory_start', dict(workspace=str(work)))
check('g4_independent_connections_do_not_consume_each_other',
      not other.get('isError') and isinstance(sc(other).get('agent_view', {}).get('text'), str), sc(other).get('agent_view'))
other_report = sc(b.call('memory_save', dict(stage_note='other connection', report=True))).get('user_report', {})
second_digest = upgrade(2)
second_report = sc(a.call('memory_save', dict(stage_note='second upgrade', report=True))).get('user_report', {})
check('g4_two_upgrades_keep_report_scope', second_digest != new_digest
      and second_report.get('connection_id') == conn_before
      and second_report.get('scope', {}).get('previous', {}).get('report_sha256') == report.get('text_sha256'), second_report)
b_report = sc(b.call('memory_save', dict(stage_note='other after second upgrade', report=True))).get('user_report', {})
check('g4_two_upgrades_keep_connections_independent', b_report.get('connection_id') != conn_before
      and b_report.get('scope', {}).get('previous', {}).get('report_sha256') == other_report.get('text_sha256'), b_report)
b.close()

# 4. C06b: the default task is replaced; the carried binding is refused, never replaced.
fresh = subprocess.run([cli, '--json', 'start', '--fresh'], cwd=work, text=True, capture_output=True)
assert fresh.returncode == 0, fresh.stdout + fresh.stderr
replaced = subprocess.run([cli, '--json', 'memory', 'save'], cwd=work, text=True, capture_output=True,
                          input=json.dumps(dict(objective='replacement', stage='new', constraints=[],
                                                unresolved=[], evidenceRefs=[], next='new')))
assert replaced.returncode == 0, replaced.stdout + replaced.stderr
stale = a.call('memory_save', dict(stage_note='must not land on the replacement'))
check('c06b_replaced_default_refuses_the_old_binding', stale.get('isError') is True
      and sc(stale).get('reason_class') == 'task_context_binding_invalid' and sc(stale).get('executed') is False, sc(stale))
retry = a.call('memory_start', dict(workspace=str(work), work_id=work_id, full=True))
check('c06b_failed_recovery_keeps_the_marker', retry.get('isError') is True
      and sc(retry).get('reason_class') == 'task_context_binding_invalid' and sc(retry).get('binding') == 'invalid', sc(retry))
a.close()
rollback()

# 5. C07b: bootstrap stops a broken install, but raw diagnostics do not prove admission to the forwarder.
c = Conn()
c.call('memory_start', dict(workspace=str(work)))
checkpoints = prefix / 'workspace-checkpoints'
before_files = sorted(p.name for p in checkpoints.iterdir())
set_manifest(native_hotpath_sha256='0' * 64)
blocked = c.call('memory_save', dict(stage_note='must not land'))
check('c07b_unverifiable_bootstrap_result_is_unconfirmed', blocked.get('isError') is True
      and sc(blocked).get('reason_class') == 'call_result_unconfirmed' and sc(blocked).get('connection') == 'open'
      and sorted(p.name for p in checkpoints.iterdir()) == before_files, sc(blocked))
manifest.write_bytes(original['manifest'])
repaired = c.call('memory_save', dict(stage_note='after repair'))
check('c07b_next_call_recovers_without_reconnect', not repaired.get('isError'), sc(repaired).get('reason_class'))
c.close()

# 6. C07: the contract changes (the instructions text depends on the host's
#    registered message-display hook); the exact pair closes, others stay open.
settings = prefix / 'home' / '.claude' / 'settings.json'
settings.parent.mkdir(parents=True, exist_ok=True)
if settings.exists():
    settings.unlink()
host = dict(CORD_PLG_HOST='claude-code')
d = Conn(extra_env=host, client=dict(name='claude-code', version='2.1.309'))
work_id_d = sc(d.call('memory_start', dict(workspace=str(work)))).get('task_context', {}).get('work_id')
settings.write_text(json.dumps(dict(hooks=dict(MessageDisplay=[dict(hooks=[dict(command='cord-plg hook message-display')])]))))
changed = d.call('memory_save', dict(stage_note='must not land'))
s = sc(changed)
check('c07_contract_change_is_fallback_b', changed.get('isError') is True and s.get('reason_class') == 'installation_upgraded'
      and s.get('contract', {}).get('mismatch') == 'instructions_sha256', s)
# B for a bound connection: it stays open to keep the task identity, names
# the exact memory_start, and only that acknowledgement closes it.
recovery = s.get('recovery', {}).get('next_call', {})
check('c07_bound_connection_names_its_recovery', s.get('connection') == 'open' and s.get('next') == 'memory_start'
      and recovery.get('name') == 'memory_start' and recovery.get('arguments', {}).get('work_id') == work_id_d, s)
ack = d.call('memory_start', recovery.get('arguments', {}))
check('c07_exact_pair_closes', sc(ack).get('reason_class') == 'installation_upgraded' and sc(ack).get('connection') == 'closing'
      and d.rpc('ping', {}).get('dead') is True and d.close()[0] == 0, sc(ack))
settings.unlink()
e = Conn(extra_env=host, client=dict(name='codex', version='0.1'))
e.call('memory_start', dict(workspace=str(work)))
settings.write_text(json.dumps(dict(hooks=dict(MessageDisplay=[dict(hooks=[dict(command='cord-plg hook message-display')])]))))
changed = e.call('memory_save', dict(stage_note='must not land'))
s = sc(changed)
check('c07_unknown_client_stays_open', s.get('reason_class') == 'installation_upgraded' and s.get('connection') == 'open'
      and s.get('next') == 'reconnect_mcp' and e.rpc('ping', {}).get('result') == {}, s)
e.close()
settings.unlink()

# 7. C15 and lost replies: a wrapper standing in for the native (test prefix only).
flags = box / 'flags'
flags.mkdir()
wrapper = box / 'native-wrapper.sh'
# The garbage reply reads the request first: a wrapper that exits without
# reading it can make the forwarder's write fail before it sees the reply.
wrapper.write_text('#!/bin/sh\nF="%s"\necho 1 >> "$F/calls"\n[ -e "$F/sleep" ] && sleep 12\n'
                   '[ -e "$F/garbage" ] && { cat > /dev/null; echo garbage; exit 0; }\n'
                   '[ -e "$F/discard" ] && exec "%s" "$@" > /dev/null\nexec "%s" "$@"\n' % (flags, native, native))
wrapper.chmod(0o755)


def calls():
    return (flags / 'calls').read_text().count('1') if (flags / 'calls').exists() else 0


# The shortened deadline must still leave a real call room under load; only
# the wrapper's deliberate 12 s sleep exceeds it.
wrapped = dict(CORD_PLG_MCP_NATIVE=str(wrapper), CORD_PLG_MCP_TRANSPORT_TIMEOUT_S='6')
f = Conn(extra_env=wrapped)
bound = f.call('memory_start', dict(workspace=str(work)))
check('wrapped_connection_binds', not bound.get('isError'), sc(bound).get('reason_class'))
(flags / 'sleep').touch()
n = calls()
timed = f.call('memory_save', dict(stage_note='must not be confirmed'))
check('c15_timeout_is_unconfirmed_and_not_resent', timed.get('isError') is True
      and sc(timed).get('reason_class') == 'call_result_unconfirmed' and sc(timed).get('reason') == 'transport_timeout'
      and calls() == n + 1, (sc(timed), calls() - n))
(flags / 'sleep').unlink()
(flags / 'garbage').touch()
n = calls()
lost = f.call('memory_save', dict(stage_note='must not be confirmed'))
check('lost_reply_is_unconfirmed_and_not_resent', sc(lost).get('reason_class') == 'call_result_unconfirmed'
      and sc(lost).get('reason') == 'reply_not_json' and calls() == n + 1, (sc(lost), calls() - n))
(flags / 'garbage').unlink()
still = f.call('memory_save', dict(stage_note='state unchanged after unconfirmed calls'))
check('state_is_unchanged_after_unconfirmed_calls', not still.get('isError')
      and sc(still).get('task_context', {}).get('work_id') == sc(bound).get('task_context', {}).get('work_id'), sc(still))
(flags / 'discard').touch()
published = f.call('memory_start', dict(workspace=str(work), new_task=True))
(flags / 'discard').unlink()
check('lost_reply_after_publish_marks_binding_unknown', sc(published).get('reason_class') == 'call_result_unconfirmed'
      and sc(published).get('binding') == 'unknown_after_publish', sc(published))
paused = f.call('memory_save', dict(stage_note='must not land'))
check('unknown_binding_pauses_side_effects', paused.get('isError') is True
      and sc(paused).get('reason_class') == 'task_context_binding_invalid' and sc(paused).get('binding') == 'unknown_after_publish', sc(paused))
f.close()

# 8. The one-process server is still there for diagnosis: an upgrade under it is B.
g = Conn(extra_env=dict(CORD_PLG_MCP_MODE='inprocess'))
g.call('memory_start', dict(workspace=str(work)))
upgrade()
old = g.call('memory_save', dict(stage_note='must not land'))
check('inprocess_mode_keeps_fallback_b', old.get('isError') is True and sc(old).get('reason_class') == 'installation_upgraded'
      and sc(old).get('forwarded') is None, sc(old))
g.close()
rollback()

# 9. Reproduce lifecycle, reply proof and timing failures using one wrapper.
probe_flag = box / 'probe-mode'
probe_marker = box / 'probe-effect'
probe_pid = box / 'probe-pid'
probe_wrapper = box / 'probe-native.py'
probe_wrapper.write_text("#!/usr/bin/env python3\n" + "import json,sys,subprocess,os,time\n"
    + "from pathlib import Path\n"
    + f"flag=Path({str(probe_flag)!r}); marker=Path({str(probe_marker)!r}); pidfile=Path({str(probe_pid)!r})\n"
    + f"native={str(native)!r}\n" + r"""
mode=flag.read_text() if flag.exists() else ''
if mode in ('stdout-held', 'stderr-held'):
    p=subprocess.Popen(['sleep','60'], stdout=None if mode=='stdout-held' else subprocess.DEVNULL,
                       stderr=None if mode=='stderr-held' else subprocess.DEVNULL, stdin=subprocess.DEVNULL)
    pidfile.write_text(str(p.pid)); sys.exit(0)
if mode=='stdin-blocked': time.sleep(60); sys.exit(0)
if mode=='bootstrap-shaped':
    marker.write_text('executed')
    print(json.dumps(dict(result='failed',command='mcp',human_action_required=True,reason='fixture')))
    sys.exit(1)
if mode=='garbage': print('garbage'); sys.exit(0)
if mode=='overflow':
    while True: os.write(1,b'x'*65536)
if mode:
    raw=sys.stdin.buffer.read()
    r=subprocess.run([native,*sys.argv[1:]],input=raw,capture_output=True)
    reply=json.loads(r.stdout)
    if mode=='missing-result': reply.pop('result',None)
    if mode=='both': reply['error']={'code':-32603,'message':'fixture'}
    if mode=='prefix': print('unrelated stdout')
    print(json.dumps(reply)); sys.exit(1 if mode=='nonzero' else 0)
os.execv(native,[native,*sys.argv[1:]])
""")
probe_wrapper.chmod(0o755)
h = Conn(extra_env=dict(CORD_PLG_MCP_NATIVE=str(probe_wrapper), CORD_PLG_MCP_TRANSPORT_TIMEOUT_S='6'))
for mode, check_name in (
    ('stdout-held', 'transport_stdout_held'), ('stderr-held', 'transport_stderr_held'),
    ('stdin-blocked', 'transport_stdin_blocked'), ('overflow', 'transport_overflow'),
    ('bootstrap-shaped', 'transport_bootstrap_shaped'), ('missing-result', 'transport_missing_result'),
    ('both', 'transport_both'), ('prefix', 'transport_prefix'), ('nonzero', 'transport_nonzero')):
    probe_flag.write_text(mode)
    began=time.monotonic()
    value=h.call('memory_start', dict(workspace=str(work), padding='x'*500000 if mode=='stdin-blocked' else ''))
    elapsed=time.monotonic()-began
    check(check_name, value.get('isError') is True
          and sc(value).get('reason_class') == 'call_result_unconfirmed'
          and elapsed < 18 and sc(value).get('executed') is not False, (elapsed,sc(value)))
    if mode=='bootstrap-shaped':
        check('bootstrap_shaped_failure_did_execute', probe_marker.read_text()=='executed',sc(value))
    probe_flag.unlink()
h.close()
# Previous successful requests and idle time must not leak into a failed trace.
h=Conn(extra_env=dict(CORD_PLG_MCP_NATIVE=str(probe_wrapper), CORD_PLG_TIMING='1'))
h.rpc('resources/list',{})
time.sleep(.2)
probe_flag.write_text('garbage')
h.call('memory_save',dict(stage_note='not executed by wrapper'))
_, diagnostics=h.close()
probe_flag.unlink()
traces=[json.loads(line) for line in diagnostics.splitlines() if line.startswith('{"schema":"cord-plg-timing/')]
failed=[t for t in traces if t.get('context')=='mcp memory_save']
check('failure_trace_contains_only_this_request', len(failed)==1
      and sum(x['name']=='mcp.forward_call' for x in failed[0]['spans'])==1
      and sum(x['name']=='mcp.tools_call' for x in failed[0]['spans'])==1,failed)

# 10. A marked binding can control only executions owned by its retained task.
def completed(c,args):
    until=time.monotonic()+60
    while time.monotonic()<until:
        result=c.call('verify',args)
        if result.get('isError') or sc(result).get('continuation',{}).get('execution_complete'): return result
        time.sleep(.05)
    raise AssertionError('verification fixture did not finish')

h=Conn()
old_id=sc(h.call('memory_start',dict(workspace=str(work))))['task_context']['work_id']
old=sc(h.call('verify',dict(operation='submit',request_id='retained',command='true',timeout_s=30)))['continuation']['next_call']
assert sc(completed(h,old))['continuation']['execution_complete']
subprocess.run([cli,'--json','start','--fresh'],cwd=work,check=True,capture_output=True)
subprocess.run([cli,'--json','memory','save'],cwd=work,check=True,capture_output=True,text=True,
    input=json.dumps(dict(objective='foreign execution task',stage='new',constraints=[],unresolved=[],evidenceRefs=[],next='read')))
i=Conn()
new_id=sc(i.call('memory_start',dict(workspace=str(work))))['task_context']['work_id']
assert new_id!=old_id
foreign=sc(i.call('verify',dict(operation='submit',request_id='foreign',command='true',timeout_s=30)))['continuation']['next_call']
assert sc(completed(i,foreign))['continuation']['execution_complete']
h.call('verify',foreign) # First import marks the stale binding.
for operation, check_name in (('query','marked_binding_refuses_foreign_query'),('cancel','marked_binding_refuses_foreign_cancel')):
    denied=h.call('verify',dict(foreign,operation=operation))
    check(check_name,denied.get('isError') is True
          and sc(denied).get('reason_class')=='task_context_binding_invalid',denied)
foreign_after=sc(i.call('verify',foreign))['continuation']
check('foreign_cancel_did_not_change_intent',foreign_after.get('cancel_requested') is False,foreign_after)
check('marked_binding_can_query_own_result',sc(h.call('verify',old)).get('continuation',{}).get('execution_complete') is True)
new_submit=h.call('verify',dict(operation='submit',request_id='blocked-new',command='true',timeout_s=30))
check('marked_binding_cannot_submit',new_submit.get('isError') is True)
h.close(); i.close()

# Approved evaluator repair: only exact transport argv is split out.
import importlib.util
spec=importlib.util.spec_from_file_location('mcp_start_eval',Path(__file__).resolve().parents[2]/'eval/rust_mcp_start.py')
eval_module=importlib.util.module_from_spec(spec); spec.loader.exec_module(eval_module)
transport=['--prefix','/fixture','--mode','json','--cli','/fixture/bin/cord-plg','mcp-call']
line=lambda args: '\t'.join(args)+'\t'
count=eval_module.call_counts([line(transport),line(transport[:-1]+['start'])])
check('trace_splits_transport_without_hiding_total',count==dict(raw_cli_count=2,transport_count=1,cli_count=1),count)
for argv in (transport[:-1]+['mcp-call-extra'],transport+['extra'],
             ['mcp-call'],transport[:3]+['text']+transport[4:],
             ['--other',*transport[1:]],transport[:-1]+['--field=mcp-call']):
    count=eval_module.call_counts([line(argv)])
    check('trace_similar_arguments_remain_business',count==dict(raw_cli_count=1,transport_count=0,cli_count=1),argv)

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
