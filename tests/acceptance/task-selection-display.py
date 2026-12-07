"""W2 task selection display: public CLI/MCP/hook contracts only."""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

box = Path(sys.argv[1])
cli = str(box / 'prefix/bin/cord-plg')
checks = []
ID = re.compile(r'^work-[0-9a-f]{32}$')


def check(name, ok, detail=''):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or not detail else ' -- ' + str(detail)[:400]))


def run(args, cwd, payload=None, env=None):
    e = dict(os.environ)
    e.update(env or {})
    p = subprocess.run([cli, *args], cwd=cwd, text=True, capture_output=True, env=e,
                       input=None if payload is None else json.dumps(payload), timeout=60)
    return p


def js(args, cwd, payload=None, env=None):
    p = run(['--json', *args], cwd, payload, env)
    try:
        return json.loads(p.stdout)
    except Exception:
        return {'_stdout': p.stdout, '_stderr': p.stderr, '_rc': p.returncode}


def text(args, cwd, env=None):
    return run(args, cwd, None, env).stdout


def mcp(cwd, calls, env=None):
    """calls: list of (name, arguments). Returns list of results (one per call)."""
    msgs = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'}),
            dict(jsonrpc='2.0', method='notifications/initialized')]
    for i, (name, arguments) in enumerate(calls, start=1):
        msgs.append(dict(jsonrpc='2.0', id=i, method='tools/call', params={'name': name, 'arguments': arguments}))
    e = dict(os.environ)
    e.update(env or {})
    p = subprocess.run([cli, 'mcp'], cwd=cwd, text=True, capture_output=True, env=e,
                       input=''.join(json.dumps(m) + '\n' for m in msgs), timeout=90)
    replies = {}
    for line in p.stdout.splitlines():
        try:
            o = json.loads(line)
        except Exception:
            continue
        if 'id' in o:
            replies[o['id']] = o
    return [replies.get(i, {}).get('result', {'_missing': True, '_error': replies.get(i, {}).get('error')}) for i in range(1, len(calls) + 1)]


def workspace(name):
    return workspace_at(box / name)


def workspace_at(work):
    work.mkdir(parents=True)
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=work, check=True)
    (work / 'f').write_text('base\n')
    subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)
    return work


def fields(label, n_unresolved=1, size=0):
    items = [label + ' obligation ' + str(i) + (' ' + 'x' * size if size else '') for i in range(n_unresolved)]
    return dict(objective=label + ' whole goal', constraints=[label + ' constraint'],
                stage=label + ' stage', unresolved=items,
                evidenceRefs=[{'locator': 'f'}], next=label + ' next')


W = workspace('w')
N = box / 'n'
N.mkdir()

# 1. nothing saved yet
s0 = js(['start'], W)
check('fresh_start_names_no_task_yet', s0.get('result') == 'ready' and s0.get('task', {}).get('selection') == 'none'
      and s0['task'].get('work_id') is None, s0.get('task'))
t0 = text(['start', '--agent'], W)
check('fresh_text_says_none_yet', '- task: none yet' in t0, t0[:300])

# 2. default task after a save
sv = js(['memory', 'save'], W, fields('A'))
check('save_lands', sv.get('result') == 'pass', sv)
s1 = js(['start'], W)
task = s1.get('task', {})
default_id = task.get('work_id') or ''
check('default_task_has_canonical_id', task.get('selection') == 'default' and ID.match(default_id) is not None, task)
check('default_task_names_next_provenance_declared', task.get('next_provenance') == 'declared', task)
check('default_task_names_its_capsule_and_save_time',
      task.get('capsule_sha256') == s1.get('continuation', {}).get('capsule_sha256')
      and re.match(r'^\d{4}-\d{2}-\d{2} \d{2}:\d{2}Z$', task.get('saved', '') or '') is not None, task)
check('default_task_not_bound_from_cli', task.get('binding') == 'none', task)
t1 = text(['start', '--agent'], W)
check('text_names_default_task', f'- task: {default_id} (default)' in t1, t1[:600])
check('text_names_next_declared', f"- next: declared in this save · saved {task['saved']}" in t1
      and f"- capsule_sha256: {task['capsule_sha256']}" in t1
      and '· capsule sha256:' not in t1, t1[:800])
check('text_says_next_is_not_authorization', 'not a new user authorization' in t1, t1[:800])
check('text_offers_new_task_for_other_work', '## Other work here' in t1 and '--new-task' in t1, t1)
h1 = text(['start', '--hook'], W)
check('hook_text_has_the_same_task_line', f'- task: {default_id} (default)' in h1, h1[:600])

# 3. a merge save that does not touch next: inherited
mg = js(['memory', 'save', '--merge'], W, {'stage_note': 'only a note'})
check('merge_save_lands', mg.get('result') == 'pass', mg)
s2 = js(['start'], W)
check('inherited_next_is_named_inherited', s2.get('task', {}).get('next_provenance') == 'inherited', s2.get('task'))
check('default_id_stable_across_saves', s2['task'].get('work_id') == default_id, (s2['task'], default_id))
t2 = text(['start', '--agent'], W)
check('text_names_next_inherited', '- next: inherited from an earlier save' in t2, t2[:800])

# 4. explicit task: distinct id, binding by process
nt = js(['start', '--new-task'], W)
xid = nt.get('work_id') or ''
check('new_task_returns_id', ID.match(xid) is not None and xid != default_id, nt)
sx = js(['start', '--work-id', xid], W)
check('explicit_start_names_explicit_selection', sx.get('task', {}).get('selection') == 'explicit'
      and sx['task'].get('work_id') == xid and sx['task'].get('binding') == 'none', sx.get('task'))
sxb = js(['start'], W, env={'CORD_PLG_WORK_ID': xid})
check('process_binding_is_named', sxb.get('task', {}).get('binding') == 'process' and sxb['task'].get('work_id') == xid, sxb.get('task'))
txb = text(['start', '--agent'], W, env={'CORD_PLG_WORK_ID': xid})
check('text_names_explicit_bound_process', f'- task: {xid} (explicit, bound to this process)' in txb, txb[:600])
check('explicit_text_has_no_new_task_help', '## Other work here' not in txb, txb)
s3 = js(['start'], W)
check('default_unchanged_by_explicit_task', s3.get('task', {}).get('work_id') == default_id and s3['task'].get('selection') == 'default', s3.get('task'))

# 5. outside any workspace: where saved work is
n0 = js(['start'], N)
rows = n0.get('workspaces_recent')
check('non_git_json_fails_with_recent_list', n0.get('result') == 'failed' and n0.get('reason_class') == 'workspace_not_git'
      and isinstance(rows, list) and n0.get('scan_complete') is True, n0)
check('recent_list_names_the_workspace_and_both_tasks',
      isinstance(rows, list) and any(r.get('workspace') == str(W) and r.get('work_id') is None for r in rows)
      and any(r.get('work_id') == xid for r in rows), rows)
check('recent_list_is_bounded_and_ordered',
      isinstance(rows, list) and len(rows) <= 5 and [r['saved'] for r in rows] == sorted((r['saved'] for r in rows), reverse=True)
      and all(set(r) >= {'workspace', 'work_id', 'branch', 'summary', 'saved', 'path_exists', 'state'} for r in rows)
      and all(r['state'] in ('open', 'closed', 'unknown') and r['path_exists'] is True for r in rows), rows)
nh = text(['start', '--hook'], N)
check('non_git_hook_is_not_silent', 'nothing was loaded' in nh and 'Saved work elsewhere' in nh and str(W) in nh, nh[:600])
check('non_git_hook_says_scan_complete', 'scan complete' in nh, nh[:300])
na = text(['start', '--agent'], N)
check('non_git_agent_text_lists_saved_work', 'Saved work elsewhere' in na and str(W) in na and 'workspace_not_git' in na, na[:800])
check('non_git_text_is_bounded', len(nh.encode()) < 2600, len(nh.encode()))
r0 = js(['start'], '/')
check('root_lists_nothing', 'workspaces_recent' not in r0, r0)

# 6. a bound process outside the workspace starts its task there
nb = js(['start'], N, env={'CORD_PLG_WORK_ID': xid})
check('bound_process_outside_starts_its_task', nb.get('result') == 'ready' and nb.get('workspace') == str(W)
      and nb.get('task', {}).get('work_id') == xid and nb['task'].get('binding') == 'process', nb)
nbt = text(['start', '--hook'], N, env={'CORD_PLG_WORK_ID': xid})
check('bound_hook_outside_shows_the_task_not_the_list', f'- task: {xid} (explicit, bound to this process)' in nbt and 'Saved work elsewhere' not in nbt, nbt[:600])
nu = js(['start'], N, env={'CORD_PLG_WORK_ID': 'work-' + '0' * 32})
check('unknown_bound_id_outside_still_fails_honestly', nu.get('result') == 'failed' and nu.get('reason_class') == 'workspace_not_git', nu)

# 7. MCP full: bound to the connection; the entrance it offers is the one that works
full = mcp(W, [('memory_start', {'workspace': str(W)}),
               ('memory_start', {'workspace': str(W), 'new_task': True})])
st = full[0].get('structuredContent', {})
check('mcp_full_task_bound_to_connection', st.get('task', {}).get('selection') == 'default' and st['task'].get('binding') == 'connection'
      and st['task'].get('work_id') == default_id, st.get('task'))
view = st.get('agent_view', {}).get('text', '')
check('mcp_full_text_says_bound_to_connection', f'- task: {default_id} (default, bound to this connection)' in view, view[:600])
check('mcp_full_help_names_a_separate_connection', 'separate connection' in view and 'does not switch' in view, view)
check('bound_connection_refuses_new_task_as_before', full[1].get('isError') is True
      and 'task_context_binding_conflict' in json.dumps(full[1]), full[1])
# the offered route: create by CLI, select on a fresh connection as its first call
nt2 = js(['start', '--new-task'], W)
yid = nt2.get('work_id') or ''
sel = mcp(W, [('memory_start', {'workspace': str(W), 'work_id': yid}),
              ('memory_save', {'workspace': str(W), 'stage_note': 'on the other task', 'next': 'y next'})])
sts = sel[0].get('structuredContent', {})
check('offered_route_selects_the_other_task', sts.get('task', {}).get('selection') == 'explicit' and sts['task'].get('work_id') == yid
      and sts['task'].get('binding') == 'connection' and sel[1].get('structuredContent', {}).get('result') == 'pass', (sts.get('task'), sel[1]))
s4 = js(['start'], W)
check('default_task_untouched_by_other_connection', s4.get('task', {}).get('work_id') == default_id and s4.get('continuation', {}).get('capsule_sha256') == s3.get('continuation', {}).get('capsule_sha256'), (s4.get('task'), s4.get('continuation')))

# 8. MCP compact keeps the identity and the list
comp = mcp(W, [('memory_start', {'workspace': str(W)})], env={'CORD_PLG_MCP_DETAIL': 'compact'})
sc = comp[0].get('structuredContent', {})
check('mcp_compact_keeps_task', sc.get('task', {}).get('work_id') == default_id and sc['task'].get('binding') == 'connection', sc.get('task'))
check('mcp_compact_view_has_task_line', f'- task: {default_id} (default, bound to this connection)' in sc.get('view', ''), sc.get('view', '')[:600])
check('mcp_compact_text_equals_structured', json.loads(comp[0].get('content', [{}])[0].get('text', '{}')) == sc, comp[0])
outside_full = mcp(N, [('memory_start', {'workspace': str(N)})])
of = outside_full[0]
rows_f = of.get('structuredContent', {}).get('workspaces_recent')
check('mcp_full_outside_lists_saved_work', of.get('isError') is True and isinstance(rows_f, list) and any(r.get('workspace') == str(W) for r in rows_f), of)
outside_c = mcp(N, [('memory_start', {'workspace': str(N)})], env={'CORD_PLG_MCP_DETAIL': 'compact'})
oc = outside_c[0]
rows_c = oc.get('structuredContent', {}).get('workspaces_recent')
check('mcp_compact_outside_keeps_the_list', oc.get('isError') is True and isinstance(rows_c, list) and rows_c == rows_f
      and oc['structuredContent'].get('reason_class') == 'workspace_not_git', oc)

# 9. budget: identity stays in the header, the help is dropped first
big = js(['memory', 'save'], W, fields('B', n_unresolved=26, size=260))
check('big_save_lands', big.get('result') == 'pass', big)
tb = text(['start', '--agent'], W)
check('budget_keeps_task_identity', f'- task: {default_id} (default)' in tb and '- next: declared in this save' in tb, tb[:900])
check('budget_drops_help_before_obligations', '## Other work here' not in tb and 'Unresolved obligations' in tb and len(tb.encode()) <= 8192, (len(tb.encode()), '## Other work here' in tb))

# 10. codex #350 F1: a session binding routes only while its task is still
# selectable there; replaced (fresh) or closed, nothing is loaded in its name
# and nothing else is read instead; the binding is not swapped.
W2 = workspace('w2')
check('f1_task_a_lands', js(['memory', 'save'], W2, fields('ALPHA')).get('result') == 'pass')
hb = dict(session_id='bound-host-f1', cwd=str(W2), hook_event_name='SessionStart')
run(['hook', 'session-start'], W2, hb)
run(['hook', 'user-prompt'], W2, dict(hb, hook_event_name='UserPromptSubmit', prompt='ALPHA instruction'))
out_payload = dict(hb, cwd=str(N))
ca = run(['start', '--hook'], N, out_payload)
check('bound_session_outside_resumes_its_task', ca.returncode == 0 and 'ALPHA whole goal' in ca.stdout
      and str(W2) in ca.stdout and 'Saved work elsewhere' not in ca.stdout, (ca.returncode, ca.stdout[:600]))
valid_inside = run(['start', '--hook'], W2, hb)
check('bound_session_inside_resumes_its_task', 'ALPHA whole goal' in valid_inside.stdout
      and 'task_binding_stale' not in valid_inside.stdout, valid_inside.stdout[:500])
other_git = run(['start', '--hook'], W, dict(hb, cwd=str(W)))
check('bound_start_in_other_git_still_reads_bound_task', 'ALPHA whole goal' in other_git.stdout
      and f'- workspace: {W2}' in other_git.stdout, other_git.stdout[:500])
js(['start', '--fresh'], W2)
check('f1_new_default_lands', js(['memory', 'save'], W2, fields('NEWDEFAULT')).get('result') == 'pass')
st = run(['start', '--hook'], N, out_payload)
t = st.stdout
check('stale_binding_outside_loads_nothing', st.returncode == 0 and 'NEWDEFAULT' not in t and 'ALPHA whole goal' not in t
      and 'task_binding_stale' in t and 'nothing was loaded' in t and 'Saved work elsewhere' not in t, (st.returncode, t[:800]))
check('stale_binding_names_task_workspace_and_way_out', '- binding: task work-' in t and str(W2) in t
      and 'cord-plg --json start' in t and '--work-id work-' not in t and 'human_action_required: true' in t, t[:800])
st2 = run(['start', '--hook'], N, out_payload)
check('stale_binding_is_not_replaced_by_the_new_default', 'task_binding_stale' in st2.stdout and 'NEWDEFAULT' not in st2.stdout, st2.stdout[:400])
# G1: the same stale session cannot escape validation by returning to Git.
binding_path = box / 'prefix/hook-state/bound-host-f1.json'
binding_before = json.loads(binding_path.read_text())['task_binding']
inside = run(['start', '--hook'], W2, hb)
check('stale_binding_inside_loads_nothing', 'task_binding_stale' in inside.stdout
      and 'NEWDEFAULT' not in inside.stdout and 'ALPHA whole goal' not in inside.stdout, inside.stdout[:800])
other_stale = run(['start', '--hook'], W, dict(hb, cwd=str(W)))
check('stale_binding_in_other_git_loads_nothing', 'task_binding_stale' in other_stale.stdout
      and 'ALPHA whole goal' not in other_stale.stdout and '- result: ready' not in other_stale.stdout, other_stale.stdout[:500])
again = run(['start', '--hook'], N, out_payload)
check('stale_binding_survives_round_trip_unchanged', 'task_binding_stale' in again.stdout
      and json.loads(binding_path.read_text())['task_binding'] == binding_before, again.stdout[:400])
# G2: execute the offered inspection command, rather than only matching text.
commands = re.findall(r'`(cord-plg --json start[^`]*)`', t)
check('stale_binding_offers_current_inspection_not_old_id', commands == ['cord-plg --json start']
      and 'new session' in t and 'does not restore the old task' in t, commands)
recovery = run(commands[0].split()[1:], W2) if commands else None
recovered = json.loads(recovery.stdout) if recovery else {}
check('stale_binding_inspection_command_works', recovered.get('result') == 'ready'
      and 'NEWDEFAULT' in json.dumps(recovered) and 'ALPHA whole goal' not in json.dumps(recovered), recovered.get('reason'))
new_host = run(['start', '--hook'], W2, dict(hb, session_id='new-host-after-fresh'))
check('new_host_can_read_current_default', 'NEWDEFAULT whole goal' in new_host.stdout
      and 'task_binding_stale' not in new_host.stdout, new_host.stdout[:500])
# The stale session remains refused even after inspecting with a new caller.
last = run(['start', '--hook'], W2, hb)
check('inspection_does_not_rebind_old_session', 'task_binding_stale' in last.stdout
      and json.loads(binding_path.read_text())['task_binding'] == binding_before, last.stdout[:400])
other = run(['start', '--hook'], N, dict(out_payload, session_id='unbound-host-f1'))
check('unbound_session_outside_still_gets_the_list', 'Saved work elsewhere' in other.stdout and 'task_binding_stale' not in other.stdout, other.stdout[:400])
sw = js(['start'], W2)
check('new_default_itself_is_untouched', sw.get('result') == 'ready' and sw.get('task', {}).get('selection') == 'default'
      and 'NEWDEFAULT' in json.dumps(sw.get('continuation', {})) + json.dumps(sw.get('summary', '')), sw.get('task'))


def pointer_of(work_id):
    """The selection pointer file whose capsule records this task."""
    root = box / 'prefix/workspace-checkpoints'
    pointers = list((root / 'selections/v1').glob('*/active.json'))
    pointers += list((root / 'repo-selections/v1').glob('*/*/active.json'))
    for ptr in pointers:
        cap = json.loads(Path(json.loads(ptr.read_text())['capsule_path']).read_text())
        if cap.get('work_id') == work_id:
            return ptr
    return None


def set_saved_time(ptr, when):
    """Give a saved record (pointer and the capsule it names) a file time."""
    os.utime(ptr, (when, when))
    os.utime(json.loads(ptr.read_text())['capsule_path'], (when, when))


# 11. codex #350 §九.3: same-minute saves keep their real order
pa, pb = pointer_of(xid), pointer_of(yid)
import time
base = (int(time.time()) // 60 - 120) * 60   # a past minute boundary
if pa and pb:
    set_saved_time(pa, base + 5)
    set_saved_time(pb, base + 50)
rows_t = js(['start'], N).get('workspaces_recent') or []
ids_t = [r.get('work_id') for r in rows_t]
check('same_minute_saves_keep_real_order', pa is not None and pb is not None and yid in ids_t and xid in ids_t
      and ids_t.index(yid) < ids_t.index(xid)
      and [r['saved'] for r in rows_t if r.get('work_id') in (xid, yid)] == [rows_t[ids_t.index(yid)]['saved']] * 2, (ids_t, [r.get('saved') for r in rows_t]))

# 12. codex #350 F2: the list is bounded in UTF-8 bytes by whole entries; the
# way out is never cut; what is left out is counted.
L = workspace_at(box / ('long-' + 'd' * 100) / ('e' * 100) / ('f' * 40))
long_ids = []
for i in range(5):
    lid = js(['start', '--new-task'], L).get('work_id') or ''
    long_ids.append(lid)
    f = fields('L%d' % i)
    f['objective'] = '界' * 90
    js(['memory', 'save'], L, f, env={'CORD_PLG_WORK_ID': lid})
    set_saved_time(pointer_of(lid), int(time.time()) + 60 + i)   # newest of all, in order
nl = text(['start', '--hook'], N)
entries = [ln for ln in nl.splitlines() if ln.startswith('- /')]
check('long_list_within_byte_budget', len(nl.encode()) <= 2000 + len('# Cord PLG: this directory is not a Git workspace; nothing was loaded\n\n'.encode()), len(nl.encode()))
check('long_list_keeps_the_way_out', 'To continue one' in nl and '--new-task' in nl, nl[-300:])
check('long_list_entries_are_whole', entries and all(('  (' in e and e.endswith(')')) for e in entries), entries)
check('long_list_declares_what_is_left_out_or_shortened', ('more not shown' in nl) or ('shortened' in nl) or len(entries) == 5, nl)
jl = js(['start'], N)
check('long_list_json_is_complete', jl.get('scan_complete') is True and len(jl.get('workspaces_recent') or []) == 5
      and all(r['work_id'] in long_ids for r in jl['workspaces_recent']), jl.get('workspaces_recent'))

# 13. codex #350 F3: an unreadable record leaves the set partial and is counted
victim = pointer_of(long_ids[0])
original = victim.read_bytes()
victim.write_bytes(b'{}')
jp = js(['start'], N)
hp = text(['start', '--hook'], N)
victim.write_bytes(original)
check('unreadable_record_makes_scan_partial', jp.get('scan_complete') is False and jp.get('scan_skipped_unreadable') == 1
      and all(r['work_id'] != long_ids[0] for r in jp.get('workspaces_recent') or []), (jp.get('scan_complete'), jp.get('scan_skipped_unreadable')))
check('unreadable_record_is_said_in_text', 'scan partial' in hp and 'unreadable' in hp and 'scan complete' not in hp, hp[:300])
jr = js(['start'], N)
check('restored_record_makes_scan_complete_again', jr.get('scan_complete') is True and jr.get('scan_skipped_unreadable') == 0, jr)

ok = sum(1 for _, o in checks if o)
bad = sum(1 for _, o in checks if not o)
print(f'summary pass={ok} failed={bad}')
raise SystemExit(1 if bad else 0)
