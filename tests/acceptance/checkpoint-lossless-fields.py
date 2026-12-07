"""Public CLI/MCP save bounds: never publish a silently shortened declaration."""
import copy
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.parse import unquote, urlparse

BOX = Path(sys.argv[1])
CLI = str(BOX / 'prefix/bin/cord-plg')
checks, calls = [], []
FIELDS = dict(objective='keep complete obligations', constraints=['keep the tail'],
              stage='working', unresolved=[], evidenceRefs=[{'locator': 'proof.txt'}],
              next='continue')


def check(name, value):
    checks.append([name, bool(value)])
    print(('ok ' if value else 'not ok ') + name, flush=True)
    (BOX / 'checks.json').write_text(json.dumps(checks, indent=2) + '\n')


def cli(work, args, payload=None, wid=None):
    command = [CLI, '--json', *(['--work-id', wid] if wid else []), *args]
    run = subprocess.run(command, cwd=work, input=None if payload is None else json.dumps(payload),
                         text=True, capture_output=True, timeout=20)
    value = json.loads(run.stdout)
    calls.append(dict(args=args, work_id=wid, input=payload, response=value,
                      exit_code=run.returncode, stderr=run.stderr))
    (BOX / 'calls.json').write_text(json.dumps(calls, indent=2) + '\n')
    return run.returncode, value


def mcp(work, arguments):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion':'2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params={'name':'memory_save', 'arguments':{'workspace':str(work), **arguments}})]
    run = subprocess.run([CLI, 'mcp'], cwd=work, input=''.join(json.dumps(v)+'\n' for v in messages),
                         text=True, capture_output=True, timeout=20)
    reply = next(json.loads(v) for v in run.stdout.splitlines() if json.loads(v).get('id') == 1)
    calls.append(dict(arguments=arguments, response=reply, exit_code=run.returncode, stderr=run.stderr))
    (BOX / 'calls.json').write_text(json.dumps(calls, indent=2) + '\n')
    result = reply.get('result', {})
    return bool(result.get('isError') or 'error' in reply), result.get('structuredContent', {}), result


def workspace(name):
    work = BOX / name
    work.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'test@example.invalid'],
                 ['config', 'user.name', 'test']):
        subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
    (work / 'proof.txt').write_text('complete evidence\n')
    subprocess.run(['git', 'add', '.'], cwd=work, check=True, capture_output=True)
    subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True, capture_output=True)
    return work


def save(work, fields, wid=None):
    rc, reply = cli(work, ['memory', 'save'], fields, wid)
    assert rc == 0 and reply.get('result') == 'pass', reply
    return reply


def capsule_path(reply):
    return Path(unquote(urlparse(reply['capsule_locator']).path))


def selected(work, wid=None):
    _, value = cli(work, ['start'], wid=wid)
    return value.get('continuation', value.get('retained_checkpoint', {})).get('capsule_sha256')


def reject_case(name, changes, reason, mode='full'):
    work = workspace(name)
    old = save(work, copy.deepcopy(FIELDS))
    old_path = capsule_path(old)
    old_bytes = old_path.read_bytes()
    payload = dict(FIELDS, **changes) if mode in ('full', 'mcp-full') else changes
    if mode.startswith('mcp'):
        args = {'fields':payload} if mode == 'mcp-full' else payload
        failed, reply, public = mcp(work, args)
        text = '\n'.join(v.get('text', '') for v in public.get('content', []))
        check(name + '_actionable_hint', 'not saved' in text and reason in text)
    else:
        rc, reply = cli(work, ['memory', 'save', *(['--merge'] if mode == 'merge' else [])], payload)
        failed = rc != 0
    check(name + '_explicit_refusal', failed and reply.get('result') != 'pass'
          and reply.get('reason_class', reply.get('reason')) == reason)
    check(name + '_old_selection_and_capsule_intact', selected(work) == old['capsule_sha256']
          and old_path.read_bytes() == old_bytes)


def composition_checks():
    done = [{'index':0, 'evidence':{'locator':'proof.txt'}}]
    for name, changes, reason in [
        ('merge_add_then_done', {'unresolved_add':['x'*501]}, 'field_too_long:unresolved:500'),
        ('merge_declared_then_done', {'unresolved':['x'*501]}, 'field_too_long:unresolved:500'),
        ('merge_33_then_done', {'unresolved_add':[f'item-{n}' for n in range(33)]}, 'field_overflow:unresolved'),
    ]:
        reject_case(name, dict(changes, unresolved_done=done), reason, 'merge')


composition_checks()
if os.environ.get('LOSSLESS_FIELDS_COMPOSITION_ONLY') == '1':
    passed = sum(value for _, value in checks)
    print(f'summary pass={passed} failed={len(checks)-passed}')
    sys.exit(0 if passed == len(checks) else 1)


for field, limit in [('objective', 1000), ('stage', 1000), ('next', 1000)]:
    reject_case(field, {field:'界' * limit + '尾'}, f'field_too_long:{field}:{limit}')
for field in ('constraints', 'unresolved'):
    reject_case(field + '_text', {field:['界' * 500 + '末尾责任']}, f'field_too_long:{field}:500')
    reject_case(field + '_count', {field:[f'item-{n}' for n in range(32)] + ['FINAL OBLIGATION']},
                f'field_overflow:{field}')
reject_case('unknown_reason', {'objective':{'state':'unknown', 'reason':'界' * 201}},
            'field_too_long:objective.reason:200')
reject_case('evidence_locator', {'evidenceRefs':[{'locator':'x' * 501}]},
            'field_too_long:evidenceRefs.locator:500')
reject_case('evidence_note', {'evidenceRefs':[{'locator':'proof.txt','note':'界' * 301}]},
            'field_too_long:evidenceRefs.note:300')
reject_case('evidence_count', {'evidenceRefs':[{'locator':f'e{n}'} for n in range(33)]},
            'field_overflow:evidenceRefs')
reject_case('summary', {'summary':'x' * 2049}, 'field_too_long:summary:2048')
reject_case('merge_tail', {'unresolved_add':['界' * 500 + '不得丢失']},
            'field_too_long:unresolved:500', 'merge')
reject_case('merge_stage', {'stage_note':'x' * 1001}, 'field_too_long:stage:1000', 'merge')
reject_case('mcp_full_tail', {'unresolved':['界' * 500 + '不得丢失']},
            'field_too_long:unresolved:500', 'mcp-full')
reject_case('mcp_merge_stage', {'stage_note':'x' * 1001}, 'field_too_long:stage:1000', 'mcp-merge')

# At the existing boundaries Unicode code points and whitespace normalization survive.
work = workspace('limits')
for field, limit in [('objective',1000), ('stage',1000), ('next',1000)]:
    expected = '界' * (limit-2) + ' 尾'
    reply = save(work, dict(FIELDS, **{field:' \u001c' + expected.replace(' ', '\t\n') + '\u3000 '}))
    stored = json.loads(capsule_path(reply).read_text())['fields'][field]['value']
    if field == 'next': stored = stored['text']
    check(field + '_exact_unicode_limit', stored == expected)
for field in ('constraints', 'unresolved'):
    values = [f'item-{i}' for i in range(31)] + ['界' * 499 + '尾']
    reply = save(workspace(field + '-limit'), dict(FIELDS, **{field:values}))
    check(field + '_32_full_items', json.loads(capsule_path(reply).read_text())['fields'][field]['value'] == values)
reply = save(work, dict(FIELDS, objective={'state':'unknown','reason':'界' * 200},
                       evidenceRefs=[{'locator':'x'*500,'note':'界'*300}], summary='s'*2048))
stored = json.loads(capsule_path(reply).read_text())
check('reason_evidence_summary_exact_limits', stored['fields']['objective']['reason'] == '界'*200
      and stored['fields']['evidenceRefs']['value'] == [{'locator':'x'*500,'note':'界'*300}]
      and stored['summary'] == 's'*2048)

# Normal incremental inheritance and the explicitly reported historic evidence window remain.
work = workspace('inherit')
old = save(work, dict(FIELDS, unresolved=['still open']))
rc, new = cli(work, ['memory', 'save', '--merge'], {'stage_note':'new stage'})
fields = json.loads(capsule_path(new).read_text())['fields']
check('incremental_save_inherits_complete_fields', rc == 0 and fields['unresolved']['value'] == ['still open']
      and fields['constraints']['value'] == FIELDS['constraints'] and fields['stage']['value'] == 'new stage')
refs = [{'locator':f'e{n}'} for n in range(32)]
old = save(work, dict(FIELDS, unresolved=['still open'], evidenceRefs=refs))
rc, new = cli(work, ['memory', 'save', '--merge'],
              {'unresolved_done':[{'index':0,'evidence':{'locator':'proof.txt'}}]})
check('inherited_evidence_rollover_is_reported_and_historic', rc == 0 and new.get('evidence_trimmed') == 1
      and json.loads(capsule_path(old).read_text())['fields']['evidenceRefs']['value'] == refs
      and json.loads(capsule_path(new).read_text())['fields']['evidenceRefs']['value'][-1]['locator'] == 'proof.txt')

# New completion evidence must be validated before any inherited-history window is taken.
for name, done, reason in [
    ('completion_new_33', [{'index':0,'evidence':{'locator':f'e{n}'}} for n in range(33)], 'field_overflow:evidenceRefs'),
    ('completion_hidden_long', [{'index':0,'evidence':{'locator':'x'*501}}]
     + [{'index':0,'evidence':{'locator':f'e{n}'}} for n in range(32)], 'field_too_long:evidenceRefs.locator:500'),
]:
    work = workspace(name)
    old = save(work, dict(FIELDS, unresolved=['still open']))
    old_bytes = capsule_path(old).read_bytes()
    rc, reply = cli(work, ['memory', 'save', '--merge'], {'unresolved_done':done})
    check(name + '_refused_before_window', rc != 0 and reply.get('reason_class',reply.get('reason')) == reason)
    check(name + '_old_obligation_preserved', selected(work) == old['capsule_sha256']
          and capsule_path(old).read_bytes() == old_bytes)

passed = sum(value for _, value in checks)
print(f'summary pass={passed} failed={len(checks)-passed}')
sys.exit(0 if passed == len(checks) else 1)
