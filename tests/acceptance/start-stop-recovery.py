"""Receipt identity must not become a storage selector; refused starts recover."""
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import time

box = Path(sys.argv[1])
prefix = box / 'prefix'
work = box / 'work'
work.mkdir()
cli = str(prefix / 'bin/cord-plg')
native = str(prefix / 'bin/cord-plg-native')
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(prefix / 'home'), CORD_PLG_PREFIX=str(prefix), CORD_PLG_HOST='claude-code', CORD_PLG_HOST_BINDING='a' * 64, CORD_PLG_VERIFY_TIERS='0')
checks = []

def check(name, ok):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name, flush=True)

def run(args, payload=None, extra=None):
    return subprocess.run([cli, *args], cwd=work, env=dict(env, **(extra or {})),
                          input=json.dumps(payload) if payload is not None else '',
                          text=True, capture_output=True, timeout=90)

def obj(p):
    return json.loads(p.stdout.splitlines()[-1])

def hook(sid, sub, **data):
    return run(['hook', sub], dict(session_id=sid, cwd=str(work), **data))

def events(sid):
    return [json.loads(l) for l in (prefix / 'sessions' / sid / 'events.jsonl').read_text().splitlines()]

def state(sid):
    return json.loads((prefix / 'hook-state' / (sid + '.json')).read_text())

def begin(sid):
    run(['start', '--hook'], dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart'))
    hook(sid, 'user-prompt', prompt='Continue the saved task.')
    return state(sid)['task_binding']['work_id']

class MCP:
    def __init__(self):
        self.p = subprocess.Popen([cli, 'mcp'], cwd=work, env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.id = 0
    def call(self, name, **args):
        self.id += 1
        req = dict(jsonrpc='2.0', id=self.id, method='tools/call', params=dict(name=name, arguments=dict(workspace=str(work), **args)))
        self.p.stdin.write(json.dumps(req) + '\n'); self.p.stdin.flush()
        if not select.select([self.p.stdout], [], [], 90)[0]:
            raise RuntimeError('MCP response deadline')
        reply = json.loads(self.p.stdout.readline())['result']
        assert not reply.get('isError'), reply
        return reply['structuredContent']
    def close(self):
        self.p.stdin.close(); self.p.wait(timeout=10)

for args in (['init', '-q'], ['config', 'user.email', 'fixture@example.invalid'], ['config', 'user.name', 'fixture']):
    subprocess.run(['git', *args], cwd=work, check=True)
(work / 'f').write_text('base\n')
subprocess.run(['git', 'add', '.'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)
seed = obj(run(['--json', 'memory', 'save'], dict(objective='Keep the task selected', stage='initial', next='continue', constraints=[], unresolved=[], evidenceRefs=[])))
assert seed['result'] == 'pass'
sid = 'host-default'
task = begin(sid)
mcp = MCP()
try:
    started = mcp.call('memory_start')
    hook(sid, 'post-tool', tool_name='mcp__cord-memory__memory_start', tool_use_id='start', tool_input={'workspace': str(work)}, tool_response=started)
    details = mcp.call('memory_start', details=dict(field='next', capsule_sha256=started['task']['capsule_sha256']))
    hook(sid, 'post-tool', tool_name='mcp__cord-memory__memory_start', tool_use_id='details', tool_input={'workspace': str(work)}, tool_response=details)
    receipt = mcp.call('verify', command="printf 'ok\\n'", timeout_s=10, fresh=True)
    hook(sid, 'post-tool', tool_name='mcp__cord-memory__verify', tool_use_id='verify', tool_input={'command': "printf 'ok\\n'"}, tool_response=receipt)
    saved = mcp.call('memory_save', stage_note='Explicit save before Stop')
    hook(sid, 'post-tool', tool_name='mcp__cord-memory__memory_save', tool_use_id='save', tool_input={'stage_note': 'Explicit save before Stop'}, tool_response=saved)
finally:
    mcp.close()
check('mcp_save_and_verify_belong_to_bound_default', saved['result'] == 'pass' and receipt['recording']['work_id'] == task)
check('host_receipt_does_not_double_count_execution', saved['evidence_basis']['recorded_runs'] == 1)
observation = next(e for e in events(sid) if e['kind'] == 'verification_observation')
check('resolved_receipt_keeps_task_identity_without_explicit_storage_selection', observation.get('task_id') == task and observation.get('work_id') is None and observation.get('reference_status') == 'resolved')
hook(sid, 'post-tool', tool_name='Bash', tool_use_id='read-after-save', tool_input={'command': 'printf read'}, tool_response={'stdout': 'read', 'exit_code': 0})
stop = hook(sid, 'stop', stop_hook_active=False)
check('verify_then_save_then_stop_preserves_default_auto_save', stop.returncode == 0 and 'task_selection_required' not in stop.stderr and state(sid).get('auto_saves', 0) >= 1)

# Same-world receipt from a DIFFERENT task must not be silently adopted.
foreign = obj(run(['--json', 'start', '--new-task']))['work_id']
peer = MCP()
try:
    peer.call('memory_start', work_id=foreign)
    wrong = peer.call('verify', command='printf foreign', timeout_s=10, fresh=True)
finally:
    peer.close()
sid2 = 'host-wrong-receipt'; begin(sid2)
hook(sid2, 'post-tool', tool_name='mcp__cord-memory__verify', tool_use_id='foreign', tool_input={'command': 'printf foreign'}, tool_response=wrong)
ev = next(e for e in events(sid2) if e['kind'] == 'verification_observation')
check('foreign_receipt_conflicts_with_bound_default', ev.get('attribution_error') == 'verification_work_conflict' and ev.get('attribution') == 'unassigned')
hook(sid2, 'post-tool', tool_name='Bash', tool_use_id='read-after-conflict', tool_input={'command': 'printf read'}, tool_response={'stdout': 'read', 'exit_code': 0})
stop = hook(sid2, 'stop', stop_hook_active=False)
check('conflicting_receipt_does_not_authorize_default_auto_save', state(sid2).get('auto_saves', 0) == 0 and 'task_selection_required' in stop.stderr)

# Explicit task selection still uses work_id, not the legacy default slot.
sid3 = 'host-explicit'
hook(sid3, 'user-prompt', work_id=foreign, prompt='Continue explicit task.')
hook(sid3, 'post-tool', work_id=foreign, tool_name='mcp__cord-memory__verify', tool_use_id='explicit', tool_input={'work_id': foreign, 'command': 'printf foreign'}, tool_response=wrong)
ev = next(e for e in events(sid3) if e['kind'] == 'verification_observation')
check('matching_explicit_receipt_keeps_explicit_selection', ev.get('work_id') == foreign and ev.get('attribution') != 'unassigned')

# No memory_start: unassigned receipt must not acquire the host's task by proximity.
unbound = MCP()
try:
    unknown = unbound.call('verify', command='printf unassigned', timeout_s=10, fresh=True)
finally:
    unbound.close()
sid4 = 'host-unassigned'; begin(sid4)
hook(sid4, 'post-tool', tool_name='mcp__cord-memory__verify', tool_use_id='unassigned', tool_input={'command': 'printf unassigned'}, tool_response=unknown)
ev = next(e for e in events(sid4) if e['kind'] == 'verification_observation')
check('unassigned_receipt_stays_unassigned', ev.get('attribution') == 'unassigned' and not ev.get('work_id'))

# Pause a real post-snapshot Git query, save through the normal entry, resume.
# This uses a process handshake, not sleep racing or a product test switch.
git = shutil.which('git')
shim = box / 'shim'; shim.mkdir()
(shim / 'git').write_text('#!' + sys.executable + '\n' + '''import os,sys,time
from pathlib import Path
import subprocess
args=sys.argv[1:]
if 'diff' in args and '--name-only' in args and '--no-renames' in args and args[-1]=='HEAD' and args[-2]!='-z':
    Path(os.environ['RACE_READY']).touch()
    end=time.monotonic()+90
    while not Path(os.environ['RACE_RELEASE']).exists():
        if time.monotonic()>end: sys.exit(90)
        time.sleep(.01)
os.execv(os.environ['REAL_GIT'], [os.environ['REAL_GIT'], *args])
''')
(shim / 'git').chmod(0o755)
subprocess.run(['git', 'commit', '--allow-empty', '-qm', 'advance basis'], cwd=work, check=True)
RACE_CHECKS = {'hook': 'hook_race_is_explicit_retryable_failure',
               'json': 'json_race_is_explicit_retryable_failure',
               'mcp': 'mcp_race_is_explicit_retryable_failure'}
for mode, race_check in RACE_CHECKS.items():
    ready, release = box / ('ready-' + mode), box / ('release-' + mode)
    race_env = dict(env, PATH=str(shim) + os.pathsep + env['PATH'], REAL_GIT=git, RACE_READY=str(ready), RACE_RELEASE=str(release))
    args = [native, '--prefix', str(prefix), '--mode', mode if mode != 'mcp' else 'json', 'start']
    if mode == 'mcp':
        args = [cli, 'mcp']
    p = subprocess.Popen(args, cwd=work, env=race_env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        if mode == 'mcp':
            p.stdin.write(json.dumps(dict(jsonrpc='2.0', id=1, method='tools/call', params=dict(name='memory_start', arguments={'workspace': str(work)}))) + '\n')
            p.stdin.flush()
        deadline = time.monotonic() + 90
        while not ready.exists() and p.poll() is None and time.monotonic() < deadline:
            time.sleep(.01)
        assert ready.exists(), (mode, p.poll())
        update = obj(run(['--json', 'memory', 'save', '--merge'], {'stage_note': 'Concurrent update ' + mode}))
        assert update['result'] == 'pass', update
        release.touch()
        out, err = p.communicate('', timeout=90)
    finally:
        if p.poll() is None:
            p.kill(); p.wait()
    (box / (mode + '-race.json')).write_text(json.dumps(dict(stdout=out, stderr=err, exit_code=p.returncode)))
    failed = p.returncode != 0
    if mode == 'hook':
        failed = p.returncode == 0 and 'Cord continuation unavailable' in json.loads(out)['hookSpecificOutput']['additionalContext']
    if mode == 'mcp':
        failed = json.loads(out)['result'].get('isError') is True
    check(race_check, failed and 'projection_snapshot_changed' in (out + err) and 'start' in out and ('retry' in out.lower() or 'rerun' in out.lower()))
    if mode == 'hook':
        check('failed_hook_has_no_successful_checkpoint_body', 'Current checkpoint' not in out and 'additionalContext' in out)
        rows = [json.loads(line) for line in (prefix / 'ledger/projections.jsonl').read_text().splitlines()]
        restores = [r for r in rows if r.get('kind') == 'host_capability_observation' and r.get('capability') == 'automatic_restore']
        check('handled_hook_transport_still_records_failed_restore', restores and restores[-1]['result'] == 'failed' and restores[-1]['detail'] == 'projection_snapshot_changed' and restores[-1]['capsule_sha256'] is None)
    # Execute the advised ordinary read after contention, without a fresh task.
    recovered = obj(run(['--json', 'start']))
    check(mode + '_retry_reads_concurrent_save', recovered['continuation']['capsule_sha256'] == update['capsule_sha256'])
    subprocess.run(['git', 'commit', '--allow-empty', '-qm', 'advance basis'], cwd=work, check=True)
print('# fixture:', box)
print('summary pass=%d failed=%d' % (sum(checks), len(checks) - sum(checks)))
sys.exit(0 if all(checks) else 1)
