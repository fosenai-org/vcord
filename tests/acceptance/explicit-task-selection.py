"""Public CLI/MCP contracts; no private store reads, edits or mock runtime."""
import hashlib
import json
from history_transport import read_history
import re
import subprocess
import sys
from pathlib import Path

box = Path(sys.argv[1])
cli = str(box / 'prefix/bin/cord-plg')
checks, calls = [], []


def record(data):
    calls.append(data)
    (box / 'calls.json').write_text(json.dumps(calls, indent=2))


def check(name, ok):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name, flush=True)
    (box / 'checks.json').write_text(json.dumps(checks, indent=2))


def args_for(args, wid=None):
    return [cli, '--json', *([] if wid is None else ['--work-id', wid]), *args]


def call(work, args, payload=None, wid=None):
    p = subprocess.run(args_for(args, wid), cwd=work, text=True,
                       input=None if payload is None else json.dumps(payload),
                       capture_output=True, timeout=25)
    data = json.loads(p.stdout) if p.stdout.strip() else {}
    record(dict(args=args, work_id=wid, input=payload, exit_code=p.returncode,
                response=data, stderr=p.stderr))
    return p.returncode, data


def mcp(work, name, **arguments):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call', params={
                    'name': name, 'arguments': dict(workspace=str(work), **arguments)})]
    p = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True,
                       input=''.join(json.dumps(m) + '\n' for m in messages), timeout=25)
    reply = next(json.loads(s) for s in p.stdout.splitlines()
                 if json.loads(s).get('id') == 1)
    result = reply.get('result', {})
    record(dict(tool=name, arguments=arguments, reply=reply, stderr=p.stderr))
    return result.get('structuredContent', {}), result, reply


def rejected(reply):
    return 'error' in reply or reply.get('result', {}).get('isError') is True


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


def fields(label):
    return dict(objective=label + ' whole goal', constraints=[label + ' constraint'],
                stage=label + ' stage', unresolved=[label + ' obligation'],
                evidenceRefs=[{'locator': 'f'}], next=label + ' next')


def start(work, wid=None):
    return call(work, ['start'], wid=wid)[1]


def capsule(data):
    for key in ('continuation', 'retained_checkpoint'):
        if data.get(key, {}).get('capsule_sha256'):
            return data[key]['capsule_sha256']
    return None


def summary(data):
    return json.dumps(data.get('continuation', {}).get('summary'))


def stage(work, wid=None):
    selected = {} if wid is None else {'work_id': wid}
    state, _, reply = mcp(work, 'memory_start', **selected)
    assert not rejected(reply) and (wid is None or state.get('work_id') == wid), reply
    digest, task, offset, chunks = capsule(state), state.get('work_id'), 0, []
    binding = None
    for _ in range(16):
        value, _, reply = mcp(work, 'memory_start', **selected, details={
            'field': 'stage', 'capsule_sha256': digest, 'offset': offset})
        assert not rejected(reply) and value.get('result') == 'pass', reply
        assert (value.get('command'), value.get('work_id'), value.get('capsule_sha256'),
                value.get('field'), value.get('offset')) == ('checkpoint_detail', task, digest, 'stage', offset), value
        current = (value['sha256'], value['total_bytes'])
        assert binding is None or binding == current, value
        binding = current
        chunk = value['text'].encode('utf-8')
        assert chunk, value
        chunks.append(chunk)
        offset += len(chunk)
        if value['next_offset'] is None:
            raw = b''.join(chunks)
            assert binding == ('sha256:' + hashlib.sha256(raw).hexdigest(), len(raw)), value
            field = json.loads(raw)
            assert field.get('state') == 'known' and isinstance(field.get('value'), str), field
            return field['value']
        assert value['next_offset'] == offset and offset < binding[1], value
    raise AssertionError('stage exceeds this fixture detail-page bound')


def pointers(work, ids):
    return [capsule(start(work, wid)) for wid in ids]


def history(work, wid=None, kind=None):
    return read_history(lambda cursor: call(work, ['memory', 'history', '--last', '100',
        *([] if kind is None else ['--kind', kind]), *([] if cursor is None else ['--cursor', cursor])],
        wid=wid)[1], wid, box / 'history-pages.jsonl')


def hook(work, sid, kind, wid=None, **data):
    payload = dict(session_id=sid, cwd=str(work), **data)
    p = subprocess.run(args_for(['hook', kind], wid), cwd=work, text=True,
                       input=json.dumps(payload), capture_output=True, timeout=25)
    record(dict(hook=kind, work_id=wid, payload=payload,
                exit_code=p.returncode, stdout=p.stdout, stderr=p.stderr))
    assert p.returncode == 0, (p.stdout, p.stderr)


def prompts(work, wid=None):
    return [e['text'] for e in history(work, wid, 'prompt').get('entries', [])]


work = workspace('world')
rc, created = call(work, ['start', '--new-task'])
a = created.get('work_id')
check('cli_new_task_runtime_id', rc == 0 and bool(re.fullmatch(r'work-[0-9a-f]{32}', a or '')))
assert a, created
created_b, _, reply = mcp(work, 'memory_start', new_task=True)
b = created_b.get('work_id')
check('mcp_new_task_runtime_distinct_id', not rejected(reply)
      and bool(re.fullmatch(r'work-[0-9a-f]{32}', b or '')) and a != b)
assert b, reply
check('new_tasks_do_not_select_default', capsule(start(work)) is None)
rc, default = call(work, ['memory', 'save'], fields('DEFAULT'))
check('legacy_default_save_works', rc == 0 and default.get('result') == 'pass')
rc, sa = call(work, ['memory', 'save'], fields('ALPHA'), a)
check('cli_explicit_save_returns_same_identity', rc == 0 and sa.get('work_id') == a)
sb, _, reply = mcp(work, 'memory_save', work_id=b, fields=fields('BETA'))
check('mcp_explicit_save_returns_same_identity', not rejected(reply) and sb.get('work_id') == b)
check('save_next_keeps_selected_identity', '--work-id ' + a in sa.get('next', '')
      and '--work-id ' + b in sb.get('next', ''))
aa, bb, dd = start(work, a), start(work, b), start(work)
check('alternating_reads_preserve_both_continuations', 'ALPHA whole goal' in summary(aa)
      and 'BETA whole goal' in summary(bb) and capsule(aa) != capsule(bb))
check('omitted_identity_remains_original_default', capsule(dd) == default['capsule_sha256']
      and 'DEFAULT whole goal' in summary(dd))
_, rendered, projection_reply = mcp(work, 'memory_start', work_id=a)
projection_text = '\n'.join(c['text'] for c in rendered.get('content', []) if c.get('type') == 'text')
check('explicit_projection_instructions_keep_task_identity', not rejected(projection_reply)
      and f'- work_id: {a} (use for all tools)' in projection_text
      and 'memory_start(history:{kind:prompt}); use this work_id.' in projection_text
      and b not in projection_text)
text_create = subprocess.run([cli, 'start', '--new-task'], cwd=work, text=True,
                             capture_output=True, timeout=25)
record(dict(args=['start', '--new-task'], exit_code=text_create.returncode,
            stdout=text_create.stdout, stderr=text_create.stderr))
text_ids = set(re.findall(r'work-[0-9a-f]{32}', text_create.stdout))
check('ordinary_text_new_task_discloses_usable_identity', text_create.returncode == 0
      and len(text_ids) == 1 and not text_ids.intersection({a, b})
      and start(work, next(iter(text_ids))).get('work_id') in text_ids
      and pointers(work, (None, a, b)) == [capsule(dd), capsule(aa), capsule(bb)])

# Both writers are started before either is awaited: separate real processes.
procs = [subprocess.Popen(args_for(['memory', 'save', '--merge'], wid), cwd=work,
                         text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE) for wid in (a, b)]
for p, label in zip(procs, ('ALPHA concurrent', 'BETA concurrent')):
    p.stdin.write(json.dumps({'stage_note': label})); p.stdin.close(); p.stdin = None
results = [p.communicate(timeout=25) for p in procs]
record(dict(concurrent=[dict(exit_code=p.returncode, stdout=o, stderr=e)
                        for p, (o, e) in zip(procs, results)]))
check('independent_process_saves_both_succeed', all(p.returncode == 0 for p in procs))
aa, bb = start(work, a), start(work, b)
check('concurrent_tasks_keep_distinct_updates', 'ALPHA concurrent' in stage(work, a)
      and 'BETA concurrent' in stage(work, b) and capsule(aa) != capsule(bb))
check('explicit_concurrent_updates_leave_default_pointer', capsule(start(work)) == capsule(dd))
rc, _ = call(work, ['memory', 'save', '--merge'], {'stage_note': 'DEFAULT later update'})
check('default_update_does_not_switch_either_explicit_task', rc == 0
      and pointers(work, (a, b)) == [capsule(aa), capsule(bb)]
      and 'DEFAULT later update' in stage(work))

# A real execution in A is reused by B without charging its duration twice.
command = "sleep 0.02; printf 'one-execution\\n'"
first, _, _ = mcp(work, 'verify', work_id=a, command=command, timeout_s=5, fresh=True)
second, _, _ = mcp(work, 'verify', work_id=b, command=command, timeout_s=5)
check('verify_execution_is_attributed_to_selected_task', first.get('result') == 'pass'
      and first.get('recording', {}).get('work_id') == a)
check('cross_task_reuse_keeps_origin_and_new_observation', second.get('reused') is True
      and second.get('recording', {}).get('work_id') == b
      and second['recording']['execution_id'] == first['recording']['execution_id']
      and second['recording']['observation_id'] != first['recording']['observation_id'])
ha, hb = history(work, a, 'verification'), history(work, b, 'verification')
ae, be = ha.get('entries', []), hb.get('entries', [])
check('original_task_owns_actual_execution_cost', len(ae) == 1 and ae[0].get('role') == 'execution'
      and ae[0].get('execution_duration_ms') == first.get('duration_ms'))
check('reuse_task_has_only_zero_incremental_observation', len(be) == 1 and be[0].get('role') == 'reuse'
      and be[0].get('execution_duration_ms') == 0
      and be[0].get('execution_ref') == first['recording']['event_ref'])
ra = call(work, ['memory', 'report'], wid=a)[1]
rb = call(work, ['memory', 'report'], wid=b)[1]
check('task_reports_charge_only_original_execution', ra.get('work_id') == a and rb.get('work_id') == b
      and ra.get('cost', {}).get('verification_runs') == 1
      and abs(ra['cost']['verification_time_s'] - first['duration_ms'] / 1000) <= 0.051
      and rb.get('cost', {}).get('verification_runs') == 0
      and rb['cost']['verification_time_s'] == 0)
check('attributed_verifications_do_not_leak_into_default', not history(work, None, 'verification').get('entries')
      and history(work)['unassigned']['cost']['verification_runs'] == 0)
check('native_source_counts_are_task_scoped', ra['process']['sessions'] == 1
      and rb['process']['sessions'] == 1
      and call(work, ['memory', 'report'])[1]['process']['sessions'] == 0)

# Refused selection must neither execute the proposed command nor move pointers.
before = pointers(work, (None, a, b))
unknown = 'work-' + '0' * 32
for name, args, wid, payload in [
    ('unknown_start', ['start'], unknown, None),
    ('unknown_save', ['memory', 'save'], unknown, fields('MUST NOT SAVE')),
    ('unknown_history', ['memory', 'history'], unknown, None),
    ('unknown_close', ['memory', 'close', '--carry-over'], unknown, None),
    ('invalid_id', ['start'], '../escape', None),
    ('fresh_with_explicit_id', ['start', '--fresh'], a, None),
    ('new_with_explicit_id', ['start', '--new-task'], a, None),
    ('new_with_fresh', ['start', '--new-task', '--fresh'], None, None),
]:
    rc, refused = call(work, args, payload, wid)
    check(name + '_refused', rc != 0 and refused.get('result') != 'pass')
for name, args in [
    ('new_with_history', dict(new_task=True, history={'last': 1})),
    ('new_with_explicit_id', dict(new_task=True, work_id=a)),
    ('fresh_with_explicit_id', dict(fresh=True, work_id=a)),
    ('invalid_id_type', dict(work_id=17)),
]:
    _, _, reply = mcp(work, 'memory_start', **args)
    check('mcp_' + name + '_refused', rejected(reply))
for name, wid in [('unknown', unknown), ('invalid', 'work-ABC')]:
    _, _, reply = mcp(work, 'verify', work_id=wid, command='touch MUST-NOT-RUN', timeout_s=5)
    check('mcp_verify_' + name + '_refused_before_execution', rejected(reply)
          and not (work / 'MUST-NOT-RUN').exists())
check('all_selection_refusals_preserve_three_pointers', pointers(work, (None, a, b)) == before)

# One host source may contain several explicitly identified tasks.
sid = 'shared-host'
for wid, label in [(a, 'ALPHA'), (b, 'BETA')]:
    hook(work, sid, 'user-prompt', wid, prompt=label + ' original instruction')
    path = work / (label + '.txt')
    path.write_text(label + '\n')
    hook(work, sid, 'post-tool', wid, tool_name='Edit', tool_input={'file_path': str(path)})
check('same_source_prompts_are_task_scoped', prompts(work, a) == ['ALPHA original instruction']
      and prompts(work, b) == ['BETA original instruction'])
mh, _, reply = mcp(work, 'memory_start', work_id=b, history={'kind': 'prompt', 'last': 10})
check('mcp_history_matches_cli_selected_task', not rejected(reply)
      and mh.get('work_id') == b and mh.get('entries') == history(work, b, 'prompt').get('entries'))
mixed_before = pointers(work, (None, a, b))
rc, refusal = call(work, ['memory', 'save', '--auto', '--session', sid])
check('mixed_source_auto_cannot_guess_default', rc != 0
      and 'task_selection_required' in json.dumps(refusal)
      and pointers(work, (None, a, b)) == mixed_before)
rc, auto_a = call(work, ['memory', 'save', '--auto', '--session', sid], wid=a)
stage_a = stage(work, a)
check('auto_a_folds_only_its_source_slice', rc == 0
      and 'ALPHA.txt' in stage_a and 'BETA.txt' not in stage_a
      and capsule(start(work, b)) == mixed_before[2])
a_after = capsule(start(work, a))
rc, auto_b = call(work, ['memory', 'save', '--auto', '--session', sid], wid=b)
stage_b = stage(work, b)
check('auto_b_still_has_unconsumed_source_slice', rc == 0
      and 'BETA.txt' in stage_b and 'ALPHA.txt' not in stage_b
      and capsule(start(work, a)) == a_after and capsule(start(work)) == mixed_before[0])
hook(work, 'unknown-host', 'user-prompt', unknown, prompt='UNASSIGNED must not enter ALPHA')
rc, refusal = call(work, ['memory', 'save', '--auto', '--session', 'unknown-host'], wid=a)
check('unknown_source_identity_cannot_be_claimed_by_known_task', rc != 0
      and capsule(start(work, a)) == a_after and 'UNASSIGNED' not in json.dumps(history(work, a).get('entries')))

# Source lifecycle metadata must not enter another task's process counts.
scope_world = workspace('report-scope')
call(scope_world, ['memory', 'save'], fields('DEFAULT'))
scope_a = call(scope_world, ['start', '--new-task'])[1]['work_id']
scope_b = call(scope_world, ['start', '--new-task'])[1]['work_id']
for sid in ('b-old', 'b-next'):
    hook(scope_world, sid, 'session-start', scope_b, source='startup')


def process_counts(wid=None):
    return call(scope_world, ['memory', 'report'], wid=wid)[1]['process']


pa, pb, pd = process_counts(scope_a), process_counts(scope_b), process_counts()
check('other_task_killed_sources_excluded', pa['sessions'] == pd['sessions'] == 0
      and pa['killed_sessions'] == pd['killed_sessions'] == 0)
check('own_task_killed_source_counted', pb['sessions'] == 2 and pb['killed_sessions'] == 1)
for wid in (scope_a, scope_b):
    hook(scope_world, 'mixed-report', 'user-prompt', wid, prompt='shared source')
pa, pb, pd = process_counts(scope_a), process_counts(scope_b), process_counts()
check('mixed_source_counted_once_per_task', pa['sessions'] == 1 and pb['sessions'] == 3
      and pa['killed_sessions'] == 0 and pb['killed_sessions'] == 1)
check('mixed_source_not_default', pd['sessions'] == pd['killed_sessions'] == 0)
hook(scope_world, 'legacy-empty', 'session-start', source='startup')
pa, pb, pd = process_counts(scope_a), process_counts(scope_b), process_counts()
check('empty_legacy_source_default_only', pd['sessions'] == 1 and pd['killed_sessions'] == 0
      and pa['sessions'] == 1 and pb['sessions'] == 3)

# Shared world does not mean shared task: a later edit must ask A to review.
shared = workspace('shared-file')
(shared / 'f').write_text('shared draft before either save\n')
_, one = call(shared, ['start', '--new-task'])
_, two = call(shared, ['start', '--new-task'])
x, y = one['work_id'], two['work_id']
call(shared, ['memory', 'save'], fields('FIRST'), x)
call(shared, ['memory', 'save'], fields('SECOND'), y)
x_before = capsule(start(shared, x))
(shared / 'f').write_text('changed by SECOND\n')
call(shared, ['memory', 'save', '--merge'], {'stage_note': 'SECOND edited f'}, y)
view, raw, _ = mcp(shared, 'memory_start', work_id=x)
changes = view.get('other_task_changes', [])
check('overlapping_file_change_is_visible_for_review', any(
    c.get('work_id') == y and c.get('path') == 'f' and c.get('status') == 'needs_review'
    and c.get('capsule_sha256') == capsule(start(shared, y))
    and c.get('saved_sha256') and c.get('selected_sha256')
    and c['saved_sha256'] != c['selected_sha256'] for c in changes)
    and 'review:' in json.dumps(raw).lower() and capsule(view) == x_before)

# Explicit close cannot silently register a replacement under the same ID.
closed_before = pointers(work, (None, a, b))
rc, denied = call(work, ['memory', 'close'], wid=a)
check('close_open_obligations_requires_carry_over', rc != 0
      and denied.get('reason') == 'close_needs_carry_over' and capsule(start(work, a)) == closed_before[1])
rc, closed = call(work, ['memory', 'close', '--carry-over'], wid=a)
check('explicit_close_preserves_identity', rc == 0 and closed.get('work_id') == a)
closed_sha = capsule(start(work, a))
closed_view, rendered, projection_reply = mcp(work, 'memory_start', work_id=a)
closed_text = '\n'.join(c['text'] for c in rendered.get('content', []) if c.get('type') == 'text')
human_closed = subprocess.run([cli, '--lang', 'en', '--work-id', a, 'start'], cwd=work, text=True,
                              capture_output=True, timeout=25)
record(dict(args=['--lang', 'en', '--work-id', a, 'start'], exit_code=human_closed.returncode,
            stdout=human_closed.stdout, stderr=human_closed.stderr))
check('closed_task_has_rendered_mcp_and_explicit_cli_projection', not rejected(projection_reply)
      and closed_view.get('mode') == 'closed' and closed_view.get('work_id') == a
      and capsule(closed_view) == closed_sha and '## Selected task is closed' in closed_text
      and '- mode: closed' in closed_text and 'projection_input_invalid' not in json.dumps(projection_reply)
      and human_closed.returncode == 0 and a in human_closed.stdout
      and 'Mode: closed' in human_closed.stdout and 'Mode: fresh' not in human_closed.stdout)
rc, refused = call(work, ['memory', 'save', '--merge'], {'stage_note': 'MUST NOT REOPEN'}, a)
check('closed_task_cli_save_refused', rc != 0 and refused.get('reason') == 'work_closed')
_, _, reply = mcp(work, 'memory_save', work_id=a, stage_note='MUST NOT REOPEN')
check('closed_task_mcp_save_refused', rejected(reply) and 'work_closed' in json.dumps(reply))
check('close_and_refused_reopen_do_not_move_other_tasks', pointers(work, (None, a, b))
      == [closed_before[0], closed_sha, closed_before[2]])

# The same public selection contract also applies to a non-Git dataset basis.
dataset = box / 'dataset'
dataset.mkdir()
(dataset / 'f').write_text('id,label\n1,pos\n')
(dataset / 'cord-basis.json').write_text(json.dumps({
    'kind': 'cord-dataset-manifest', 'dataset_id': 'explicit-task-fixture',
    'version': '1', 'schema_version': 'labels-v1', 'files': [{
        'path': 'f', 'sha256': 'sha256:' + hashlib.sha256((dataset / 'f').read_bytes()).hexdigest()}]}))
call(dataset, ['memory', 'save'], fields('DATASET DEFAULT'))
ds_default = capsule(start(dataset))
_, dx = call(dataset, ['start', '--new-task'])
dy, _, _ = mcp(dataset, 'memory_start', new_task=True)
u, v = dx.get('work_id'), dy.get('work_id')
assert u and v, (dx, dy)
rc, _ = call(dataset, ['memory', 'save'], fields('DATASET ALPHA'), u)
_, _, ds_reply = mcp(dataset, 'memory_save', work_id=v, fields=fields('DATASET BETA'))
du, dv = start(dataset, u), start(dataset, v)
check('dataset_two_tasks_create_save_and_resume_independently', rc == 0 and not rejected(ds_reply) and bool(ds_default)
      and u != v and 'DATASET ALPHA whole goal' in summary(du)
      and 'DATASET BETA whole goal' in summary(dv) and capsule(du) != capsule(dv))
call(dataset, ['memory', 'save', '--merge'], {'stage_note': 'DATASET ALPHA later'}, u)
check('dataset_explicit_update_leaves_other_task_and_default', 'DATASET ALPHA later' in stage(dataset, u)
      and capsule(start(dataset, v)) == capsule(dv) and capsule(start(dataset)) == ds_default)
# R4 uses the same installed CLI/MCP fixture; all new reads start new processes.
def r4_cap(world, wid):
    rc, shown = call(world, ['memory', 'show', capsule(start(world, wid))])
    assert rc == 0 and shown.get('result') == 'pass', shown
    return shown['capsule']


def r4_operation(world, parent, kind, children=(), expected=None, transport='cli'):
    operation = dict(kind=kind, expected_parent=expected or capsule(start(world, parent)))
    if kind == 'join':
        operation['children'] = [dict(work_id=child, capsule_sha256=capsule(start(world, child)))
                                 for child in children]
    if transport == 'mcp':
        value, _, reply = mcp(world, 'memory_save', work_id=parent, task_operation=operation)
        return int(rejected(reply)), value
    return call(world, ['memory', kind], operation, parent)


def r4_seed(name, obligations, workflow=False):
    world = workspace(name)
    if workflow:
        (world / '.cord').mkdir()
        command = 'test "$(cat f)" = shared || test "$(cat f)" = repaired'
        (world / '.cord/verify.json').write_text(json.dumps({'commands': {
            'review': command, 'final': '(' + command + ') && : final'}}))
        subprocess.run(['git', 'add', '.'], cwd=world, check=True)
        subprocess.run(['git', 'commit', '-qm', 'declared whole-task checks'], cwd=world, check=True)
        (world / 'f').write_text('shared\n')
    parent = call(world, ['start', '--new-task'])[1]['work_id']
    data = dict(fields(name), unresolved=obligations)
    if workflow:
        data.update(phase='work', workflow_spec='final-task/v0')
    rc, saved = call(world, ['memory', 'save'], data, parent)
    assert rc == 0 and saved.get('result') == 'pass', saved
    return world, parent


def r4_children(world, parent):
    children = []
    for transport in ('cli', 'mcp'):
        rc, saved = r4_operation(world, parent, 'fork', transport=transport)
        assert rc == 0 and saved.get('result', saved.get('status')) == 'pass', saved
        children.append(saved['work_id'])
    return children


def r4_done(world, wid, indices):
    return call(world, ['memory', 'save', '--merge'], {'unresolved_done': [
        {'index': index, 'evidence': {'locator': 'f', 'note': 'current parent validation'}}
        for index in indices]}, wid)


def r4_finish(world, wid):
    value, _, reply = mcp(world, 'memory_save', work_id=wid,
                          stage_note='request completion under current evidence', phase='finish')
    assert not rejected(reply), reply  # Saving a phase attempt is not phase admission.
    return value


rw, parent = r4_seed('r4-main', ['P1', 'P2', 'P3', 'P4'], workflow=True)
parent_base = capsule(start(rw, parent))
parent_fields = r4_cap(rw, parent)['fields']
children = r4_children(rw, parent)
child_bases = pointers(rw, children)
check('r4_01_two_public_forks_inherit_without_moving_parent', len(set(children)) == 2
      and capsule(start(rw, parent)) == parent_base and all(
          all(r4_cap(rw, child)['fields'][key] == parent_fields[key]
              for key in ('objective', 'constraints', 'unresolved')) for child in children))
procs = [subprocess.Popen(args_for(['memory', 'save', '--merge'], child), cwd=rw,
                         text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
         for child in children]
for proc, label in zip(procs, ('CA', 'CB')):
    proc.stdin.write(json.dumps({'stage_note': label, 'unresolved_add': [label]}))
    proc.stdin.close(); proc.stdin = None
outputs = [proc.communicate(timeout=25) for proc in procs]
record(dict(r4_parallel=[dict(work_id=wid, input={'stage_note': label, 'unresolved_add': [label]},
                             exit_code=proc.returncode, stdout=out, stderr=err)
                        for wid, label, proc, (out, err) in zip(children, ('CA', 'CB'), procs, outputs)]))
check('r4_02_parallel_children_resume_independently', all(proc.returncode == 0 for proc in procs)
      and capsule(start(rw, parent)) == parent_base and all(
          r4_cap(rw, child)['fields']['unresolved']['value'] == ['P1', 'P2', 'P3', 'P4', label]
          for child, label in zip(children, ('CA', 'CB'))))
for child in children:
    for ident in ('review', 'final'):
        receipt, _, reply = mcp(rw, 'verify', work_id=child, id=ident, fresh=True, timeout_s=5)
        assert not rejected(reply) and receipt.get('result') == 'pass', receipt
blocked = r4_finish(rw, parent)
check('r4_05_ordinary_incomplete_parent_cannot_finish',
      blocked.get('workflow', {}).get('refused') is not None and start(rw, parent).get('mode') == 'resume')
# Change actual tracked source after child receipts, and attribute the overlapping edit.
(rw / 'f').write_text('regressed\n')
hook(rw, 'r4-child-edit', 'post-tool', children[1], tool_name='Edit', tool_input={'file_path': str(rw / 'f')})
call(rw, ['memory', 'save', '--merge'], {'stage_note': 'child changed shared source'}, children[1])
check('r4_06_shared_source_change_visible', any(change.get('work_id') == children[1]
      and change.get('path') == 'f' and change.get('status') == 'needs_review'
      for change in start(rw, parent).get('other_task_changes', [])))
receipt, _, _ = mcp(rw, 'verify', work_id=parent, id='final', fresh=True, timeout_s=5)
blocked = r4_finish(rw, parent)
check('r4_06_current_failure_cannot_borrow_old_child_pass', receipt.get('result') == 'fail'
      and receipt.get('exit_code') == 1 and receipt.get('recording', {}).get('work_id') == parent
      and blocked.get('workflow', {}).get('refused') == 'phase_blocked'
      and 'required_verification:final:verification_failed' in blocked.get('workflow', {}).get('blocking', []))
(rw / 'f').write_text('repaired\n')
receipt, _, reply = mcp(rw, 'verify', work_id=parent, id='review', fresh=True, timeout_s=5)
assert not rejected(reply) and receipt.get('result') == 'pass', receipt
assert r4_done(rw, parent, [0, 1])[0] == 0
for child in children:
    rc, carried = call(rw, ['memory', 'close', '--carry-over'], wid=child)
    check('r4_03_child_handoff_is_not_objective_success_' + child, rc == 0
          and r4_cap(rw, child).get('closed', {}).get('carry_over') is True
          and len(r4_cap(rw, child)['fields']['unresolved']['value']) == 5)
child_results = pointers(rw, children)
join_base = capsule(start(rw, parent))
rc, joined = r4_operation(rw, parent, 'join', children)
assert rc == 0, joined
join_sha = capsule(start(rw, parent))
expected_open = ['P3', 'P4', f'[{children[0]}] CA', f'[{children[1]}] CB']
check('r4_03_six_obligations_accounted_without_reviving_parent_closures',
      r4_cap(rw, parent)['fields']['unresolved']['value'] == expected_open)
join_lineage = r4_cap(rw, parent)['lineage']
check('r4_03_obligation_sources_trace_to_public_originals', join_lineage['kind'] == 'join'
      and join_lineage['parent_capsule_sha256'] == join_base
      and join_lineage['children'] == [dict(work_id=c, capsule_sha256=sha)
                                     for c, sha in zip(children, child_results)]
      and all(call(rw, ['memory', 'show', sha])[1]['capsule']['lineage']['parent_capsule_sha256']
              == parent_base for sha in child_bases))
rc, repeated = r4_operation(rw, parent, 'join', children, expected=join_base, transport='mcp')
check('r4_04_exact_retry_is_not_a_second_join', rc == 0 and repeated.get('already_joined') is True
      and capsule(start(rw, parent)) == join_sha and r4_cap(rw, parent)['fields']['unresolved']['value'] == expected_open)
blocked = r4_finish(rw, parent)
check('r4_05_joined_open_responsibilities_prevent_parent_finish',
      blocked.get('workflow', {}).get('refused') == 'phase_blocked'
      and 'unresolved_not_empty_use_carry_over' in blocked.get('workflow', {}).get('blocking', []))
assert r4_done(rw, parent, list(range(4)))[0] == 0
blocked = r4_finish(rw, parent)
check('r4_05_parent_still_requires_current_final',
      blocked.get('workflow', {}).get('refused') == 'phase_blocked'
      and any(item.startswith('required_verification:final:')
              for item in blocked.get('workflow', {}).get('blocking', [])))
for ident in ('review', 'final'):
    receipt, _, reply = mcp(rw, 'verify', work_id=parent, id=ident, fresh=True, timeout_s=5)
    assert not rejected(reply) and receipt.get('result') == 'pass', receipt
finished = r4_finish(rw, parent)
check('r4_05_current_parent_evidence_allows_real_finish_and_reconnect',
      finished.get('workflow', {}).get('terminal') is True and start(rw, parent).get('mode') == 'closed')
views = [start(rw, wid) for wid in (parent, *children)]
check('r4_09_three_identities_survive_new_connections', all(
    view.get('work_id') == wid and capsule(view) for wid, view in zip((parent, *children), views)))
rc, gc = call(rw, ['memory', 'gc', '--dry-run'])
reachable = set(gc.get('active_reachable', []) + gc.get('retained_reachable', []))
check('r4_09_all_join_parents_remain_reachable', rc == 0
      and {parent_base, join_base, join_sha, *child_bases, *child_results}.issubset(reachable))
check('r4_09_parent_report_readable', call(rw, ['memory', 'report'], wid=parent)[1].get('work_id') == parent)
for label, action in [('save', ['memory', 'save', '--merge']), ('fork', ['memory', 'fork'])]:
    payload = {'stage_note': 'must not reopen'} if label == 'save' else dict(kind='fork', expected_parent=child_results[0])
    before = pointers(rw, (parent, *children))
    rc, _ = call(rw, action, payload, children[0])
    check('r4_05_closed_parent_child_' + label + '_refused', rc != 0 and pointers(rw, (parent, *children)) == before)

# The parent is otherwise eligible: isolate the child return gate from missing evidence/obligations.
gw, gp = r4_seed('r4-child-return-gate', [], workflow=True)
gc = r4_operation(gw, gp, 'fork')[1]['work_id']
for ident in ('review', 'final'):
    receipt, _, reply = mcp(gw, 'verify', work_id=gp, id=ident, fresh=True, timeout_s=5)
    assert not rejected(reply) and receipt.get('result') == 'pass', receipt
for label in ('open', 'closed_but_unjoined'):
    blocked = r4_finish(gw, gp)
    check('r4_05_qualified_parent_rejects_child_' + label,
          blocked.get('workflow', {}).get('refused') == 'child_tasks_not_returned'
          and blocked.get('workflow', {}).get('blocking') == ['child_not_returned:' + gc]
          and r4_cap(gw, gp)['fields']['unresolved']['value'] == []
          and start(gw, gp).get('mode') == 'resume')
    if label == 'open':
        assert call(gw, ['memory', 'close', '--carry-over'], wid=gc)[0] == 0
assert r4_operation(gw, gp, 'join', [gc])[0] == 0
check('r4_05_return_and_current_join_release_parent',
      r4_finish(gw, gp).get('workflow', {}).get('terminal') is True
      and start(gw, gp).get('mode') == 'closed')

# Independent negative fixtures cannot mutate the completed main chain.
nw, np = r4_seed('r4-refusals', ['retained'])
nc = r4_children(nw, np)
for child, changes in zip(nc, ({'objective': 'conflicting goal'}, {'constraints': ['different constraint']})):
    call(nw, ['memory', 'save', '--merge'], changes, child)
    call(nw, ['memory', 'close', '--carry-over'], wid=child)
    before = pointers(nw, (np, *nc))
    rc, denied = r4_operation(nw, np, 'join', [child])
    check('r4_04_changed_child_fields_refuse_' + child, rc != 0
          and 'conflict' in json.dumps(denied) and pointers(nw, (np, *nc)) == before)
foreign = call(nw, ['start', '--new-task'])[1]['work_id']
call(nw, ['memory', 'save'], fields('foreign'), foreign)
foreign_child = r4_operation(nw, foreign, 'fork')[1]['work_id']
call(nw, ['memory', 'close', '--carry-over'], wid=foreign_child)
for label, child, digest in [('unknown', unknown, 'sha256:' + 'a' * 64),
                             ('foreign', foreign_child, capsule(start(nw, foreign_child)))]:
    before = pointers(nw, (np, *nc, foreign, foreign_child))
    rc, denied = call(nw, ['memory', 'join'], dict(kind='join', expected_parent=before[0],
                     children=[dict(work_id=child, capsule_sha256=digest)]), np)
    check('r4_07_' + label + '_refused_without_selection_change', rc != 0
          and pointers(nw, (np, *nc, foreign, foreign_child)) == before)
mw, mp = r4_seed('r4-missing-parent', ['preserve'])
mc = r4_children(mw, mp)
for child in mc:
    call(mw, ['memory', 'close', '--carry-over'], wid=child)
missing_sha = capsule(start(mw, mp))
missing_path = Path(call(mw, ['memory', 'show', missing_sha])[1]['capsule_path'])
old_bytes = missing_path.read_bytes()
held = missing_path.with_name('held-for-r4-test')
op = dict(kind='join', expected_parent=missing_sha,
          children=[dict(work_id=c, capsule_sha256=capsule(start(mw, c))) for c in mc])
before = pointers(mw, (mp, *mc))
missing_path.rename(held)
try:
    rc, denied = call(mw, ['memory', 'join'], op, mp)
finally:
    held.rename(missing_path)
check('r4_07_missing_parent_refuses_and_keeps_originals', rc != 0
      and missing_path.read_bytes() == old_bytes and pointers(mw, (mp, *mc)) == before)
check('r4_07_refusals_remain_queryable', bool(history(nw, np, 'refusal').get('entries')))
old_parent = capsule(start(mw, mp))
call(mw, ['memory', 'save', '--merge'], {'stage_note': 'another parent save won'}, mp)
before = pointers(mw, (mp, *mc))
rc, denied = r4_operation(mw, mp, 'join', mc, expected=old_parent)
check('r4_08_stale_parent_cas_preserves_every_selection', rc != 0
      and 'conflict' in json.dumps(denied) and pointers(mw, (mp, *mc)) == before)

# Consumed responsibility is not revived by a new child snapshot; ambiguous reopening is refused.
tw, tp = r4_seed('r4-consumed-obligations', [])
tc = r4_operation(tw, tp, 'fork')[1]['work_id']
assert call(tw, ['memory', 'save', '--merge'], {'unresolved_add': ['X']}, tc)[0] == 0
assert r4_operation(tw, tp, 'join', [tc])[0] == 0
check('r4_04_open_child_can_return_an_increment',
      r4_cap(tw, tp)['fields']['unresolved']['value'] == [f'[{tc}] X'])
proof = {'locator': 'f', 'sha256': 'sha256:' + hashlib.sha256((tw / 'f').read_bytes()).hexdigest(),
         'note': 'current fixture source at explicit obligation closure'}
assert call(tw, ['memory', 'save', '--merge'], {'unresolved_done': [
    {'index': 0, 'evidence': proof}]}, tp)[0] == 0
assert call(tw, ['memory', 'save', '--merge'], {'stage_note': 'same obligations'}, tc)[0] == 0
rc, returned = r4_operation(tw, tp, 'join', [tc])
check('r4_04_stage_only_child_join_does_not_revive_parent_closure', rc == 0
      and r4_cap(tw, tp)['fields']['unresolved']['value'] == [])
assert call(tw, ['memory', 'save', '--merge'], {'unresolved_add': ['Y']}, tc)[0] == 0
rc, returned = r4_operation(tw, tp, 'join', [tc])
check('r4_04_later_new_obligation_is_imported', rc == 0
      and r4_cap(tw, tp)['fields']['unresolved']['value'] == [f'[{tc}] Y'])
assert call(tw, ['memory', 'save', '--merge'], {'unresolved_done': [
    {'index': 0, 'evidence': proof}]}, tc)[0] == 0
assert call(tw, ['memory', 'save', '--merge'], {'unresolved_add': ['X']}, tc)[0] == 0
before = pointers(tw, (tp, tc))
rc, denied = r4_operation(tw, tp, 'join', [tc])
check('r4_04_reopened_consumed_obligation_requires_parent_decision', rc != 0
      and 'child_obligation_reopened_requires_parent_decision' in json.dumps(denied)
      and pointers(tw, (tp, tc)) == before
      and r4_cap(tw, tp)['fields']['unresolved']['value'] == [f'[{tc}] Y'])

cw, cp = r4_seed('r4-capacity', [f'O{i}' for i in range(31)])
cc = r4_children(cw, cp)
for child in cc:
    call(cw, ['memory', 'save', '--merge'], {'unresolved_add': ['same text, distinct responsibility']}, child)
    call(cw, ['memory', 'close', '--carry-over'], wid=child)
before = pointers(cw, (cp, *cc))
rc, overflow = r4_operation(cw, cp, 'join', cc)
check('r4_10_distinct_children_do_not_dedupe_or_truncate_33_obligations', rc != 0
      and 'overflow' in json.dumps(overflow) and pointers(cw, (cp, *cc)) == before
      and len(r4_cap(cw, cp)['fields']['unresolved']['value']) == 31
      and all(len(r4_cap(cw, child)['fields']['unresolved']['value']) == 32 for child in cc))
legacy = call(cw, ['memory', 'save'], fields('R4 DEFAULT'))[1]
call(cw, ['memory', 'save', '--merge'], {'stage_note': 'ordinary single-parent resume'})
legacy_cap = r4_cap(cw, None)
check('r4_10_default_single_parent_resume_unchanged', legacy_cap['lineage']['kind'] == 'resume'
      and legacy['capsule_sha256'] in json.dumps(legacy_cap['lineage']) and pointers(cw, (cp, *cc)) == before)

(box / 'calls.json').write_text(json.dumps(calls, indent=2))
print(f'summary pass={sum(ok for _, ok in checks)} failed={sum(not ok for _, ok in checks)}')
raise SystemExit(any(not ok for _, ok in checks))
