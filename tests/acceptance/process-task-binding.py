"""Process selection through production entrypoints; no private store mutations."""
import json
import os
import subprocess
import sys
from pathlib import Path

box = Path(sys.argv[1])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
native = str(prefix / 'bin/cord-plg-native')
checks, calls = [], []


def check(name, ok):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name, flush=True)
    (box / 'checks.json').write_text(json.dumps(checks, indent=2))


def run(argv, payload=None, bound=None):
    env = dict(os.environ)
    env.pop('CORD_PLG_WORK_ID', None)
    if bound is not None:
        env['CORD_PLG_WORK_ID'] = bound
    p = subprocess.run(argv, cwd=work, env=env, text=True,
                       input=payload, capture_output=True, timeout=25)
    calls.append(dict(argv=argv, bound=bound, input=payload,
                      exit_code=p.returncode, stdout=p.stdout, stderr=p.stderr))
    (box / 'calls.json').write_text(json.dumps(calls, indent=2))
    return p


def call(args, payload=None, bound=None, wid=None):
    p = run([cli, '--json', *([] if wid is None else ['--work-id', wid]), *args],
            None if payload is None else json.dumps(payload), bound)
    return p.returncode, json.loads(p.stdout or '{}')


def mcp(name, bound=None, **args):
    request = dict(jsonrpc='2.0', id=1, method='tools/call', params={
        'name': name, 'arguments': dict(workspace=str(work), **args)})
    p = run([cli, 'mcp'], json.dumps(request) + '\n', bound)
    reply = next((json.loads(s) for s in p.stdout.splitlines()
                  if json.loads(s).get('id') == 1), {})
    result = reply.get('result', {})
    refused = p.returncode != 0 or not reply or 'error' in reply or result.get('isError') is True
    return refused, result.get('structuredContent', {}), result


def fields(label):
    return dict(objective=label + ' goal', constraints=[label + ' constraint'],
                stage=label + ' stage', unresolved=[label + ' obligation'],
                evidenceRefs=[{'locator': 'f'}], next=label + ' next')


def start(wid=None, bound=None):
    return call(['start'], bound=bound, wid=wid)[1]


def capsule(value):
    return value.get('continuation', {}).get('capsule_sha256')


def pointers():
    return [capsule(start(wid)) for wid in (None, a, b)]


def history(wid=None, bound=None, kind='prompt'):
    return call(['memory', 'history', '--kind', kind, '--last', '100'],
                bound=bound, wid=wid)[1]


def prompts(value):
    return [e['text'] for e in value.get('entries', []) if e.get('kind') == 'prompt']


def hook(kind, bound, **data):
    # Installed host hooks call native directly; test that route, not just CLI.
    payload = dict(session_id='shared-bound-host', cwd=str(work), **data)
    p = run([native, '--prefix', str(prefix), '--mode', 'json', 'hook', kind],
            json.dumps(payload), bound)
    check('native_hook_' + kind + '_returns', p.returncode == 0)


work = box / 'world'
work.mkdir()
for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
    subprocess.run(['git', *args], cwd=work, check=True)
(work / 'f').write_text('base\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)

# A launcher creates each task without a binding, then passes its returned ID.
a = call(['start', '--new-task'])[1]['work_id']
b = call(['start', '--new-task'])[1]['work_id']
check('runtime_creates_distinct_tasks', a != b and start().get('work_id') is None)
rc, default = call(['memory', 'save'], fields('DEFAULT'))
check('unbound_default_save_unchanged', rc == 0 and default.get('work_id') is None)
rc, saved_a = call(['memory', 'save'], fields('ALPHA'), bound=a)
refused, saved_b, _ = mcp('memory_save', bound=b, fields=fields('BETA'))
check('cli_omitted_id_uses_binding', rc == 0 and saved_a.get('work_id') == a)
check('mcp_omitted_id_uses_binding', not refused and saved_b.get('work_id') == b)
check('unbound_default_pointer_unchanged', capsule(start()) == default.get('capsule_sha256'))
refused, selected, _ = mcp('memory_start', bound=a)
check('mcp_bound_start_selects_same_task', not refused and selected.get('work_id') == a
      and capsule(selected) == capsule(start(a)))
check('matching_explicit_cli_id_accepted', call(['start'], bound=a, wid=a)[0] == 0)
check('matching_explicit_mcp_id_accepted', not mcp('memory_start', bound=a, work_id=a)[0])
rc, workflow = call(['workflow', 'show'], bound=a)
check('bound_workflow_preserves_public_json_shape', rc == 0 and workflow == {
    'command': 'workflow_show', 'result': 'pass', 'workspace': str(work), 'workflow': None})
check('bound_workflow_matching_explicit_id_accepted', call(['workflow', 'show'], bound=a, wid=a)[0] == 0)
check('bound_workflow_text_keeps_public_shape', run([cli, 'workflow', 'show'], bound=a).stdout
      == run([cli, 'workflow', 'show']).stdout)

for wid, label in ((a, 'ALPHA'), (b, 'BETA'), (None, 'DEFAULT')):
    hook('user-prompt', wid, prompt=label + ' instruction')
    hook('post-tool', wid, tool_name='Bash', tool_input={'command': 'printf ' + label},
         tool_response={'exit_code': 0})
check('bound_hooks_partition_one_host_source', prompts(history(a)) == ['ALPHA instruction']
      and prompts(history(b)) == ['BETA instruction'] and prompts(history()) == ['DEFAULT instruction'])
check('cli_bound_history_same_as_explicit', history(bound=a) == history(a))
refused, h, _ = mcp('memory_start', bound=b, history={'kind': 'prompt', 'last': 100})
check('mcp_bound_history_same_as_explicit', not refused and h == history(b))
check('bound_report_keeps_identity', call(['memory', 'report'], bound=a)[1].get('work_id') == a)

command = "printf process-binding-verification"
refused, verified, _ = mcp('verify', bound=a, command=command, timeout_s=5, fresh=True)
check('mcp_bound_verify_records_same_task', not refused and verified.get('result') == 'pass'
      and verified.get('recording', {}).get('work_id') == a)
check('bound_verify_does_not_leak_to_other_tasks', not history(b, kind='verification').get('entries')
      and not history(kind='verification').get('entries'))
# The managed native CLI is another adapter to that same use case. Reuse the
# MCP execution above, then exercise refusal and real failure through the CLI.
def native_verify(payload, bound=a):
    p = run([native, '--prefix', str(prefix), '--mode', 'json', 'verify'],
            json.dumps(payload), bound)
    return p.returncode, json.loads(p.stdout or '{}')


rc, reused = native_verify({'command': command, 'timeout_s': 5})
check('native_verify_reuses_mcp_execution_with_same_task', rc == 0 and reused.get('reused') is True
      and reused.get('recording', {}).get('work_id') == a
      and reused.get('recording', {}).get('status') == 'recorded'
      and verified.get('recording', {}).get('status') == 'recorded'
      and bool(verified.get('recording', {}).get('execution_id'))
      and reused.get('recording', {}).get('execution_id') == verified.get('recording', {}).get('execution_id'))
rc, failure = native_verify({'command': 'printf native-failure; exit 7', 'fresh': True, 'timeout_s': 5})
check('native_verify_preserves_exit_cost_and_failure_identity', rc == 7 and failure.get('result') == 'fail'
      and failure.get('duration_ms', -1) >= 0 and failure.get('recording', {}).get('work_id') == a
      and failure.get('recording', {}).get('status') == 'recorded')
marker = work / 'NATIVE-MUST-NOT-RUN'
rc, conflict = native_verify({'command': 'touch NATIVE-MUST-NOT-RUN', 'work_id': b})
check('native_verify_conflict_records_refusal_without_execution', rc == 2
      and conflict.get('reason_class') == 'work_id_binding_conflict'
      and conflict.get('command_executed') is False
      and conflict.get('recording', {}).get('status') == 'recorded' and not marker.exists())
rc, stale = native_verify({'command': 'touch NATIVE-MUST-NOT-RUN', 'expected_basis': {}})
check('native_verify_stale_basis_refused_before_execution', rc == 2
      and 'expected_basis differs' in stale.get('reason', '') and not marker.exists())
before = pointers()
unknown = 'work-' + '0' * 32
for label, bound, explicit in (('different', a, b), ('unknown', unknown, None),
                               ('invalid', '../escape', None), ('empty', '', None),
                               ('non_utf8', '\udcff', None)):
    for args in (['start'], ['memory', 'save'], ['memory', 'close', '--carry-over'],
                 ['memory', 'report'], ['memory', 'history'], ['workflow', 'show']):
        rc, result = call(args, fields('MUST NOT SAVE') if args[-1] == 'save' else None,
                          bound=bound, wid=explicit)
        check(label + '_cli_' + '_'.join(args) + '_refused', rc != 0 and result.get('result') != 'pass')
    for name, args in (('memory_start', {}), ('memory_save', {'fields': fields('MUST NOT SAVE')}),
                       ('verify', {'command': 'touch MUST-NOT-RUN', 'timeout_s': 5})):
        if explicit is not None:
            args['work_id'] = explicit
        refused, _, _ = mcp(name, bound=bound, **args)
        check(label + '_mcp_' + name + '_refused', refused and not (work / 'MUST-NOT-RUN').exists())
for flag in ('--new-task', '--fresh'):
    check('bound_cli_' + flag + '_refused', call(['start', flag], bound=a)[0] != 0)
for option in ('new_task', 'fresh'):
    check('bound_mcp_' + option + '_refused', mcp('memory_start', bound=a, **{option: True})[0])
check('selection_refusals_preserve_all_pointers', pointers() == before)

# Original event identities remain visible even when the process supplies A.
conflicts = [
    ('top-level conflict', {'work_id': b, 'tool_name': 'Bash',
                            'tool_input': {'command': 'printf top-level conflict'}}),
    ('tool-input conflict', {'tool_name': 'mcp__cord_memory__memory_save',
                             'tool_input': {'work_id': b, 'stage_note': 'tool-input conflict'}}),
    ('both-fields conflict', {'work_id': a, 'tool_name': 'mcp__cord_memory__memory_save',
                              'tool_input': {'work_id': b, 'stage_note': 'both-fields conflict'}}),
]
for label, payload in conflicts:
    hook('post-tool', a, **payload, tool_response={'result': 'failed'})
# This fixed three-conflict fixture requests one larger bounded page. General
# multi-page reconstruction is exercised by bounded-history.py.
conflict_history = call(['memory', 'history', '--last', '100', '--max-bytes', '16384'], bound=a)[1]
check('hook_conflicts_page_complete', conflict_history.get('page', {}).get('next_cursor') is None
      and conflict_history.get('unassigned', {}).get('summary_complete') is True)
unassigned = conflict_history.get('unassigned', {})
rows = unassigned.get('entries', [])
check('hook_conflicts_are_unassigned', len(rows) >= len(conflicts)
      and all(row.get('reason') == 'work_id_conflict' for row in rows))
source_events = [json.loads(Path(row['locator']['path']).read_text().splitlines()[row['locator']['event_index']])
                 for row in rows]
# Existing tool events retain reduced facts, not arbitrary tool_input text.
# Check each original identity at its source locator, including the second ID
# when the host's top-level field and the Cord tool's request disagree.
check('hook_conflicts_preserve_requested_identities', len(source_events) == 3
      and source_events[0].get('requested_work_id') == b
      and source_events[1].get('requested_work_id') == b
      and source_events[1].get('requested_tool_work_id') == b
      and source_events[2].get('requested_work_id') == a
      and source_events[2].get('requested_tool_work_id') == b)
check('hook_conflicts_do_not_move_pointers', pointers() == before)
hook('user-prompt', unknown, prompt='unknown binding original instruction')
unassigned_prompts = history(a).get('unassigned', {}).get('entries', [])
check('unknown_bound_hook_retains_original', any(row.get('text') == 'unknown binding original instruction'
      and row.get('reason') == 'work_id_unknown' and row.get('requested_work_id') == unknown
      for row in unassigned_prompts))

# Auto, hook-start and close keep the same bound task through lifecycle paths.
rc, auto = call(['memory', 'save', '--auto', '--session', 'shared-bound-host'], bound=a)
check('bound_auto_uses_selected_source_slice', rc == 0 and auto.get('work_id') == a
      and capsule(start(b)) == before[2] and capsule(start()) == before[0])
hook_start = run([native, '--prefix', str(prefix), '--mode', 'hook', 'start'],
                 json.dumps({'cwd': str(work), 'session_id': 'bound-start-host'}), a)
check('native_start_hook_uses_binding', hook_start.returncode == 0 and a in hook_start.stdout)
refused, merged, _ = mcp('memory_save', bound=a, stage_note='ALPHA bound merge')
check('bound_mcp_merge_keeps_task', not refused and merged.get('work_id') == a)
rc, closed = call(['memory', 'close', '--carry-over'], bound=a)
check('bound_close_leaves_other_tasks_open', rc == 0 and closed.get('work_id') == a
      and capsule(start(b)) == before[2] and capsule(start()) == before[0])

# The new bound show route renders the shared workflow view, including its
# blockers and history, without the legacy Python adjudicator.
c = call(['start', '--new-task'])[1]['work_id']
for phase in ('frame', 'plan', 'execute'):
    rc, phased = call(['memory', 'save', '--phase', phase], fields('WORKFLOW'), bound=c)
    check('bound_workflow_enters_' + phase, rc == 0 and phased.get('workflow', {}).get('phase') == phase)
rc, shown = call(['workflow', 'show'], bound=c)
wf = shown.get('workflow', {})
check('bound_workflow_uses_native_blockers_and_history', rc == 0 and wf.get('phase') == 'execute'
      and wf.get('history') == ['frame', 'plan'] and wf.get('next_phase') == 'verify'
      and wf.get('blocking') == ['no_files_touched'] and wf.get('can_advance_to') == [])
check('bound_workflow_active_text_keeps_public_shape', run([cli, 'workflow', 'show'], bound=c).stdout
      == 'workflow: coding/v0 · phase execute\n  history: frame → plan → execute\n'
         '  next: verify  (blocked: no_files_touched)\n')

failed = sum(not ok for _, ok in checks)
print(f'summary pass={len(checks) - failed} failed={failed}')
sys.exit(bool(failed))
