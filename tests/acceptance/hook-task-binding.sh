#!/bin/sh
# C package, hook side (contract: docs/contracts/hook-task-binding-v1.md).
# A host session binds to the task of the workspace it works in, once; a cwd
# outside any workspace (the knowledge area) does not end it: instructions,
# reports and saves continue in the bound workspace, tools run there are not
# the task's verification, and the instructions can still be quoted. A session
# that was never bound is told once and never shown an empty report line.
# Input sequence from the real incident of 2026-10-26 (C02); C03 is its negative.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/hook-binding.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; KNOW="$BOX/knowledge"; mkdir -p "$PREFIX/home" "$WORK/src" "$KNOW"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=binding\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
K=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$KNOW")
git -C "$W" init -q; git -C "$W" config user.email x@y; git -C "$W" config user.name x
printf 'x\n' >"$W/src/a.py"; git -C "$W" add -A; git -C "$W" commit -qm base
printf '# notes\n' >"$K/INDEX.md"

bad=1
if python3 -B - "$BOX" "$W" "$K" <<'PY'
import json, os, subprocess, sys
from pathlib import Path

box, work, know = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'), CORD_PLG_HOST='claude-code')


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def run(args, payload, cwd):
    p = subprocess.run([cli, *args], cwd=cwd, env=env, input=payload, text=True, capture_output=True, timeout=60)
    return p.stdout.strip()


def hook(sub, sid, cwd, **payload):
    return run(['hook', sub], json.dumps(dict(session_id=sid, cwd=str(cwd), **payload)), cwd)


def context(out):
    return json.loads(out)['hookSpecificOutput'].get('additionalContext', '') if out else ''


def display(out):
    return json.loads(out)['hookSpecificOutput'].get('displayContent', '') if out else ''


def events(sid):
    f = prefix / 'sessions' / sid / 'events.jsonl'
    return [json.loads(l) for l in f.read_text().splitlines() if l.strip()] if f.exists() else []


def save(fields, cwd=work):
    out = run(['--json', 'memory', 'save', '--merge'], json.dumps(fields), cwd)
    return json.loads(out.splitlines()[-1]) if out else {}


# A saved task in the workspace; the session starts there.
run(['--json', 'memory', 'save'], json.dumps({'objective': 'ship the pager', 'constraints': [], 'stage': 's0',
                                             'unresolved': ['keep tests green'], 'evidenceRefs': [], 'next': 'n0'}), work)
sid = 'host-session-1'
run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')), work)
hook('user-prompt', sid, work, hook_event_name='UserPromptSubmit', prompt='Plan the pager. Do not modify tests/.')
state = json.loads((prefix / 'hook-state' / f'{sid}.json').read_text())
binding = state.get('task_binding') or {}
check('session_binds_to_the_workspace_task_once', binding.get('workspace') == str(work) and str(binding.get('work_id', '')).startswith('work-')
      and any(e.get('kind') == 'task_bound' for e in events(sid)))
check('recorded_instruction_carries_the_stable_task_id', any(e.get('kind') == 'prompt' and e.get('task_id') == binding['work_id'] for e in events(sid)))

# C02: the same session continues from the knowledge area (not a Git workspace).
hook('user-prompt', sid, know, hook_event_name='UserPromptSubmit', prompt='Discuss the design here in the knowledge area.')
prompts = [e for e in events(sid) if e.get('kind') == 'prompt']
check('instruction_from_outside_is_recorded_for_the_bound_task', len(prompts) == 2 and prompts[-1].get('host_cwd') == str(know)
      and prompts[-1].get('task_id') == binding['work_id'])
shown = display(hook('message-display', sid, know, hook_event_name='MessageDisplay', delta='Done.\nCord report:\n', final=True))
check('report_from_outside_is_the_task_report_not_an_empty_line', 'Cord report' in shown and 'ship the pager' in shown
      and 'not a Cord workspace' not in shown)
before = [e for e in events(sid) if e.get('kind') == 'tool']
hook('post-tool', sid, know, hook_event_name='PostToolUse', tool_name='Bash', tool_input={'command': 'python3 -m unittest -q'},
     tool_response={'stdout': '', 'stderr': 'Ran 3 tests\n\nOK\n'})
after = [e for e in events(sid) if e.get('kind') == 'tool']
check('tool_run_outside_the_resource_is_not_the_tasks_verification', len(after) == len(before))
hook('user-prompt', sid, work, hook_event_name='UserPromptSubmit', prompt='Back in the workspace: implement it.')
hist = json.loads(run(['--json', 'memory', 'history', '--kind', 'prompt'], '', work) or '{}')
texts = [e.get('text', '')[:12] for e in hist.get('entries', [])]
check('history_keeps_the_instructions_in_order_across_the_cwd_change', texts == ['Plan the pag', 'Discuss the ', 'Back in the '])
# W5 step 3: the boundary in force is stated on its own (inside the plan
# message above it maps only to a proposal).
hook('user-prompt', sid, work, hook_event_name='UserPromptSubmit', prompt='Do not modify tests/.')
quoted = save({'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'Design is discussed in the knowledge area', 'quote': 'Discuss the design here in the knowledge area.'},
    {'kind': 'boundary', 'text': 'Tests untouched', 'quote': 'Do not modify tests/.', 'paths': ['tests/']}]}})
check('instruction_given_outside_can_still_authorize', quoted.get('result') == 'pass' and quoted.get('structure_revision') == 1)
check('cwd_change_did_not_rebind', (json.loads((prefix / 'hook-state' / f'{sid}.json').read_text()).get('task_binding') or {}).get('work_id') == binding['work_id']
      and not any(e.get('kind') == 'task_switched' for e in events(sid)))

# Codex #344 F3: the cwd being outside is not the target being outside. The
# same protected absolute path is refused from the knowledge area too; a
# relative path there is outside and stays silent.
(work / 'tests').mkdir(exist_ok=True)
(work / 'tests' / 't.py').write_text('t\n')
inside = hook('pre-tool', sid, work, hook_event_name='PreToolUse', tool_name='Edit', tool_input={'file_path': str(work / 'tests' / 't.py')})
outside = hook('pre-tool', sid, know, hook_event_name='PreToolUse', tool_name='Edit', tool_input={'file_path': str(work / 'tests' / 't.py')})
relative = hook('pre-tool', sid, know, hook_event_name='PreToolUse', tool_name='Edit', tool_input={'file_path': 'tests/t.py'})
deny = lambda out: json.loads(out)['hookSpecificOutput'].get('permissionDecision') if out else None
check('protected_absolute_path_is_refused_from_any_cwd', deny(inside) == 'deny' and deny(outside) == 'deny' and relative == '')

# Codex #344 final review F5: the written form of a target decides nothing. The
# same protected file reached from the knowledge area by a relative path, an
# absolute path with `..`, or a symlink alias is refused; an unrelated file in
# the knowledge area is not.
rel = os.path.relpath(work / 'tests' / 't.py', know)
dotted = str(know / '..' / work.name / 'tests' / 't.py')
alias = know / 'alias'
os.symlink(work, alias)
via_alias = str(alias / 'tests' / 't.py')
denies = [deny(hook('pre-tool', sid, know, hook_event_name='PreToolUse', tool_name='Edit', tool_input={'file_path': p}))
          for p in (rel, dotted, via_alias)]
unrelated = hook('pre-tool', sid, know, hook_event_name='PreToolUse', tool_name='Edit', tool_input={'file_path': str(know / 'INDEX.md')})
check('equivalent_spellings_of_a_protected_target_are_all_refused', denies == ['deny', 'deny', 'deny'] and unrelated == '')

# Codex #344 F1, reconciled with explicit-task-selection-v1: a named event is
# the host's attribution and never the bound task's; an unnamed event is the
# bound task's wherever it comes from; neither task may quote the other's words.
aid = json.loads(run(['--json', 'start', '--new-task'], '', work) or '{}').get('work_id')
run(['--json', '--work-id', aid, 'memory', 'save', '--merge'], json.dumps({'objective': 'EXPLICIT_TASK_A'}), work)
sid3 = 'host-session-3'
run(['start', '--hook'], json.dumps(dict(session_id=sid3, cwd=str(work), hook_event_name='SessionStart', source='startup')), work)
hook('user-prompt', sid3, work, hook_event_name='UserPromptSubmit', prompt='Carry the pager on.')
hook('user-prompt', sid3, work, hook_event_name='UserPromptSubmit', prompt='Use blue output for task A only.', work_id=aid)
hook('user-prompt', sid3, know, hook_event_name='UserPromptSubmit', prompt='Back to the pager, from the knowledge area.')
named = [e for e in events(sid3) if e.get('kind') == 'prompt' and e.get('text', '').startswith('Use blue')]
unnamed = [e for e in events(sid3) if e.get('kind') == 'prompt' and e.get('text', '').startswith('Back to')]
b3 = (json.loads((prefix / 'hook-state' / f'{sid3}.json').read_text()).get('task_binding') or {})
check('named_event_is_the_hosts_attribution_not_the_bindings', named and named[0].get('work_id') == aid
      and named[0].get('task_id') is None and b3.get('storage_work_id') is None
      and not any(e.get('kind') == 'task_switched' for e in events(sid3)))
check('unnamed_event_from_outside_is_the_bound_tasks', unnamed and unnamed[0].get('work_id') is None
      and unnamed[0].get('task_id') == b3.get('work_id') and unnamed[0].get('host_cwd') == str(know))
shown3 = display(hook('message-display', sid3, know, hook_event_name='MessageDisplay', delta='Ok.\nCord report:\n', final=True))
check('report_follows_the_bound_task_not_the_named_one', 'ship the pager' in shown3 and 'EXPLICIT' not in shown3)
forA = json.loads(run(['--json', '--work-id', aid, 'memory', 'save', '--merge'], json.dumps({'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'Blue output', 'quote': 'Use blue output for task A only.'}]}}), work).splitlines()[-1])
forDefault = save({'structure_delta': {'read_revision': 1, 'changes': [
    {'kind': 'requirement', 'text': 'Blue output', 'quote': 'Use blue output for task A only.'}]}})
check('task_As_words_authorize_A_only', forA.get('result') == 'pass' and 'structure_quote_not_found' in json.dumps(forDefault))
# Codex #344 final review F4: a named event from the knowledge area keeps its
# own attribution (no session task_id), so A can quote it there too.
hook('user-prompt', sid3, know, hook_event_name='UserPromptSubmit', prompt='Task A uses blue output.', work_id=aid)
namedk = [e for e in events(sid3) if e.get('kind') == 'prompt' and e.get('text', '').startswith('Task A uses')]
forA2 = json.loads(run(['--json', '--work-id', aid, 'memory', 'save', '--merge'], json.dumps({'structure_delta': {'read_revision': 1, 'changes': [
    {'kind': 'requirement', 'text': 'Blue', 'quote': 'Task A uses blue output.'}]}}), work).splitlines()[-1])
check('named_event_from_outside_keeps_its_attribution_and_authorizes_its_task', namedk and namedk[0].get('work_id') == aid
      and namedk[0].get('task_id') is None and namedk[0].get('host_cwd') == str(know) and forA2.get('result') == 'pass')

# Another Git workspace in the same session: still bound to the first task,
# and what is said there is no task's: neither the bound task nor the default
# task of that workspace can quote it. A session that starts there can.
other = box / 'other'
other.mkdir()
for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
    subprocess.run(['git', *args], cwd=other, check=True)
(other / 'f').write_text('o\n')
subprocess.run(['git', 'add', '-A'], cwd=other, check=True)
subprocess.run(['git', 'commit', '-qm', 'base'], cwd=other, check=True)
other_real = Path(os.path.realpath(other))
run(['--json', 'memory', 'save'], json.dumps({'objective': 'the other repository', 'constraints': [], 'stage': 's0',
                                             'unresolved': ['todo'], 'evidenceRefs': [], 'next': 'n0'}), other_real)
away = dict(hook_event_name='UserPromptSubmit', prompt='Poke at another repository.')
told = context(hook('user-prompt', sid, other_real, **away))
again = context(hook('user-prompt', sid, other_real, hook_event_name='UserPromptSubmit', prompt='Keep poking there.'))
logs = [d for d in (prefix / 'sessions').iterdir() if d.name.startswith(sid + '.w')]
foreign = [json.loads(l) for d in logs for l in (d / 'events.jsonl').read_text().splitlines() if l.strip()]
check('another_workspace_is_recorded_apart_and_not_tagged', logs and any(e.get('kind') == 'prompt' for e in foreign)
      and not any(e.get('task_id') for e in foreign)
      and (json.loads((prefix / 'hook-state' / f'{sid}.json').read_text()).get('task_binding') or {}).get('workspace') == str(work))

check('words_said_in_another_workspace_are_recorded_unassigned',
      [e.get('attribution') for e in foreign if e.get('kind') == 'prompt'] == ['unassigned', 'unassigned'])
check('session_bound_elsewhere_is_told_once_with_both_ways_out', str(work) in told and 'no task' in told
      and 'new session' in told and again == '')
revision = {}


def quote(cwd, words):
    out = save({'structure_delta': {'read_revision': revision.get(cwd, 0), 'changes': [
        {'kind': 'requirement', 'text': words, 'quote': words}]}}, cwd)
    revision[cwd] = out.get('structure_revision', revision.get(cwd, 0))
    return out


check('default_task_there_cannot_quote_the_visiting_sessions_words',
      'structure_quote_not_found' in json.dumps(quote(other_real, 'Poke at another repository.')))
check('bound_task_cannot_quote_words_said_in_another_workspace',
      'structure_quote_not_found' in json.dumps(save({'structure_delta': {'read_revision': 1, 'changes': [
          {'kind': 'requirement', 'text': 'Poke', 'quote': 'Poke at another repository.'}]}})))
hook('user-prompt', 'host-session-other', other_real, hook_event_name='UserPromptSubmit', prompt='Sort the other output.')
check('session_that_starts_in_that_workspace_authorizes_its_task',
      quote(other_real, 'Sort the other output.').get('result') == 'pass')
hook('user-prompt', sid, work, hook_event_name='UserPromptSubmit', prompt='Return to the pager.')
check('bound_session_back_in_its_workspace_authorizes_again',
      save({'structure_delta': {'read_revision': 1, 'changes': [
          {'kind': 'requirement', 'text': 'Return', 'quote': 'Return to the pager.'}]}}).get('result') == 'pass')



def repository(name, task):
    path = box / name
    path.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=path, check=True)
    (path / 'f').write_text(name + '\n')
    subprocess.run(['git', 'add', '-A'], cwd=path, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=path, check=True)
    path = Path(os.path.realpath(path))
    if task:
        run(['--json', 'memory', 'save'], json.dumps({'objective': name, 'constraints': [], 'stage': 's0',
                                                     'unresolved': ['todo'], 'evidenceRefs': [], 'next': 'n0'}), path)
    return path


def say(sid, cwd, words):
    return context(hook('user-prompt', sid, cwd, hook_event_name='UserPromptSubmit', prompt=words))


third = repository('third', True)
round_trip = [say(sid, third, 'Look at the third repository.'), say(sid, other_real, 'Look at the other one again.'),
              say(sid, third, 'And the third again.')]
check('session_is_told_once_per_workspace_across_a_round_trip',
      str(work) in round_trip[0] and round_trip[1:] == ['', ''])

# The hook state is lost after the session was bound: its log still says it
# was, so words said elsewhere are not the default task's there.
lost = 'host-session-lost'
say(lost, work, 'Start on the pager here.')
(prefix / 'hook-state' / f'{lost}.json').unlink()
lost_told = say(lost, other_real, 'Rename the other module.')
lost_rows = [json.loads(l) for d in (prefix / 'sessions').iterdir() if d.name.startswith(lost + '.w')
             for l in (d / 'events.jsonl').read_text().splitlines() if l.strip()]
check('words_said_elsewhere_after_the_binding_state_was_lost_are_unassigned',
      [e.get('attribution') for e in lost_rows if e.get('kind') == 'prompt'] == ['unassigned']
      and 'cannot be verified' in lost_told
      and 'structure_quote_not_found' in json.dumps(quote(other_real, 'Rename the other module.')))

# A never-bound session whose log can no longer be read whole: unassigned,
# and the notice does not claim a binding that never existed.
torn = 'host-session-torn-log'
empty_torn = repository('empty-torn', False)
say(torn, empty_torn, 'Nothing is saved here either.')
with (prefix / 'sessions' / torn / 'events.jsonl').open('ab') as f:
    f.write(b'{"kind":')
torn_told = say(torn, other_real, 'Reorder the other imports.')
torn_rows = [json.loads(l) for d in (prefix / 'sessions').iterdir() if d.name.startswith(torn + '.w')
             for l in (d / 'events.jsonl').read_text().splitlines() if l.strip()]
check('unreadable_log_keeps_words_unassigned_without_claiming_a_binding',
      [e.get('attribution') for e in torn_rows if e.get('kind') == 'prompt'] == ['unassigned']
      and 'cannot be verified' in torn_told and 'new session' in torn_told
      and 'was bound' not in torn_told and 'bound task' not in torn_told)
check('lost_state_notice_does_not_claim_more_than_it_knows',
      'was bound' not in lost_told and 'bound task' not in lost_told and 'new session' in lost_told)

# A session that never bound (it began where no task is saved) is not held
# to a binding it never had.
empty = repository('empty', False)
never = 'host-session-never-bound'
say(never, empty, 'Nothing is saved here yet.')
never_told = say(never, other_real, 'Tidy the other readme.')
check('never_bound_session_speaking_elsewhere_is_left_as_it_was',
      never_told == '' or 'no task' not in never_told)
check('never_bound_sessions_words_are_not_marked_unassigned', not any(
    e.get('attribution') == 'unassigned'
    for d in (prefix / 'sessions').iterdir() if d.name.startswith(never + '.w')
    for l in (d / 'events.jsonl').read_text().splitlines() if l.strip() for e in [json.loads(l)]))

# C03: a session that first appears in the knowledge area, never bound.
sid2 = 'host-session-2'
first = context(hook('user-prompt', sid2, know, hook_event_name='UserPromptSubmit', prompt='Let us talk about the roadmap.'))
second = context(hook('user-prompt', sid2, know, hook_event_name='UserPromptSubmit', prompt='And the budget.'))
check('unbound_session_is_told_once', 'not a Cord workspace' in first and 'bound to no task' in first and second == '')
shown2 = display(hook('message-display', sid2, know, hook_event_name='MessageDisplay', delta='Sure.\nCord report:\n', final=True))
check('unbound_report_line_is_a_sentence_not_empty', 'not a Cord workspace' in shown2 and 'no report for this turn' in shown2)
check('unbound_session_recorded_nothing_for_the_task', not any(e.get('task_id') for e in events(sid2)) and not (prefix / 'sessions' / sid2).exists())
check('unbound_tool_hook_is_silent', hook('pre-tool', sid2, know, hook_event_name='PreToolUse', tool_name='Edit',
                                          tool_input={'file_path': str(know / 'INDEX.md')}) == '')

# W1 follow-up: after an upgrade the recovery memory_start names the bound
# default task by its stable id. That is this default task, not an explicit
# selection of an unknown one: the call stays attributed to the task and the
# session's automatic save at Stop is not refused (task_selection_required).
def recover(sid, work_id):
    run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')), work)
    hook('user-prompt', sid, work, hook_event_name='UserPromptSubmit', prompt='Continue after the upgrade.')
    task = (json.loads((prefix / 'hook-state' / f'{sid}.json').read_text()).get('task_binding') or {}).get('work_id')
    hook('post-tool', sid, work, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start',
         tool_use_id=sid + '-start', tool_input={'workspace': str(work), 'work_id': work_id or task},
         tool_response='{"result":"ready"}')
    hook('post-tool', sid, work, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id=sid + '-bash',
         tool_input={'command': 'printf recovered'}, tool_response={'stdout': 'recovered', 'stderr': '', 'exit_code': 0})
    hook('stop', sid, work, hook_event_name='Stop', stop_hook_active=False)
    state = json.loads((prefix / 'hook-state' / f'{sid}.json').read_text())
    start = [e for e in events(sid) if e.get('name') == 'mcp__cord-memory__memory_start']
    return task, state, start

task5, state5, start5 = recover('host-recover', None)
check('recovery_start_naming_the_bound_default_stays_the_tasks', start5 and start5[0].get('task_id') == task5
      and 'requested_work_id' not in start5[0] and start5[0].get('attribution') != 'unassigned')
check('recovery_start_does_not_block_the_automatic_save', state5.get('auto_saves', 0) >= 1
      and state5.get('auto_save_refusal_said') != 'task_selection_required')
_, state6, start6 = recover('host-recover-unknown', 'work-' + 'f' * 32)
check('an_unknown_task_id_is_still_unassigned', start6 and start6[0].get('attribution') == 'unassigned'
      and start6[0].get('requested_work_id') == 'work-' + 'f' * 32)

# A canonical default alias is still an explicit request, even though its
# storage selection has no work_id. CLI B must not override event/tool A.
def recovery_event(sid, tool_id, event_id=None, cli_id=None):
    payload = dict(session_id=sid, cwd=str(work), hook_event_name='PostToolUse',
                   tool_name='mcp__cord-memory__memory_start', tool_use_id=sid + '-check-' + str(len(events(sid))),
                   tool_input={'workspace': str(work), 'work_id': tool_id},
                   tool_response={'result': 'ready'})
    if event_id is not None:
        payload['work_id'] = event_id
    args = (['--work-id', cli_id] if cli_id else []) + ['hook', 'post-tool']
    run(args, json.dumps(payload), work)
    return [e for e in events(sid) if e.get('name') == 'mcp__cord-memory__memory_start'][-1]

for label, event_id, tool_id, cli_id in [
    ('tool_alias_conflicts_with_cli_task', None, task5, aid),
    ('event_alias_conflicts_with_cli_task', task5, task5, aid),
    ('default_alias_conflicts_with_tool_task', task5, aid, None),
]:
    event = recovery_event('host-recover', tool_id, event_id, cli_id)
    check(label, event.get('attribution') == 'unassigned'
          and event.get('attribution_error') == 'work_id_conflict'
          and event.get('work_id') is None and event.get('requested_tool_work_id') == tool_id)
event = recovery_event('host-recover', aid, aid, aid)
check('matching_explicit_selections_still_belong_to_the_explicit_task',
      event.get('work_id') == aid and event.get('task_id') is None
      and event.get('attribution') != 'unassigned')
check('conflicting_recovery_does_not_rebind_the_session',
      json.loads((prefix / 'hook-state' / 'host-recover.json').read_text())['task_binding']['work_id'] == task5)

# Codex #344 F2 (last: it replaces the workspace's default task). A session
# bound to the old default does not follow the new one after start --fresh.
sid4 = 'host-session-4'
run(['start', '--hook'], json.dumps(dict(session_id=sid4, cwd=str(work), hook_event_name='SessionStart', source='startup')), work)
hook('user-prompt', sid4, work, hook_event_name='UserPromptSubmit', prompt='Carry the old default on.')
old_id = (json.loads((prefix / 'hook-state' / f'{sid4}.json').read_text()).get('task_binding') or {}).get('work_id')
run(['--json', 'start', '--fresh'], '', work)
run(['--json', 'memory', 'save'], json.dumps({'objective': 'NEW_DEFAULT', 'constraints': [], 'stage': 's0', 'unresolved': [], 'evidenceRefs': [], 'next': 'n'}), work)
told = context(hook('user-prompt', sid4, know, hook_event_name='UserPromptSubmit', prompt='Allow blue output for the old task only.'))
again = context(hook('user-prompt', sid4, know, hook_event_name='UserPromptSubmit', prompt='Anything else?'))
shown4 = display(hook('message-display', sid4, know, hook_event_name='MessageDisplay', delta='Hm.\nCord report:\n', final=True))
stale_rec = [e for e in events(sid4) if e.get('kind') == 'prompt' and e.get('text', '').startswith('Allow blue')]
check('stale_binding_is_told_once_and_not_followed', 'ended or been replaced' in told and again == ''
      and 'ended or been replaced' in shown4 and 'NEW_DEFAULT' not in shown4
      and stale_rec and stale_rec[0].get('attribution') == 'unassigned'
      and (json.loads((prefix / 'hook-state' / f'{sid4}.json').read_text()).get('task_binding') or {}).get('work_id') == old_id)
newq = save({'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'Blue', 'quote': 'Allow blue output for the old task only.'}]}})
check('new_default_cannot_quote_the_stale_sessions_words', 'structure_quote_not_found' in json.dumps(newq))

# The same alias normalization must still reject ended/replaced generations.
event = recovery_event(sid4, old_id)
check('recovery_alias_cannot_follow_a_replaced_default',
      event.get('attribution') == 'unassigned'
      and event.get('attribution_error') == 'task_binding_stale' and event.get('work_id') is None)
closed_sid = 'host-recover-closed'
run(['start', '--hook'], json.dumps(dict(session_id=closed_sid, cwd=str(work), hook_event_name='SessionStart', source='startup')), work)
hook('user-prompt', closed_sid, work, hook_event_name='UserPromptSubmit', prompt='Continue the new default.')
closed_id = json.loads((prefix / 'hook-state' / f'{closed_sid}.json').read_text())['task_binding']['work_id']
run(['--json', 'memory', 'close', '--carry-over'], '', work)
event = recovery_event(closed_sid, closed_id)
check('recovery_alias_cannot_reopen_a_closed_default',
      event.get('attribution') == 'unassigned'
      and event.get('attribution_error') == 'task_binding_stale' and event.get('work_id') is None)

(box / 'counts').write_text(f'{sum(checks)} {sum(not c for c in checks)}\n')
PY
then
  read ok bad <"$BOX/counts"
else
  bad=1
fi
printf 'summary pass=%s failed=%s\n' "${ok:-0}" "$bad"
[ "$bad" -eq 0 ]
