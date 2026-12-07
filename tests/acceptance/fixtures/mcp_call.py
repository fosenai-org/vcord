"""D1 mcp-call: the connection state package crosses processes verified.

Every check runs the real native `mcp-call` entry once per request, as the
forwarder will, and compares what the in-process stdio server says.
"""
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
work.mkdir()
cli = str(prefix / 'bin/cord-plg')
native = str(prefix / 'bin/cord-plg-native')
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name +
          ((' -- ' + str(detail)[:900]) if not ok else ''), flush=True)


def canonical_sha(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':'),
                                     ensure_ascii=False).encode()).hexdigest()


def reseal(state):
    state = copy.deepcopy(state)
    state.pop('state_sha256', None)
    state['state_sha256'] = 'sha256:' + canonical_sha(state)
    return state


def capsules():
    root = prefix / 'workspace-checkpoints'
    return len(list(root.glob('*/capsule.json'))) if root.is_dir() else 0


calls = 0


def call(kind, params=None, state=None, raw=None, call_id=None, cwd=None):
    global calls
    calls += 1
    envelope = raw if raw is not None else json.dumps(dict(
        schema='cord-mcp-call/v1', call_id=call_id or f'c{calls}', kind=kind,
        params=params or {}, context=dict(workspace=str(work)), state=state))
    p = subprocess.run([native, '--prefix', str(prefix), '--mode', 'json', '--cli', cli, 'mcp-call'],
                       cwd=cwd or work, input=envelope, text=True, capture_output=True, timeout=180)
    lines = [l for l in p.stdout.splitlines() if l.strip()]
    try:
        reply = json.loads(lines[-1])
    except Exception:
        reply = dict(parse_failure=p.stdout[-800:], stderr=p.stderr[-800:], code=p.returncode)
    reply['_exit'] = p.returncode
    reply['_stderr'] = p.stderr[-800:]
    return reply


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = subprocess.run([cli, '--json', 'memory', 'save'], cwd=work, text=True, capture_output=True,
                       input=json.dumps(dict(objective='mcp-call', stage='initial', constraints=[],
                                             unresolved=[], evidenceRefs=[], next='read')))
assert saved.returncode == 0, saved.stdout + saved.stderr

# 1. describe negotiates the contract and starts a verifiable state.
d = call('describe', dict(protocolVersion='2025-06-18', clientInfo=dict(name='fixture', version='1')))
state = d.get('state') or {}
check('describe_is_executed', d.get('admission') == 'executed' and d['_exit'] == 0, d)
check('describe_result_is_the_initialize_result',
      d.get('result', {}).get('protocolVersion') == '2025-06-18'
      and d['result'].get('serverInfo', {}).get('name') == 'cord-memory'
      and isinstance(d['result'].get('instructions'), str), d.get('result'))
check('state_is_sealed', state.get('schema') == 'cord-mcp-connection/v1'
      and state.get('state_sha256') == reseal(state)['state_sha256'], state)
snapshot = state.get('snapshot') or {}
check('state_snapshot_names_the_contract', snapshot.get('contract_id') == 'cord-mcp-contract/v1'
      and len(snapshot.get('tools_sha256', '')) == 64 and len(snapshot.get('instructions_sha256', '')) == 64, snapshot)
conn = state.get('connection_id', '')
check('connection_id_is_generated', conn.startswith('conn-') and len(conn) == 21
      and d.get('connection_id') == conn, conn)
check('client_info_is_frozen_as_value', state.get('client_info', {}).get('state') == 'value'
      and state['client_info'].get('value') == dict(name='fixture', version='1'), state.get('client_info'))
check('describe_starts_unbound', state.get('binding', {}).get('state') == 'unbound', state.get('binding'))

# 2. in-process server describes the same contract (shared dispatch).
p = subprocess.Popen([cli, 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                     text=True, cwd=work)
reqs = [dict(jsonrpc='2.0', id=1, method='initialize',
             params=dict(protocolVersion='2025-06-18', capabilities={}, clientInfo=dict(name='fixture', version='1'))),
        dict(jsonrpc='2.0', method='notifications/initialized'),
        dict(jsonrpc='2.0', id=2, method='tools/list', params={})]
out, err = p.communicate(''.join(json.dumps(r) + '\n' for r in reqs), timeout=120)
replies = {}
for line in out.splitlines():
    try:
        r = json.loads(line)
        replies[r.get('id')] = r
    except Exception:
        pass
init = replies.get(1, {}).get('result', {})
tools = replies.get(2, {}).get('result', {}).get('tools')
check('in_process_server_shares_the_instructions',
      hashlib.sha256(init.get('instructions', '').encode()).hexdigest() == snapshot.get('instructions_sha256'),
      (init.get('instructions', '')[:80], err[-300:]))
check('in_process_server_shares_the_tool_catalog',
      tools is not None and canonical_sha(tools) == snapshot.get('tools_sha256'), err[-300:])

# 3. memory_start binds; the binding is carried verified into the next process.
before = capsules()
s1 = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(work))), state)
state1 = s1.get('state') or {}
binding = state1.get('binding') or {}
check('start_is_executed_and_binds', s1.get('admission') == 'executed'
      and not s1.get('result', {}).get('isError') and binding.get('state') == 'bound'
      and isinstance(binding.get('work_id'), str) and binding.get('anchor_digest', '').startswith('sha256:'),
      (s1.get('refusal'), s1.get('result', {}).get('structuredContent', {}).get('reason_class'), binding, s1['_stderr']))
check('start_reply_names_the_connection', s1.get('connection_id') == conn
      and state1.get('connection_id') == conn and s1.get('input_state_sha256') == state.get('state_sha256'), s1)
check('delivered_first_screen_is_carried', len(state1.get('delivered') or []) == 1
      and set(state1['delivered'][0]) == {'key', 'sha256', 'when'}, state1.get('delivered'))

# An unchanged first screen is not sent again by the next process (delivered cache crossed).
s2 = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(work))), state1)
sc2 = s2.get('result', {}).get('structuredContent', {})
check('next_process_knows_what_this_connection_delivered',
      s2.get('admission') == 'executed' and sc2.get('view_unchanged') is not None
      and sc2.get('agent_view', {}).get('reason_class') == 'unchanged_since_last_delivery',
      (s2.get('refusal'), sc2.get('reason_class'), sc2.get('agent_view', {}).get('reason_class')))
state2 = s2.get('state') or {}
check('binding_survives_the_repeat', (state2.get('binding') or {}).get('work_id') == binding.get('work_id'), state2.get('binding'))

# 4. memory_save on the carried binding: the task context is the bound one, the
#    report scope is this connection's.
sv = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='crossed a process', report=True)), state2)
svc = sv.get('result', {}).get('structuredContent', {})
check('save_runs_on_the_carried_binding', sv.get('admission') == 'executed' and not sv.get('result', {}).get('isError')
      and svc.get('task_context', {}).get('work_id') == binding.get('work_id'),
      (sv.get('refusal'), svc.get('reason_class'), svc.get('reason'), sv['_stderr']))
check('report_scope_is_the_connection_not_the_process',
      svc.get('user_report', {}).get('connection_id') == conn
      and svc.get('user_report', {}).get('scope', {}).get('connection_id') == conn, svc.get('user_report'))
state3 = sv.get('state') or {}
after_save = capsules()
check('save_wrote_one_capsule', after_save == before + 1, (before, after_save))

# 5. refusals before execution: nothing runs, nothing is written.
tampered = copy.deepcopy(state3)
tampered['delivered'] = []
r = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='must not land')), tampered)
check('tampered_state_is_refused', r.get('admission') == 'refused'
      and r.get('refusal', {}).get('reason_class') == 'state_invalid'
      and r['refusal'].get('detail') == 'state_sha256_mismatch' and 'result' not in r, r)
check('tampered_state_wrote_nothing', capsules() == after_save, capsules())

changed = copy.deepcopy(state3)
changed['snapshot']['tools_sha256'] = '0' * 64
changed = reseal(changed)
r = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='must not land')), changed)
check('changed_contract_is_refused_before_execution', r.get('admission') == 'refused'
      and r.get('refusal', {}).get('reason_class') == 'contract_mismatch'
      and r['refusal'].get('detail') == 'tools_sha256' and r['refusal'].get('executed') is False, r)
check('changed_contract_wrote_nothing', capsules() == after_save, capsules())

nosnap = copy.deepcopy(state3)
nosnap['snapshot'] = None
nosnap = reseal(nosnap)
r = call('resource_list', {}, nosnap)
check('call_without_negotiated_contract_is_refused',
      r.get('refusal', {}).get('reason_class') == 'contract_mismatch' and r['refusal'].get('detail') == 'snapshot_missing', r)

badconn = copy.deepcopy(state3)
badconn['connection_id'] = 'session-abc'
badconn = reseal(badconn)
r = call('resource_list', {}, badconn)
check('foreign_connection_id_is_refused', r.get('refusal', {}).get('reason_class') == 'connection_id_invalid', r)

r = call('describe', raw=json.dumps(dict(schema='cord-mcp-call/v1', call_id='x', kind='initialize')))
check('unknown_kind_is_an_invalid_envelope', r.get('refusal', {}).get('reason_class') == 'envelope_invalid'
      and r['refusal'].get('detail') == 'kind', r)
r = call('describe', raw=' ' * (1 << 20) + json.dumps(dict(schema='cord-mcp-call/v1', call_id='x', kind='describe')))
check('oversized_envelope_is_refused_in_band', r.get('refusal', {}).get('reason_class') == 'envelope_invalid'
      and r['refusal'].get('detail') == 'request_too_large' and r['_exit'] == 0, r)

# 6. a binding the store no longer backs: marked invalid, not replaced by the
#    default task; only a memory_start naming the task re-binds.
broken = copy.deepcopy(state3)
broken['binding']['anchor_digest'] = 'sha256:' + 'ab' * 32
broken = reseal(broken)
r = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='must not land')), broken)
marked = r.get('state') or {}
check('unbacked_binding_is_refused_and_marked', r.get('admission') == 'refused'
      and r.get('refusal', {}).get('reason_class') == 'task_context_binding_invalid'
      and marked.get('binding', {}).get('state') == 'invalid'
      and marked['binding'].get('previous', {}).get('work_id') == binding.get('work_id')
      and marked.get('state_sha256') == reseal(marked)['state_sha256'], r)
check('unbacked_binding_wrote_nothing', capsules() == after_save, capsules())
r = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(work))), marked)
check('marked_state_refuses_a_start_without_a_task', r.get('admission') == 'refused'
      and r.get('refusal', {}).get('reason_class') == 'task_context_binding_invalid'
      and (r.get('state') or {}).get('binding', {}).get('state') == 'invalid', r)
r = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(work), work_id=binding.get('work_id'), full=True)), marked)
rebound = (r.get('state') or {}).get('binding') or {}
check('marked_state_rebinds_through_an_explicit_start', r.get('admission') == 'executed'
      and not r.get('result', {}).get('isError') and rebound.get('state') == 'bound'
      and rebound.get('work_id') == binding.get('work_id'),
      (r.get('refusal'), r.get('result', {}).get('structuredContent', {}).get('reason_class'), rebound))

# 7. resources go through the same dispatch.
r = call('resource_list', {}, state3)
uris = [row.get('uri') for row in r.get('result', {}).get('resources', [])]
check('resources_are_served_by_the_call_entry', r.get('admission') == 'executed'
      and 'cord-memory://workspaces' in uris and f'cord-memory://workspace{work}/projection' in uris, r)
r = call('resource_read', dict(uri='cord-memory://workspaces'), state3)
check('a_resource_is_read_by_the_call_entry', r.get('admission') == 'executed'
      and (r.get('result', {}).get('contents') or [{}])[0].get('uri') == 'cord-memory://workspaces', r)
r = call('resource_read', dict(uri='cord-memory://nowhere'), state3)
check('an_unknown_resource_is_the_rpc_error', r.get('admission') == 'executed'
      and r.get('error', {}).get('code') == -32002 and 'result' not in r, r)

# 8. the installation this process is, against what the state names.
inst = s1.get('installation') or {}
check('installation_is_reported_per_call', isinstance(inst.get('current'), dict)
      and len(inst['current'].get('native_sha256', '')) == 64 and inst.get('changed') is False, inst)

# 9. Import fields must be backed by the source, not just by each other.
# Another legitimate repository and task are not an alternate locator for A.
other = box / 'other'
other.mkdir()
for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=other, check=True, capture_output=True)
(other / 'f').write_text('other fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=other, check=True)
subprocess.run(['git', 'commit', '-qm', 'other'], cwd=other, check=True)
saved_other = subprocess.run([cli, '--json', 'memory', 'save'], cwd=other,
    text=True, capture_output=True, input=json.dumps(dict(objective='other task',
        stage='initial', constraints=[], unresolved=[], evidenceRefs=[], next='read')))
assert saved_other.returncode == 0, saved_other.stdout + saved_other.stderr
r = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(other))), state)
other_state = r['state']
other_id = other_state['binding']['work_id']

# A snapshot of all authoritative bytes, including selection and events.
def sources():
    files = []
    for name in ('workspace-checkpoints', 'sessions', 'ledger'):
        base = prefix / name
        if base.exists():
            files += [p for p in base.rglob('*') if p.is_file()
                      and not any(part.startswith('.') for part in p.relative_to(base).parts)]
    return {str(p.relative_to(prefix)): hashlib.sha256(p.read_bytes()).hexdigest() for p in files}


def refused(r):
    return (r.get('admission') == 'refused'
            and r.get('refusal', {}).get('reason_class') == 'task_context_binding_invalid'
            and r['refusal'].get('executed') is False and 'result' not in r)

baseline_sources = sources()
wrong_location = copy.deepcopy(state3)
wrong_location['binding']['workspace'] = str(other)
r = call('tools_call', dict(name='memory_start', arguments=dict(full=True)), reseal(wrong_location))
check('import_rejects_workspace_identity_mismatch', refused(r), r)

invented = copy.deepcopy(state3)
generation = 'sha256:' + 'cd' * 32
invented['binding']['anchor_digest'] = svc['capsule_sha256']
invented['binding']['generation'] = generation
invented['binding']['work_id'] = 'work-' + hashlib.sha256(
    ('cord-default-task/v1\0' + generation).encode()).hexdigest()[:32]
r = call('tools_call', dict(name='memory_start', arguments=dict(full=True)), reseal(invented))
check('import_rejects_self_consistent_invented_generation', refused(r), r)
wrong_anchor = copy.deepcopy(state3)
wrong_anchor['binding']['anchor_digest'] = other_state['binding']['anchor_digest']
r = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='never')), reseal(wrong_anchor))
check('import_rejects_other_task_anchor', refused(r), r)
check('invalid_imports_preserve_authoritative_bytes', sources() == baseline_sources)

# The pre-save anchor remains legitimate after a same-task save; cwd does not bind.
r = call('tools_call', dict(name='memory_start', arguments=dict(full=True)), state1, cwd=other)
check('import_accepts_old_anchor_after_same_task_save',
      r.get('admission') == 'executed' and not r.get('result', {}).get('isError')
      and r['state']['binding']['work_id'] == binding['work_id'], r)

# 10. Marked recovery is for the same known identity, never a selection shortcut.
for label, arguments in [
    ('marked_recovery_rejects_other_task', dict(workspace=str(other), work_id=other_id)),
    ('marked_recovery_rejects_other_workspace', dict(workspace=str(other), work_id=binding['work_id'])),
    ('marked_recovery_rejects_history', dict(work_id=binding['work_id'], history=dict(last=1))),
    ('marked_recovery_rejects_details', dict(work_id=binding['work_id'], details=dict(field='next', capsule_sha256=svc['capsule_sha256']))),
    ('marked_recovery_rejects_fresh', dict(work_id=binding['work_id'], fresh=True)),
    ('marked_recovery_rejects_new_task', dict(work_id=binding['work_id'], new_task=True)),
]:
    before_sources = sources()
    r = call('tools_call', dict(name='memory_start', arguments=arguments), marked)
    check(label,
          refused(r) and r['state']['binding'] == marked['binding']
          and sources() == before_sources, r)
unknown = copy.deepcopy(state3)
unknown['binding'] = dict(state='unknown_after_publish')
r = call('tools_call', dict(name='memory_start', arguments=dict(work_id=binding['work_id'])), reseal(unknown))
check('unknown_identity_does_not_adopt_requested_task', refused(r)
      and r['state']['binding']['state'] == 'unknown_after_publish', r)
known = copy.deepcopy(marked)
known['binding']['state'] = 'unknown_after_publish'
r = call('tools_call', dict(name='memory_start', arguments=dict(work_id=binding['work_id'], full=True)), reseal(known))
check('known_identity_can_recover_without_workspace_argument',
      r.get('admission') == 'executed' and not r.get('result', {}).get('isError')
      and r['state']['binding']['state'] == 'bound'
      and r['state']['binding']['work_id'] == binding['work_id'], r)

# Explicit tasks use the same import path, and a valid source anchor survives
# a subsequent save without adopting the workspace's default task.
r = call('tools_call', dict(name='memory_start', arguments=dict(workspace=str(work), new_task=True)), state)
explicit = r['state']
explicit_id = explicit['binding']['work_id']
r = call('tools_call', dict(name='memory_save', arguments=dict(stage_note='explicit save')), explicit)
r = call('tools_call', dict(name='memory_start', arguments=dict(full=True)), r['state'])
check('explicit_task_binding_survives_save_and_import',
      r.get('admission') == 'executed' and not r.get('result', {}).get('isError')
      and r['state']['binding']['work_id'] == explicit_id
      and r['state']['binding']['storage_work_id'] == explicit_id
      and r['state']['binding']['generation'] is None, r)

# 11. Installation self-check is admission for all four kinds, even unbound.
manifest = prefix / 'manifest.json'
old_manifest = manifest.read_bytes() if manifest.exists() else None
try:
    manifest.write_text('{broken')
    for name, kind, params in [
        ('bad_manifest_refuses_describe_before_dispatch', 'describe', {}),
        ('bad_manifest_refuses_resource_list_before_dispatch', 'resource_list', {}),
        ('bad_manifest_refuses_resource_read_before_dispatch', 'resource_read', dict(uri='cord-memory://workspaces')),
        ('bad_manifest_refuses_tools_call_before_dispatch', 'tools_call', dict(name='memory_save', arguments=dict(stage_note='never')))]:
        before_sources = sources()
        r = call(kind, params, state)
        check(name,
              r.get('admission') == 'refused'
              and r.get('refusal', {}).get('reason_class') == 'installation_unverifiable'
              and r['refusal'].get('executed') is False and 'result' not in r
              and sources() == before_sources, r)
    r = call('resource_list', {}, state3)
    check('bad_manifest_precedes_bound_state_admission',
          r.get('admission') == 'refused'
          and r.get('refusal', {}).get('reason_class') == 'installation_unverifiable'
          and r.get('state') == state3, r)
finally:
    if old_manifest is None:
        manifest.unlink()
    else:
        manifest.write_bytes(old_manifest)

# 12. Default replacement cannot be recovered using the old id/anchor.
fresh = subprocess.run([cli, '--json', 'start', '--fresh'], cwd=work,
                       text=True, capture_output=True)
assert fresh.returncode == 0, fresh.stdout + fresh.stderr
saved = subprocess.run([cli, '--json', 'memory', 'save'], cwd=work, text=True, capture_output=True,
                       input=json.dumps(dict(objective='new default', stage='new', constraints=[],
                                             unresolved=[], evidenceRefs=[], next='new')))
assert saved.returncode == 0, saved.stdout + saved.stderr
before_sources = sources()
r = call('tools_call', dict(name='memory_start', arguments=dict(full=True)), state3)
check('replaced_default_refuses_old_binding', refused(r), r)
r = call('tools_call', dict(name='memory_start', arguments=dict(work_id=binding['work_id'], full=True)), marked)
check('failed_recovery_keeps_marker_and_sources', refused(r)
      and r['state']['binding'] == marked['binding'] and sources() == before_sources, r)

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
