"""Public R3 feedback checks; isolated real native, no invented successful events."""
import hashlib
import json
from history_transport import read_history
import subprocess
import sys
from pathlib import Path

box = Path(sys.argv[1])
cli = str(box / 'prefix/bin/cord-plg')
checks, calls = [], []


def check(name, ok):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name, flush=True)
    (box / 'checks.json').write_text(json.dumps(checks, indent=2))


def call(work, args, payload=None, wid=None, raw=False):
    p = subprocess.run([cli, *([] if raw else ['--json']),
                        *([] if wid is None else ['--work-id', wid]), *args],
                       cwd=work, input=None if payload is None else json.dumps(payload),
                       text=True, capture_output=True, timeout=25)
    data = p.stdout if raw else json.loads(p.stdout or '{}')
    calls.append(dict(args=args, work=str(work), work_id=wid, exit_code=p.returncode,
                      response=data, stderr=p.stderr))
    (box / 'calls.json').write_text(json.dumps(calls, indent=2))
    return p.returncode, data


def workspace(name):
    work = box / name
    work.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=work, check=True)
    (work / 'f').write_text('base\n')
    subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)
    return work


def hook(work, sid, text, wid=None):
    rc, data = call(work, ['hook', 'user-prompt'],
                    dict(session_id=sid, cwd=str(work), prompt=text), wid)
    assert rc == 0, data


def start(work, wid=None):
    return call(work, ['start'], wid=wid)[1]


def history(work, wid=None, *options):
    return read_history(lambda cursor: call(work, ['memory', 'history', '--last', '100', *options,
        *([] if cursor is None else ['--cursor', cursor])], wid=wid)[1], wid, box / 'history-pages.jsonl')


def report(work, wid=None):
    return call(work, ['memory', 'report'], wid=wid)[1]


def fields(label):
    return dict(objective=label, constraints=['whole goal'], stage='pending',
                unresolved=['unmet obligation'], evidenceRefs=[{'locator': 'f'}], next='continue')


def prompts(data):
    return [e.get('text') for e in data.get('entries', []) if e.get('kind') == 'prompt']


def digest_logs():
    return {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in (box / 'prefix/sessions').glob('*/events.jsonl')}


work = workspace('fresh')
check('empty_fresh_hook_stays_silent', call(work, ['start', '--hook'], raw=True) == (0, ''))
unknown = 'work-' + 'f' * 32
text = 'UNASSIGNED original requirement: keep the whole goal'
hook(work, 'unknown-source', text, unknown)
h = history(work)
u = h.get('unassigned', {})
rows = [e for e in u.get('entries', []) if e.get('kind') == 'prompt']
check('unknown_prompt_retains_kind_and_text', len(rows) == 1 and rows[0].get('text') == text)
row = rows[0] if rows else {}
check('unknown_prompt_retains_reason_and_requested_identity', row.get('reason') == 'work_id_unknown'
      and row.get('requested_work_id') == unknown)
locator = row.get('locator', {})
path = Path(locator.get('path', '/nonexistent'))
check('original_source_locator_is_readable', path.is_file() and locator.get('session') == 'unknown-source'
      and isinstance(locator.get('event_index'), int)
      and text in path.read_text())
check('prompt_filter_and_text_search_preserved', prompts(history(work, None, '--kind', 'prompt', '--grep',
      'original REQUIREMENT').get('unassigned', {})) == [text])
s = start(work)
r = report(work)
check('fresh_first_screen_uses_same_world_count', s.get('mode') == 'fresh'
      and s.get('unassigned', {}).get('matched', 0) > 0
      and s.get('unassigned', {}).get('matched') == r.get('unassigned', {}).get('matched') == u.get('matched'))
rc, rendered = call(work, ['start', '--hook'], raw=True)
check('fresh_hook_warns_without_claiming_task', rc == 0 and 'Unassigned' in rendered
      and 'outside' in rendered and 'memory history' in rendered and s.get('continuation') is None)
check('history_text_displays_original_and_reason', text in call(work, ['memory', 'history'], raw=True)[1]
      and 'work_id_unknown' in call(work, ['memory', 'history'], raw=True)[1])

# One real host source crosses two worlds; explicit A/B and legacy stay separate.
a = call(work, ['start', '--new-task'])[1]['work_id']
b = call(work, ['start', '--new-task'])[1]['work_id']
for wid, label in [(None, 'DEFAULT'), (a, 'ALPHA'), (b, 'BETA')]:
    assert call(work, ['memory', 'save'], fields(label), wid)[0] == 0
    hook(work, 'shared-source', label + ' original', wid)
other = workspace('other-world')
c = call(other, ['start', '--new-task'])[1]['work_id']
assert call(other, ['memory', 'save'], fields('OTHER'), c)[0] == 0
hook(other, 'shared-source', 'OTHER original', c)
hook(other, 'shared-source', 'OTHER unassigned', a)  # A is not registered in this world.
check('explicit_tasks_and_legacy_prompt_partition', prompts(history(work, a)) == ['ALPHA original']
      and prompts(history(work, b)) == ['BETA original'] and prompts(history(work)) == ['DEFAULT original'])
check('cross_world_source_isolated', prompts(history(other, c)) == ['OTHER original']
      and prompts(history(other, c).get('unassigned', {})) == ['OTHER unassigned']
      and 'OTHER' not in json.dumps(history(work).get('unassigned', {})))
check('unassigned_never_enters_selected_task', all(text not in json.dumps(history(work, wid).get('entries'))
      for wid in (None, a, b)))
# Conflicting explicit identities remain facts, never either task's evidence.
conflict_pointers = [start(work, wid)['continuation']['capsule_sha256'] for wid in (None, a, b)]
conflict_costs = [report(work, wid)['cost'] for wid in (None, a, b)]
command = 'printf conflict-tool-fact'
rc, result = call(work, ['hook', 'post-tool'], dict(session_id='shared-source', cwd=str(work),
    work_id=b, tool_name='Bash', tool_input={'command': command}, tool_response={'exit_code': 0}), a)
conflicts = [e for e in history(work, a).get('unassigned', {}).get('entries', [])
             if e.get('command') == command]
check('conflicting_tool_keeps_original_and_reason', rc == 0 and len(conflicts) == 1
      and conflicts[0].get('kind') == 'tool' and conflicts[0].get('reason') == 'work_id_conflict'
      and conflicts[0].get('requested_work_id') == b and bool(conflicts[0].get('locator', {}).get('path')))
check('conflicting_tool_changes_no_task_capsule_or_cost',
      conflict_pointers == [start(work, wid)['continuation']['capsule_sha256'] for wid in (None, a, b)]
      and conflict_costs == [report(work, wid)['cost'] for wid in (None, a, b)])
# Arrival after A -> B is not execution-time evidence; omitted ID retains Default.
hook(work, 'shared-source', 'ALPHA selected again', a)
hook(work, 'shared-source', 'BETA selected again', b)
late_before = [report(work, wid)['cost']['tool_calls'] for wid in (None, a, b)]
rc, result = call(work, ['hook', 'post-tool'], dict(session_id='shared-source', cwd=str(work),
    tool_name='Bash', tool_input={'command': 'printf late-no-id'}, tool_response={'exit_code': 0}))
late_after = [report(work, wid)['cost']['tool_calls'] for wid in (None, a, b)]
check('late_unidentified_tool_keeps_legacy_default', rc == 0
      and late_after == [late_before[0] + 1, *late_before[1:]]
      and not any(e.get('command') == 'printf late-no-id' for e in history(work).get('unassigned', {}).get('entries', [])))

before = [start(work, wid)['continuation']['capsule_sha256'] for wid in (None, a, b)]
logs = digest_logs()
for wid in (None, a, b):
    start(work, wid)
    history(work, wid)
    report(work, wid)
check('feedback_reads_preserve_logs_and_three_selections', logs == digest_logs()
      and before == [start(work, wid)['continuation']['capsule_sha256'] for wid in (None, a, b)])

# A fresh native MCP fact remains world-only, with its existing single cost owner.
messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'}),
            dict(jsonrpc='2.0', id=1, method='tools/call', params={'name': 'verify', 'arguments': {
                'workspace': str(work), 'command': 'printf unassigned-verification', 'timeout_s': 5}})]
task_before = report(work, a)
p = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True, timeout=20,
                   input=''.join(json.dumps(m) + '\n' for m in messages))
reply = next(json.loads(line)['result'] for line in p.stdout.splitlines() if json.loads(line).get('id') == 1)
(box / 'verify-receipt.json').write_text(json.dumps(reply, indent=2))
receipt = reply['structuredContent']
now = report(work, a)
check('native_cost_still_counted_once_in_world', receipt.get('result') == 'pass'
      and now['unassigned']['cost']['verification_runs'] == 1
      and now['unassigned']['cost']['verification_time_ms'] == receipt['duration_ms'])
check('unassigned_does_not_advance_result_or_task_cost', task_before['result_part'] == now['result_part']
      and task_before['cost'] == now['cost'] and start(work, a)['continuation']['capsule_sha256'] == before[1])

# Dedicated failure injection only: a corrupt source must not become “0 unassigned”.
broken = workspace('broken')
hook(broken, 'broken-source', 'retained before corruption', unknown)
source = box / 'prefix/sessions/broken-source/events.jsonl'
with source.open('a') as f:
    f.write('{broken-json\n')
original = source.read_bytes()
rc, damaged = call(broken, ['start'])
diagnostic = damaged.get('unassigned', {})
check('source_failure_is_visible_not_zero', rc == 0 and diagnostic.get('status') == 'inconclusive'
      and diagnostic.get('matched') is None and bool(diagnostic.get('reason')))
rc, warning = call(broken, ['start', '--hook'], raw=True)
check('source_failure_fresh_hook_is_not_silent', rc == 0 and 'Unassigned' in warning
      and 'inconclusive' in warning)
rc, damaged_report = call(broken, ['memory', 'report'])
check('report_cannot_claim_zero_on_source_failure', rc != 0 or (
      damaged_report.get('unassigned', {}).get('status') == 'inconclusive'
      and damaged_report['unassigned'].get('matched') is None))
check('failure_does_not_rewrite_source', source.read_bytes() == original)
# Missing source is equally inconclusive; never mutate the original material.
missing = source.with_suffix('.retained')
source.rename(missing)
try:
    rc, absent = call(broken, ['start'])
    check('missing_events_is_not_zero', rc == 0
          and absent.get('unassigned', {}).get('status') == 'inconclusive'
          and absent['unassigned'].get('matched') is None)
finally:
    missing.rename(source)
check('another_valid_task_remains_readable', start(work, a)['continuation']['capsule_sha256'] == before[1])
failed = sum(not ok for _, ok in checks)
print(f'summary pass={len(checks)-failed} failed={failed}')
raise SystemExit(bool(failed))
