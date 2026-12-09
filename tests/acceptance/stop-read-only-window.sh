#!/bin/sh
# A window that only read its bound task and left the workspace as it opened
# ends its turn without the save reminder; the facts are saved to that task.
# Any other Cord step, a read of another task, a change still in the workspace
# or a missing opening basis keeps the reminder; an agent save keeps R1.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/stop-read.XXXXXX")")
bad=1
trap 'if [ "$bad" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=stop-read\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

python3 -B - "$BOX" "$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), CORD_PLG_VERIFY_TIERS='0')
checks = []


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def invoke(args, payload=None):
    p = subprocess.run([cli, *args], cwd=work, env=env, input=payload, text=True,
                       capture_output=True, timeout=90)
    assert p.returncode == 0 and not p.stderr, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mcp(name, args):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params=dict(name=name, arguments=dict(workspace=str(work), **args)))]
    rows = invoke(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages))
    reply = next(json.loads(s)['result'] for s in rows.splitlines()
                 if json.loads(s).get('id') == 1)
    return reply.get('structuredContent', {}), reply


def event(sid, name, **fields):
    return json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name=name, **fields))


def opened(sid, source='startup'):
    invoke(['start', '--hook'], event(sid, 'SessionStart', source=source))
    invoke(['hook', 'user-prompt'], event(sid, 'UserPromptSubmit', prompt='Where does the task stand?'))


def tool(sid, name, tool_input, response, n):
    invoke(['hook', 'post-tool'], event(sid, 'PostToolUse', tool_name=name,
                                        tool_use_id=f'{sid}-{n}', tool_input=tool_input,
                                        tool_response=response))


def read(sid, n, **args):
    _, reply = mcp('memory_start', args)
    tool(sid, 'mcp__vcord__memory_start', args, reply, n)
    return reply


def stop(sid):
    text = invoke(['hook', 'stop'], event(sid, 'Stop', stop_hook_active=False)).strip()
    return json.loads(text) if text else {}


def capsule(wid):
    start, _ = mcp('memory_start', dict(work_id=wid, full=True))
    return start['task']['capsule_sha256']


# Task A is this workspace's registered task, so each window binds to it at
# its first instruction; B is another task of the same workspace.
saved, _ = mcp('memory_save', dict(fields=dict(objective='Read-only window'),
                                   stage_note='Task A exists', next='Read it'))
latest = json.loads(invoke(['--json', 'start']))
a = latest['task']['work_id']
register = ['--json', 'memory', 'register-task', '--workspace', str(work), '--work-id', a,
            '--expected-capsule', latest['continuation']['capsule_sha256']]
plan = json.loads(invoke([*register, '--dry-run']))['plan_sha256']
invoke([*register, '--apply-plan', plan])
other, _ = mcp('memory_start', dict(new_task=True))
b = other['work_id']
mcp('memory_save', dict(work_id=b, fields=dict(objective='Another task'), stage_note='Task B exists'))
check('fixture_tasks_saved', saved.get('result') == 'pass' and a != b)


def binding(sid):
    return json.loads((prefix / 'hook-state' / f'{sid}.json').read_text()).get('task_binding', {})


# (a) Read the bound task, look up a detail, load tools: the turn ends, the
# facts saved to task A, B untouched, no obligations list.
opened('a')
check('window_bound_to_task_a', binding('a').get('work_id') == a)
before_a, before_b = capsule(a), capsule(b)
first = read('a', 1, work_id=a)
digest = first['structuredContent']['task']['capsule_sha256']
tool('a', 'mcp__vcord__memory_start',
     dict(work_id=a, details=dict(field='stage', capsule_sha256=digest)),
     mcp('memory_start', dict(work_id=a, details=dict(field='stage', capsule_sha256=digest)))[1], 2)
tool('a', 'ToolSearch', dict(query='select:x'), dict(matches=[]), 3)
tool('a', 'Read', dict(file_path=str(work / 'f')), dict(type='text'), 4)
out = stop('a')
check('read_only_window_is_not_held', 'decision' not in out)
check('read_only_window_saved_to_its_task', capsule(a) != before_a and capsule(b) == before_b)
check('read_only_window_kept_task_fields',
      mcp('memory_start', dict(work_id=a, details=dict(field='objective', capsule_sha256=capsule(a))))[0]
      .get('result') == 'pass')

# A later opening of the same window keeps the first basis: a change made
# before a compaction is still a change.
opened('reopened')
read('reopened', 1, work_id=a)
(work / 'f').write_text('changed before compaction\n')
opened('reopened', source='compact')
check('later_opening_keeps_first_basis', stop('reopened').get('decision') == 'block')
(work / 'f').write_text('x\n')

# (b) Each of these keeps the reminder.
opened('new-task')
read('new-task', 1, work_id=a)
read('new-task', 2, new_task=True)
check('new_task_keeps_reminder', stop('new-task').get('decision') == 'block')

opened('other-task')
read('other-task', 1, work_id=b)
check('read_of_another_task_keeps_reminder', stop('other-task').get('decision') == 'block')

opened('refused-save')
read('refused-save', 1, work_id=a)
_, refused = mcp('memory_save', dict(work_id=a, unresolved_done=[dict(index=99, evidence=dict(locator='none'))]))
tool('refused-save', 'mcp__vcord__memory_save', dict(work_id=a), refused, 2)
check('refused_save_keeps_reminder', refused.get('isError') or refused['structuredContent'].get('result') != 'pass')
check('refused_save_reason_kept', stop('refused-save').get('decision') == 'block')

opened('verified')
read('verified', 1, work_id=a)
_, ran = mcp('verify', dict(work_id=a, command='true', timeout_s=10))
tool('verified', 'mcp__vcord__verify', dict(work_id=a, command='true'), ran, 2)
check('verification_keeps_reminder', stop('verified').get('decision') == 'block')

opened('resumed', source='resume')
read('resumed', 1, work_id=a)
check('no_opening_basis_keeps_reminder', stop('resumed').get('decision') == 'block')

opened('never-read')
tool('never-read', 'Read', dict(file_path=str(work / 'f')), dict(type='text'), 1)
check('no_read_keeps_reminder', stop('never-read').get('decision') == 'block')

# (c) A change still in the workspace keeps the reminder; one undone does not.
opened('edited')
read('edited', 1, work_id=a)
(work / 'g').write_text('new\n')
tool('edited', 'Write', dict(file_path=str(work / 'g')), dict(type='create'), 2)
check('change_in_workspace_keeps_reminder', stop('edited').get('decision') == 'block')
(work / 'g').unlink()

opened('undone')
read('undone', 1, work_id=a)
(work / 'f').write_text('tmp\n')
(work / 'f').write_text('x\n')
check('undone_change_is_not_held', 'decision' not in stop('undone'))

# Outside the repository nothing is seen: one fewer reminder (Owner decision).
opened('outside')
read('outside', 1, work_id=a)
(box / 'notes.md').write_text('outside the repository\n')
tool('outside', 'Write', dict(file_path=str(box / 'notes.md')), dict(type='create'), 2)
check('write_outside_repository_is_not_seen', 'decision' not in stop('outside'))

# A window with no task at its first instruction is bound by its first read;
# that read is of the bound task.
loose = box / 'loose'
loose.mkdir()
subprocess.run(['git', 'init', '-q'], cwd=loose, check=True)
subprocess.run(['git', '-c', 'user.name=x', '-c', 'user.email=x@y', 'commit', '-q',
                '--allow-empty', '-m', 'base'], cwd=loose, check=True)
work, home = loose, work
created, _ = mcp('memory_start', dict(new_task=True))
mcp('memory_save', dict(work_id=created['work_id'], fields=dict(objective='Loose task')))
opened('loose')
read('loose', 1, work_id=created['work_id'])
check('first_read_binds_the_window', binding('loose').get('work_id') == created['work_id'])
check('window_bound_by_its_read_is_not_held', 'decision' not in stop('loose'))
work = home

# A Cord write in another workspace belongs to the same host window.
opened('away')
read('away', 1, work_id=a)
work, home = loose, work
foreign, foreign_reply = mcp('memory_start', dict(new_task=True))
assert foreign.get('work_id') and not foreign_reply.get('isError'), foreign
tool('away', 'mcp__vcord__memory_start', dict(new_task=True), foreign_reply, 2)
work = home
check('return_after_new_task_elsewhere_keeps_reminder', stop('away').get('decision') == 'block')

opened('wrong-digest')
first = read('wrong-digest', 1, work_id=a)
digest = first['structuredContent']['task']['capsule_sha256']
invalid = json.loads(json.dumps(first).replace(digest, 'sha256:' + '0' * 64))
payload = event('wrong-digest', 'PostToolUse', tool_name='mcp__vcord__memory_start',
                tool_use_id='wrong-digest-2', tool_input=dict(work_id=a), tool_response=invalid)
result = subprocess.run([cli, 'hook', 'post-tool'], cwd=work, env=env, input=payload,
                        text=True, capture_output=True, timeout=90)
assert 'task_binding_receipt_not_in_task' in result.stderr, result
check('invalid_receipt_after_valid_read_keeps_reminder', stop('wrong-digest').get('decision') == 'block')

opened('late-start', source='resume')
(work / 'late').write_text('changed after resume')
opened('late-start', source='startup')
read('late-start', 1, work_id=a)
check('reentry_cannot_supply_missing_basis', stop('late-start').get('decision') == 'block')
(work / 'late').unlink()

opened('invalid-verify')
read('invalid-verify', 1, work_id=a)
args = dict(work_id=a, command='')
invalid, refused = mcp('verify', args)
assert invalid.get('reason_class') == 'invalid_arguments', refused
tool('invalid-verify', 'mcp__vcord__verify', args, refused, 2)
check('refused_verification_keeps_reminder', stop('invalid-verify').get('decision') == 'block')

# Another service's tool that is also called verify is not a Cord step.
opened('other-verify')
read('other-verify', 1, work_id=a)
tool('other-verify', 'mcp__artifact_checker__verify', dict(path='x'),
     dict(isError=True, content=[dict(type='text', text='missing artifact_id')]), 2)
check('other_service_verify_is_not_held', 'decision' not in stop('other-verify'))

# After an agent save, R1 alone decides.
opened('saved')
read('saved', 1, work_id=a)
_, ok = mcp('memory_save', dict(work_id=a, stage_note='Saved in window'))
tool('saved', 'mcp__vcord__memory_save', dict(work_id=a, stage_note='Saved in window'), ok, 2)
tool('saved', 'Read', dict(file_path=str(work / 'f')), dict(type='text'), 3)
check('saved_then_unchanged_is_not_held', 'decision' not in stop('saved'))
opened('saved-edited')
read('saved-edited', 1, work_id=a)
_, ok = mcp('memory_save', dict(work_id=a, stage_note='Saved before edit'))
tool('saved-edited', 'mcp__vcord__memory_save', dict(work_id=a, stage_note='Saved before edit'), ok, 2)
(work / 'h').write_text('after save\n')
tool('saved-edited', 'Write', dict(file_path=str(work / 'h')), dict(type='create'), 3)
check('saved_then_edited_keeps_reminder', stop('saved-edited').get('decision') == 'block')
(work / 'h').unlink()

# A delegated Codex window gets its instruction as tool output, never as a
# first prompt. Its verified read of the current default task binds it; a read
# that does not name that task leaves it unbound without a hook failure.
delegated, elsewhere = box / 'delegated', box / 'elsewhere'
for repo in (delegated, elsewhere):
    repo.mkdir()
    subprocess.run(['git', 'init', '-q'], cwd=repo, check=True)
    subprocess.run(['git', '-c', 'user.name=x', '-c', 'user.email=x@y', 'commit', '-q',
                    '--allow-empty', '-m', 'base'], cwd=repo, check=True)
env['CORD_PLG_HOST'] = 'codex'
work, home = elsewhere, work
mcp('memory_save', dict(fields=dict(objective='Elsewhere'), stage_note='Other workspace'))
foreign_read = mcp('memory_start', dict(full=True))[1]
work = delegated
mcp('memory_save', dict(fields=dict(objective='Delegated read'), stage_note='Default task'))


def binding_failures():
    rows = (prefix / 'ledger' / 'projections.jsonl').read_text().splitlines()
    return sum('post-tool task binding' in json.loads(row).get('stages', [])
               for row in rows if '"hook_error"' in row)


def delegated_read(sid, response=None, **tool_input):
    invoke(['start', '--hook'], event(sid, 'SessionStart', source='startup'))
    response = response or mcp('memory_start', dict(full=True))[1]
    tool(sid, 'mcp__vcord__memory_start', {'workspace': str(work), 'full': True, **tool_input},
         response, 1)
    return binding(sid)


failures = binding_failures()
bound = delegated_read('delegated')
rows = [json.loads(row) for row in
        (prefix / 'sessions' / 'delegated' / 'events.jsonl').read_text().splitlines()]
check('delegated_read_binds_default_task',
      bound.get('work_id') and [r.get('source') for r in rows if r['kind'] == 'task_bound']
      == ['start_receipt'] and not any(r['kind'] == 'prompt' for r in rows))
check('delegated_read_only_is_not_held', 'decision' not in stop('delegated'))

delegated_read('delegated-edit')
(work / 'g').write_text('delegated change\n')
check('delegated_read_then_change_keeps_reminder',
      stop('delegated-edit').get('decision') == 'block')
(work / 'g').unlink()

check('delegated_foreign_receipt_stays_unbound',
      not delegated_read('delegated-foreign', foreign_read)
      and stop('delegated-foreign').get('decision') == 'block')
check('delegated_foreign_request_stays_unbound',
      not delegated_read('delegated-request', None, workspace=str(elsewhere)))
moved = mcp('memory_start', dict(full=True))[1]
mcp('memory_save', dict(stage_note='Head moved after the read'))
check('delegated_moved_head_stays_unbound', not delegated_read('delegated-moved', moved))
check('declined_bindings_are_not_hook_failures', binding_failures() == failures)
work = home
del env['CORD_PLG_HOST']

(box / 'counts').write_text(f'{sum(checks)} {sum(not x for x in checks)}\n')
PY
read ok_count bad_count <"$BOX/counts"
bad=$bad_count
printf 'summary pass=%d failed=%d\n' "$ok_count" "$bad_count"
[ "$bad" -eq 0 ]
