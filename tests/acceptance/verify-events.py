"""Public CLI/MCP black box. Synthetic owned prefixes only; no global install."""
import copy
import json
from history_transport import read_history
import math
import os
from pathlib import Path
import subprocess
import shlex
import sys

box, root = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []


def check(name, ok):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name, flush=True)


def call(work, args, payload=None):
    p = subprocess.run([cli, '--json', *args], cwd=work, text=True,
                       input=None if payload is None else json.dumps(payload),
                       capture_output=True, timeout=25)
    return p.returncode, json.loads(p.stdout)


def workspace(name):
    work = box / name
    work.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'],
                 ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=work, check=True)
    (work / 'f').write_text('base\n')
    subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)
    return work


def verify(work, command, fresh=False):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call', params={
                    'name': 'verify', 'arguments': dict(workspace=str(work),
                        command=command, fresh=fresh, timeout_s=10)})]
    p = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True,
                       input=''.join(json.dumps(m)+'\n' for m in messages), timeout=25)
    reply = next(json.loads(s)['result'] for s in p.stdout.splitlines()
                 if json.loads(s).get('id') == 1)
    (box / f'receipt-{len(list(box.glob("receipt-*.json")))}.json').write_text(json.dumps(reply, indent=2))
    return reply['structuredContent'], reply


def history(work):
    return read_history(lambda cursor: call(work, ['memory', 'history', '--last', '100',
        *([] if cursor is None else ['--cursor', cursor])])[1], originals=box / 'history-pages.jsonl')


def report(work):
    return call(work, ['memory', 'report'])[1]


def hook(work, response, sid='host-late'):
    payload = dict(session_id=sid, cwd=str(work), tool_name='mcp__cord_memory__verify',
                   tool_input={}, tool_response=response, duration_ms=999999)
    p = subprocess.run([cli, 'hook', 'post-tool'], cwd=work, text=True,
                       input=json.dumps(payload), capture_output=True, timeout=25)
    assert p.returncode == 0, (p.stdout, p.stderr)


def events(sid):
    return [json.loads(s) for s in (prefix / 'sessions' / sid / 'events.jsonl').read_text().splitlines()]


work = workspace('work')
command = "sleep 0.05; printf 'native-fact\\n'"
first, first_reply = verify(work, command)
sid = first['recording']['event_ref']['session']
check('no_hook_actual_result_and_persistent_identity', first['result'] == 'pass'
      and first['recording']['status'] == 'recorded' and first['recording']['execution_id'] == sid)
h = history(work)  # Each call restarts the real MCP/CLI process.
check('world_history_before_any_task', h['result'] == 'none'
      and h['unassigned']['cost']['verification_runs'] == 1)
check('world_fact_has_reference', bool(h['unassigned']['entries'][0]['event_ref']))
rc, auto = call(work, ['memory', 'save', '--auto', '--session', sid])
check('native_source_cannot_publish_task', rc != 0 and report(work)['result'] == 'none')
started = subprocess.run([cli, 'start', '--hook'], cwd=work, text=True,
    input=json.dumps(dict(session_id='normal-host', cwd=str(work), source='startup')),
    capture_output=True, timeout=25)
check('real_host_start_cannot_sweep_native_into_task', started.returncode == 0
      and report(work)['result'] == 'none'
      and json.loads((prefix/'sessions'/sid/'meta.json').read_text())['end_kind'] == 'stopped')
fields = dict(objective='both obligations', constraints=['whole goal'], stage='working',
              unresolved=['remaining goal'], evidenceRefs=[{'locator':'f'}], next='continue')
rc, saved = call(work, ['memory', 'save'], fields)
assert rc == 0 and saved['result'] == 'pass', saved
capsule = saved['capsule_sha256']
before = report(work)
second, _ = verify(work, command)
third, _ = verify(work, command, fresh=True)
check('reuse_identity_distinct_observation_same_execution', second.get('reused') is True
      and second['recording']['observation_id'] != sid and second['recording']['execution_id'] == sid)
check('fresh_same_command_is_new_execution', third['recording']['execution_id'] != sid)
r = report(work)
expected_ms = first['duration_ms'] + third['duration_ms']
check('native_runs_and_cost_once', r['unassigned']['cost']['verification_runs'] == 2
      and r['unassigned']['cost']['verification_time_ms'] == expected_ms
      and r['unassigned']['cost']['reuse_observations'] == 1)
check('native_facts_do_not_change_task_cost_or_result', r['cost'] == before['cost']
      and r['result_part'] == before['result_part'])
hook(work, first_reply)
hook(work, first_reply)
hook(work, {'content': first_reply['content']})
observations = [e for e in events('host-late') if e['kind'] == 'verification_observation']
check('late_hooks_resolve_without_second_execution', len(observations) == 3
      and all(e['reference_status'] == 'resolved' for e in observations)
      and report(work)['unassigned']['cost']['verification_time_ms'] == expected_ms)
check('late_hooks_do_not_increment_tool_counter', json.loads(
      (prefix / 'hook-state/host-late.json').read_text())['calls'] == 0)
long_receipt, long_reply = verify(work, "python3 -c 'print(\"x\" * 2000)'", fresh=True)
hook(work, {'content': long_reply['content']})
check('text_tail_truncation_still_resolves', events('host-late')[-1]['reference_status'] == 'resolved')
for name, edit in [('forged_exit', lambda x: x.update(exit_code=1)),
                   ('forged_output', lambda x: x.update(output_sha256='sha256:'+'0'*64)),
                   ('future_schema', lambda x: x['recording'].update(schema='future')),
                   ('missing_ref', lambda x: x['recording'].update(event_ref=None)),
                   ('failed_recording', lambda x: x['recording'].update(status='failed'))]:
    altered = copy.deepcopy(first)
    edit(altered)
    hook(work, altered)
    check(name+'_cannot_bless', events('host-late')[-1]['reference_status'] == 'inconclusive')
other = workspace('other')
hook(other, first_reply, sid='host-other')
check('cross_world_receipt_rejected', events('host-other')[-1]['reference_status'] == 'inconclusive')
sub = work / 'sub'
sub.mkdir()
subreceipt, subreply = verify(sub, 'pwd', fresh=True)
hook(work, subreply)
check('subdirectory_uses_shared_world', events('host-late')[-1]['reference_status'] == 'resolved'
      and any(e['execution_id'] == subreceipt['recording']['execution_id']
              for e in history(work)['unassigned']['entries']))
# The cache may be deleted; the event journal is the persistent authority.
cache_files = list((prefix / 'verify-cache').glob('*.json'))
for path in cache_files:
    path.unlink()
check('cache_deletion_keeps_history', history(work)['unassigned']['cost']['verification_runs'] == 4)
# A genuine failed origin cannot be changed to cached success.
fail, _ = verify(work, 'exit 7', fresh=True)
cache = next(p for p in (prefix / 'verify-cache').glob('*.json')
             if json.loads(p.read_text())['receipt']['command'] == 'exit 7')
tampered = json.loads(cache.read_text())
tampered['receipt'].update(exit_code=0, result='pass')
cache.write_text(json.dumps(tampered))
retry, _ = verify(work, 'exit 7')
check('altered_versioned_cache_reruns_real_failure', retry['exit_code'] == 7
      and retry['result'] == 'fail' and retry.get('reused') is not True)
# Old cache without native provenance remains visibly unknown, never backfilled.
legacy = json.loads(cache.read_text())
legacy['receipt'].pop('recording')
cache.write_text(json.dumps(legacy))
old, _ = verify(work, 'exit 7')
hook(work, old)
check('legacy_cache_reuse_does_not_invent_execution', old.get('reused') is True
      and old['recording']['execution_id'] is None
      and events('host-late')[-1]['reference_status'] == 'inconclusive')
# Unavailable registration refuses before launching the real command.
sessions = prefix / 'sessions'
sessions.rename(prefix / 'sessions-preserved')
sessions.write_text('controlled writer obstruction\n')
try:
    failed, failed_reply = verify(work, 'touch never-started; exit 9', fresh=True)
    check('registration_failure_never_executes', failed_reply.get('isError') is True
          and 'exit_code' not in failed and not (work / 'never-started').exists())
finally:
    sessions.unlink()
    (prefix / 'sessions-preserved').rename(sessions)
# Wait for the native spawn append and its lock release before obstructing terminal publication.
post = f'''import fcntl, time
from pathlib import Path
sessions = Path({str(sessions)!r})
source = next(p.parent for p in sessions.glob('mcp-*/events.jsonl') if 'writer-after-start' in p.read_text())
while '"phase":"spawned"' not in (source/'events.jsonl').read_text(): time.sleep(.01)
with (source/'.session-v1.lock').open() as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    sessions.rename(sessions.with_name('sessions-preserved'))
    sessions.write_text('controlled post-execution obstruction\\n')
'''
try:
    failed, failed_reply = verify(work, f'{sys.executable} -c {shlex.quote(post)}; exit 9', fresh=True)
    check('writer_failure_keeps_actual_result_and_reports_gap', failed['exit_code'] == 9
          and failed['result'] == 'fail' and failed['recording']['status'] == 'failed'
          and 'recording failed' in failed_reply['content'][0]['text'])
finally:
    if (prefix / 'sessions-preserved').is_dir() and sessions.is_file():
        sessions.unlink(); (prefix / 'sessions-preserved').rename(sessions)
rc, auto = call(work, ['memory', 'save', '--auto', '--session', sid])
check('explicit_auto_refused_after_task_save', rc != 0)
start = call(work, ['start'])[1]
check('automatic_native_publication_did_not_change_selection', start['continuation']['capsule_sha256'] == capsule)
# v1 export stays consumable and does not count host references or reuse as runs.
out = box / 'experience.jsonl'
rc, exported = call(work, ['memory', 'export', '--experience', str(out)])
rows = [json.loads(s) for s in out.read_text().splitlines()]
native = [r for r in rows if r['source']['host'] == 'cord_mcp']
rounded_seconds = sum(math.floor(r['duration_ms'] / 100 + 0.5) / 10
                      for r in (first, third, long_receipt, subreceipt, fail, retry))
check('export_counts_six_actual_executions_only', rc == 0
      and sum(r['cost']['verification_runs'] for r in native) == 6
      and sum(r['cost']['verification_runs'] for r in rows) == 6
      and math.isclose(sum(r['cost']['verification_time_s'] for r in native),
                       rounded_seconds))
p = subprocess.run([sys.executable, str(root/'tests/acceptance/lib/minischema.py'),
                    str(root/'docs/contracts/experience-v1.schema.json'), str(out)], capture_output=True)
(box / 'schema-output.txt').write_bytes(p.stdout + p.stderr)
if p.returncode:
    print((p.stdout + p.stderr).decode(errors='replace'), flush=True)
check('experience_v1_schema_compatible', p.returncode == 0)
(box / 'history.json').write_text(json.dumps(history(work), indent=2))
(box / 'report.json').write_text(json.dumps(report(work), indent=2))
(box / 'checks.json').write_text(json.dumps(checks, indent=2))
print(f'summary pass={sum(ok for _, ok in checks)} failed={sum(not ok for _, ok in checks)}')
raise SystemExit(any(not ok for _, ok in checks))
