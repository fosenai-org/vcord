#!/usr/bin/env python3
"""Host sessions around a default-task registration, through the real CLI, MCP
and hook entries on an isolated prefix. No live host is involved."""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import select
import subprocess


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--native-dir', type=Path, required=True)
    ap.add_argument('--output', type=Path, required=True)
    a = ap.parse_args()
    root = Path(__file__).resolve().parents[3]
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    prefix = out / 'prefix'
    home = prefix / 'home'
    home.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith(('CORD_PLG_', 'PLG_TEST_'))}
    env.update(HOME=str(home), CORD_PLG_PREFIX=str(prefix), PLG_TEST_NATIVE_DIR=str(a.native_dir.resolve()),
               GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
    subprocess.run(['sh', '-eu', '-c', '''ROOT=$1; PREFIX=$2
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=registered-hooks\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
''', 'setup', str(root), str(prefix)], env=env, check=True, timeout=120)
    cli = str(prefix / 'bin/cord-plg')
    checks = []
    servers = []

    def check(name, ok, detail=None):
        checks.append(bool(ok))
        print(('ok ' if ok else 'not ok ') + name + ('' if ok else ' ' + str(detail)[:1200]), flush=True)

    def run(ws, argv, payload=None):
        p = subprocess.run([str(v) for v in argv], cwd=ws, env=env, text=True, capture_output=True, timeout=180,
                           input=json.dumps(payload) if payload is not None else None)
        try:
            return p.returncode, json.loads(p.stdout)
        except ValueError:
            return p.returncode, dict(text=p.stdout, stderr=p.stderr)

    def hook(ws, sid, kind, **extra):
        return run(ws, [cli, 'hook', kind], dict(session_id=sid, cwd=str(ws), **extra))

    def state(sid):
        path = prefix / 'hook-state' / (sid + '.json')
        return json.loads(path.read_text()) if path.exists() else {}

    def prompt(ws, sid, text):
        rc, reply = hook(ws, sid, 'user-prompt', hook_event_name='UserPromptSubmit', prompt=text)
        assert rc == 0, reply
        return reply.get('hookSpecificOutput', {}).get('additionalContext', '')

    def recorded(sid, text):
        path = prefix / 'sessions' / sid / 'events.jsonl'
        events = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
        return next(e for e in reversed(events) if e.get('text') == text)

    def logged(sid):
        path = prefix / 'sessions' / sid / 'events.jsonl'
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    @contextlib.contextmanager
    def turn_taken(sid):
        path = prefix / 'hook-state' / (sid + '.turn')
        with open(os.open(path, os.O_RDWR | os.O_CREAT, 0o600), 'r+') as holder:
            fcntl.flock(holder, fcntl.LOCK_EX)
            yield

    def binding_rows(sid):
        return {kind: [e.get('task_id') for e in logged(sid) if e.get('kind') == kind]
                for kind in ('task_bind_attempted', 'task_bound')}

    def relation(receipt, words):
        capsule = json.loads(Path(receipt['capsule_locator'].removeprefix('file://')).read_text())
        return next(r for r in capsule['structure']['relations'] if r['source'].get('quote') == words)

    def coordinates(sid, words):
        line, event = next((n, e) for n, e in enumerate(logged(sid), 1) if e.get('text') == words)
        return dict(session=sid, line=line, prompt_sha256=event['sha256'])

    def save(ws, wid, payload):
        return run(ws, [cli, '--json', '--work-id', wid, 'memory', 'save', '--merge'], payload)

    def revision(ws, wid):
        rc, receipt = save(ws, wid, dict(next='read the current revision'))
        assert rc == 0, receipt
        capsule = json.loads(Path(receipt['capsule_locator'].removeprefix('file://')).read_text())
        return capsule['structure']['revision']

    def quote(ws, wid, words):
        return save(ws, wid, dict(structure_delta=dict(read_revision=revision(ws, wid), changes=[
            dict(kind='requirement', text=words, quote=words)])))

    def memory_start(ws, **arguments):
        log = (out / f'mcp-{len(servers)}.stderr').open('w')
        server = subprocess.Popen([cli, 'mcp'], cwd=ws, env=env, text=True, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=log)
        servers.append((server, log))

        def rpc(i, method, params):
            server.stdin.write(json.dumps(dict(jsonrpc='2.0', id=i, method=method, params=params)) + '\n')
            server.stdin.flush()
            assert select.select([server.stdout], [], [], 180)[0], 'MCP response deadline'
            return json.loads(server.stdout.readline())
        rpc(1, 'initialize', dict(protocolVersion='2025-06-18', capabilities={},
                                  clientInfo=dict(name='acceptance', version='0')))
        server.stdin.write(json.dumps(dict(jsonrpc='2.0', method='notifications/initialized')) + '\n')
        server.stdin.flush()
        return rpc(2, 'tools/call', dict(name='memory_start', arguments=arguments)).get('result', {})

    def receipt(ws, sid, response, wid, call):
        return hook(ws, sid, 'post-tool', hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start',
                    tool_use_id=call, tool_input=dict(workspace=str(ws), work_id=wid), tool_response=response)

    def repository(path):
        path.mkdir()
        for args in [('init', '-q'), ('config', 'user.name', 'fixture'), ('config', 'user.email', 'fixture@example.invalid')]:
            subprocess.run(['git', '-C', str(path), *args], env=env, check=True, capture_output=True)
        (path / 'f').write_text('fixture\n')
        for args in [('add', 'f'), ('-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture')]:
            subprocess.run(['git', '-C', str(path), *args], env=env, check=True, capture_output=True)

    fields = dict(objective='registered task', constraints=[], stage='progress', unresolved=[], evidenceRefs=[],
                  next='continue')
    empty_ask = 'read_revision 0'
    notification = '<task-notification>\n<task-id>t1</task-id>\n</task-notification>'
    try:
        work = out / 'a'
        peer = out / 'b'
        plain = out / 'plain'
        repository(work)
        repository(plain)
        subprocess.run(['git', '-C', str(work), 'worktree', 'add', '-qb', 'peer', str(peer)], env=env, check=True,
                       capture_output=True)
        rc, saved = run(work, [cli, '--json', 'memory', 'save'], fields)
        assert rc == 0, saved
        run(work, [cli, 'start', '--hook'], dict(session_id='old', cwd=str(work), hook_event_name='SessionStart'))
        prompt(work, 'old', 'Keep the output sorted.')
        prompt(work, 'idle', 'Words of a window that never selects again.')
        hook(work, 'idle', 'post-tool', hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='idle-1',
             tool_input=dict(command='true'), tool_response=dict(exit_code=0))
        rc, started = run(work, [cli, '--json', 'start'])
        assert rc == 0, started
        wid = recorded('old', 'Keep the output sorted.').get('task_id')
        assert wid, recorded('old', 'Keep the output sorted.')
        rc, structured = run(work, [cli, '--json', 'memory', 'save', '--merge'], dict(structure_delta=dict(
            read_revision=0, changes=[dict(kind='requirement', text='Sorted output', quote='Keep the output sorted.')])))
        assert rc == 0, structured
        rc, latest = run(work, [cli, '--json', 'start'])
        head = latest['continuation']['capsule_sha256']
        register = [cli, '--json', 'memory', 'register-task', '--workspace', work, '--work-id', wid,
                    '--expected-capsule', head]
        rc, preview = run(work, [*register, '--dry-run'])
        assert rc == 0, preview
        rc, registered = run(work, [*register, '--apply-plan', preview['plan_sha256']])
        assert rc == 0, registered

        # The session bound before registration.
        gap = 'Words before the old window selects again.'
        early = prompt(work, 'old', notification)
        forwarded = prompt(work, 'old', '<agent-message from="worker">done</agent-message>')
        told = prompt(work, 'old', gap)
        check('notification_does_not_take_the_old_sessions_notice',
              wid not in early and recorded('old', notification).get('kind') == 'host_notification', early)
        check('another_agents_message_does_not_take_the_old_sessions_notice', wid not in forwarded, forwarded)
        event = recorded('old', gap)
        check('old_session_names_the_registered_task_and_the_way_back',
              wid in told and 'memory_start' in told and str(work) in told and empty_ask not in told, told)
        check('old_session_words_before_reselection_stay_unassigned',
              event.get('attribution') == 'unassigned' and event.get('attribution_error') == 'task_binding_registered'
              and event.get('task_id') is None and event.get('work_id') is None, event)
        rc, stopped = hook(work, 'old', 'stop', hook_event_name='Stop', stop_hook_active=False)
        said = stopped.get('systemMessage', '')
        check('old_session_stop_names_the_registered_task', wid in said and 'memory_start' in said, stopped)
        rc, shown = hook(work, 'old', 'message-display', hook_event_name='MessageDisplay',
                         delta='Done.\nCord report:\n', final=True)
        shown = shown.get('hookSpecificOutput', {}).get('displayContent', '')
        check('old_session_report_line_names_the_registered_task',
              wid in shown and 'memory_start' in shown and 'ended or been replaced' not in shown, shown)
        rc, edit = hook(work, 'old', 'pre-tool', hook_event_name='PreToolUse', tool_name='Edit', tool_use_id='edit',
                        tool_input=dict(file_path=str(work / 'f'), old_string='a', new_string='b'))
        edit = edit.get('hookSpecificOutput', {})
        why = edit.get('permissionDecisionReason', '')
        check('old_session_edit_is_paused_with_the_way_back', edit.get('permissionDecision') == 'deny'
              and 'task_binding_registered' in why and wid in why and 'memory_start' in why, edit)
        failed = dict(memory_start(work, workspace=str(work), work_id=wid), isError=True)
        receipt(work, 'old', failed, wid, 'failed-start')
        prompt(work, 'old', 'Words after a failed selection.')
        check('failed_selection_receipt_does_not_bind',
              recorded('old', 'Words after a failed selection.').get('attribution') == 'unassigned',
              recorded('old', 'Words after a failed selection.'))
        chosen = memory_start(work, workspace=str(work), work_id=wid)
        assert not chosen.get('isError'), chosen
        receipt(work, 'old', chosen, wid, 'old-start')
        later = 'Old window words after selecting again.'
        prompt(work, 'old', later)
        event = recorded('old', later)
        check('old_session_binds_after_the_verified_receipt',
              event.get('work_id') == wid and event.get('attribution') != 'unassigned', event)
        rc, accepted = quote(work, wid, later)
        check('old_session_words_after_reselection_authorize_structure', rc == 0, accepted)
        rc, refused = quote(work, wid, gap)
        check('words_from_the_unbound_gap_are_not_adopted', rc != 0 and 'structure_quote' in json.dumps(refused),
              refused)

        # A session that starts after registration, at the source worktree.
        rc, opened = run(work, [cli, 'start', '--hook'],
                         dict(session_id='new', cwd=str(work), hook_event_name='SessionStart'))
        check('new_session_start_at_the_source_worktree_shows_the_registered_task',
              rc == 0 and 'result: ready' in opened.get('text', '') and wid in opened.get('text', ''), opened)
        check('new_session_start_is_not_failed_by_a_session_left_from_before_registration',
              opened.get('stderr') == '', opened)
        check('new_session_start_does_not_bind_the_session', 'task_binding' not in state('new'), state('new'))
        rc, again = run(work, [cli, 'start', '--hook'],
                        dict(session_id='new', cwd=str(work), hook_event_name='SessionStart'))
        check('second_start_before_the_first_instruction_shows_the_registered_task_again',
              rc == 0 and 'result: ready' in again.get('text', '') and wid in again.get('text', '')
              and 'task_binding' not in state('new'), again)
        bound_before = prefix / 'hook-state' / 'idle.json'
        whole = bound_before.read_bytes()
        selections = [e for e in logged('idle') if e.get('kind') == 'work_selected']
        bound_before.write_bytes(whole[:len(whole) // 2])
        rc, unreadable = run(work, [cli, 'start', '--hook'],
                             dict(session_id='idle', cwd=str(work), hook_event_name='SessionStart'))
        bound_before.write_bytes(whole)
        check('session_start_with_an_unreadable_binding_selects_nothing',
              rc != 0 and 'result: ready' not in unreadable.get('text', '')
              and [e for e in logged('idle') if e.get('kind') == 'work_selected'] == selections, unreadable)

        def starts_without_selecting(content):
            if content is None:
                bound_before.unlink()
            else:
                bound_before.write_bytes(content)
            rc, reply = run(work, [cli, 'start', '--hook'],
                            dict(session_id='idle', cwd=str(work), hook_event_name='SessionStart'))
            bound_before.write_bytes(whole)
            return (rc != 0 and 'result: ready' not in reply.get('text', '')
                    and [e for e in logged('idle') if e.get('kind') == 'work_selected'] == selections), reply

        check('session_bound_before_registration_has_a_recorded_binding',
              isinstance(json.loads(whole).get('task_binding'), dict)
              and any(e.get('kind') == 'task_bound' for e in logged('idle')), whole)
        nulled = dict(json.loads(whole), task_binding=None)
        check('session_start_with_a_null_binding_selects_nothing',
              *starts_without_selecting(json.dumps(nulled, sort_keys=True, separators=(',', ':')).encode()))
        check('session_start_with_a_lost_state_and_a_recorded_binding_selects_nothing',
              *starts_without_selecting(None))
        rc, elsewhere = run(peer, [cli, 'start', '--hook'],
                            dict(session_id='peer-start', cwd=str(peer), hook_event_name='SessionStart'))
        check('session_start_at_another_worktree_does_not_show_the_registered_task',
              wid not in elsewhere.get('text', ''), elsewhere)
        first = 'New window first words.'
        early = prompt(work, 'new', notification)
        check('notification_does_not_take_the_new_sessions_notice', early == '', early)
        forwarded = prompt(work, 'new', '<cross-session-message from="peer">done</cross-session-message>')
        check('another_sessions_message_does_not_take_the_new_sessions_notice', wid not in forwarded, forwarded)
        told = prompt(work, 'new', first)
        event = recorded('new', first)
        check('new_session_first_words_bind_the_session_to_the_registered_task',
              state('new').get('task_binding', {}).get('work_id') == wid
              and binding_rows('new') == dict(task_bind_attempted=[wid], task_bound=[wid]),
              (state('new'), binding_rows('new')))
        check('new_session_first_words_receive_the_task_structure', 'Sorted output' in told, told)
        check('new_session_is_not_told_the_task_has_no_structure', empty_ask not in told, told)
        check('new_session_is_not_told_its_words_belong_to_no_task', 'assigned to no task' not in told, told)
        check('new_session_first_words_are_recorded_for_the_task',
              event.get('task_id') == wid and event.get('attribution') != 'unassigned', event)
        again = prompt(work, 'new', 'New window second words.')
        check('unselected_session_is_told_once_and_never_asked_for_a_first_structure',
              wid not in again and empty_ask not in again, again)
        check('new_session_second_words_do_not_repeat_the_structure', 'Sorted output' not in again, again)
        rc, accepted = quote(work, wid, first)
        check('new_session_first_words_authorize_structure_before_any_selection',
              rc == 0 and relation(accepted, first)['accepted'] == 'accepted'
              and coordinates('new', first).items() <= relation(accepted, first)['source'].items(),
              (accepted, coordinates('new', first)))
        receipt(work, 'new', chosen, wid, 'new-start')
        later = 'New window words after selecting.'
        prompt(work, 'new', later)
        event = recorded('new', later)
        check('new_session_binds_after_the_verified_receipt',
              event.get('work_id') == wid and event.get('attribution') != 'unassigned', event)
        rc, accepted = quote(work, wid, later)
        check('new_session_words_after_selection_authorize_structure', rc == 0, accepted)
        check('explicit_selection_after_the_first_words_keeps_the_same_task',
              state('new').get('task_binding', {}).get('work_id') == wid, state('new'))

        mixed = 'Please check this <pasted_content>Pasted demand.</pasted_content>'
        prompt(work, 'pasted', mixed)
        check('instruction_with_pasted_material_binds_the_session',
              state('pasted').get('task_binding', {}).get('work_id') == wid
              and recorded('pasted', mixed).get('task_id') == wid, (state('pasted'), recorded('pasted', mixed)))
        rc, cited = quote(work, wid, 'Pasted demand.')
        material = relation(cited, 'Pasted demand.') if rc == 0 else {}
        check('pasted_material_is_not_the_users_authorization',
              material.get('accepted') == 'proposed' and material.get('source', {}).get('kind') == 'material',
              (cited, material))

        # The worktree is not recognizable for one instruction, then is.
        wrapper = out / 'wrapper'
        wrapper.mkdir()
        moved = work / '.git-away'
        (wrapper / 'git').write_text(f"""#!/bin/sh
case "$*" in *"--show-toplevel --git-common-dir"*)
  if [ -d '{work}/.git' ]; then /bin/mv '{work}/.git' '{moved}' || exit 90; fi;;
esac
exec /usr/bin/git "$@"
""")
        (wrapper / 'git').chmod(0o755)
        path = env['PATH']
        env['PATH'] = f'{wrapper}:{path}'
        try:
            told = prompt(work, 'vanished', 'Words while the worktree is not recognizable.')
            vanished = moved.exists()
        finally:
            env['PATH'] = path
            if moved.exists():
                moved.rename(work / '.git')
        check('unrecognizable_worktree_is_not_asked_for_a_first_structure', vanished and empty_ask not in told
              and state('vanished').get('structure_first_asked') is not True, told)
        lost = recorded('vanished', 'Words while the worktree is not recognizable.')
        check('words_at_an_unrecognizable_worktree_are_recorded_unassigned', lost.get('attribution') == 'unassigned', lost)
        back = 'Words once the worktree is back.'
        prompt(work, 'vanished', back)
        rc, accepted = quote(work, wid, back)
        check('words_once_the_worktree_is_back_bind_and_authorize_structure',
              recorded('vanished', back).get('task_id') == wid and rc == 0, (recorded('vanished', back), accepted))
        receipt(work, 'vanished', chosen, wid, 'vanished-start')
        later = 'Vanished window words after selecting.'
        prompt(work, 'vanished', later)
        rc, accepted = quote(work, wid, later)
        check('words_after_selection_at_the_recovered_worktree_authorize_structure', rc == 0, accepted)
        rc, refused = quote(work, wid, 'Words while the worktree is not recognizable.')
        check('words_at_an_unrecognizable_worktree_are_not_adopted',
              rc != 0 and 'structure_quote' in json.dumps(refused), refused)

        # The workspace cannot be identified for one instruction, then can.
        shim = out / 'shim'
        shim.mkdir()
        fired = shim / 'fired'
        (shim / 'git').write_text(f"""#!/bin/sh
case "$*" in *"--show-toplevel --git-common-dir"*)
  if [ ! -e '{fired}' ]; then /usr/bin/touch '{fired}'; /bin/ln -s missing '{work}/cord-basis.json'; fi;;
esac
exec /usr/bin/git "$@"
""")
        (shim / 'git').chmod(0o755)
        path = env['PATH']
        env['PATH'] = f'{shim}:{path}'
        try:
            told = prompt(work, 'unreadable', 'Words while the workspace cannot be identified.')
        finally:
            env['PATH'] = path
            (work / 'cord-basis.json').unlink(missing_ok=True)
        check('unidentified_workspace_is_not_asked_for_a_first_structure', fired.exists() and empty_ask not in told
              and state('unreadable').get('structure_first_asked') is not True, told)
        lost = recorded('unreadable', 'Words while the workspace cannot be identified.')
        check('words_at_an_unidentified_workspace_are_recorded_unassigned', lost.get('attribution') == 'unassigned', lost)
        back = 'Words once the workspace is readable.'
        prompt(work, 'unreadable', back)
        rc, accepted = quote(work, wid, back)
        check('words_once_the_workspace_is_readable_bind_and_authorize_structure',
              recorded('unreadable', back).get('task_id') == wid and rc == 0, (recorded('unreadable', back), accepted))
        rc, refused = quote(work, wid, 'Words while the workspace cannot be identified.')
        check('words_at_an_unidentified_workspace_are_not_adopted',
              rc != 0 and 'structure_quote' in json.dumps(refused), refused)

        # The task is chosen but the session cannot keep the binding.
        full = prefix / 'hook-state' / 'full.json'
        full.write_text(json.dumps(dict(padding='x' * 65400)))
        full.chmod(0o600)
        unkept = 'Words while the binding cannot be kept.'
        prompt(work, 'full', unkept)
        event = recorded('full', unkept)
        check('words_whose_binding_was_not_kept_are_recorded_unassigned',
              event.get('attribution') == 'unassigned' and event.get('task_id') is None
              and 'task_binding' not in state('full'), (event, sorted(state('full'))))
        check('an_attempt_that_was_not_kept_is_not_recorded_as_bound',
              binding_rows('full') == dict(task_bind_attempted=[wid], task_bound=[]), binding_rows('full'))
        rc, refused = quote(work, wid, unkept)
        check('words_whose_binding_was_not_kept_cannot_be_quoted',
              rc != 0 and 'structure_quote' in json.dumps(refused), refused)
        full.unlink()
        kept = 'Words once the binding can be kept.'
        prompt(work, 'full', kept)
        rc, accepted = quote(work, wid, kept)
        check('words_once_the_binding_is_kept_authorize_structure',
              recorded('full', kept).get('task_id') == wid and rc == 0, (recorded('full', kept), accepted))
        check('the_binding_that_was_kept_is_recorded_once',
              binding_rows('full') == dict(task_bind_attempted=[wid, wid], task_bound=[wid]), binding_rows('full'))
        rc, refused = quote(work, wid, unkept)
        check('words_whose_binding_was_not_kept_are_not_adopted',
              rc != 0 and 'structure_quote' in json.dumps(refused), refused)

        # The binding's record cannot be written: the binding is not kept.
        run(work, [cli, 'start', '--hook'], dict(session_id='torn', cwd=str(work), hook_event_name='SessionStart'))
        log = prefix / 'sessions' / 'torn' / 'events.jsonl'
        log.chmod(0o400)
        torn = 'Words while the binding record cannot be written.'
        try:
            hook(work, 'torn', 'user-prompt', hook_event_name='UserPromptSubmit', prompt=torn)
        finally:
            log.chmod(0o600)
        check('binding_is_not_kept_without_its_record',
              'task_binding' not in state('torn') and not [e for e in logged('torn') if e.get('text') == torn],
              (sorted(state('torn')), logged('torn')))
        prompt(work, 'torn', torn)
        check('the_instruction_sent_again_binds_once',
              binding_rows('torn') == dict(task_bind_attempted=[wid], task_bound=[wid])
              and [e.get('task_id') for e in logged('torn') if e.get('text') == torn] == [wid], logged('torn'))

        # Two instructions of one new session arrive together, three times over.
        pairs = []
        for n in range(3):
            sid = f'pair-{n}'
            words = [f'Together {n} first.', f'Together {n} second.']
            running = [subprocess.Popen(
                [cli, 'hook', 'user-prompt'], cwd=work, env=env, text=True, stdin=subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE) for _ in words]
            for process, text in zip(running, words):
                process.stdin.write(json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='UserPromptSubmit',
                                                    prompt=text)))
            for process in running:
                process.stdin.close()
            replies = [process.stdout.read() for process in running]
            assert all(process.wait(timeout=180) == 0 for process in running), replies
            pairs.append(dict(
                rows=binding_rows(sid),
                tasks=[next((e.get('task_id') for e in logged(sid) if e.get('text') == text), None) for text in words],
                told=sum('Sorted output' in reply for reply in replies),
                delivered=sum(e.get('kind') == 'structure_delivered' for e in logged(sid))))
        check('instructions_arriving_together_bind_the_session_once',
              all(p['rows'] == dict(task_bind_attempted=[wid], task_bound=[wid]) and p['tasks'] == [wid, wid]
                  for p in pairs), pairs)
        check('instructions_arriving_together_are_given_the_structure_once',
              all(p['told'] == 1 and p['delivered'] == 1 for p in pairs), pairs)

        # An instruction that cannot take its turn decides nothing.
        waiting = ['Words while the turn is taken.', 'Words once the turn is free.', 'More words while the turn is taken.']
        with turn_taken('held'):
            told = prompt(work, 'held', waiting[0])
        event = recorded('held', waiting[0])
        check('instruction_out_of_turn_is_recorded_unassigned_and_told',
              event.get('attribution') == 'unassigned' and event.get('attribution_error') == 'session_turn_unavailable'
              and event.get('task_id') is None and event.get('work_id') is None and 'assigned to no task' in told
              and 'Sorted output' not in told, (event, told))
        check('instruction_out_of_turn_binds_nothing',
              'task_binding' not in state('held') and binding_rows('held') == dict(task_bind_attempted=[], task_bound=[]),
              (sorted(state('held')), binding_rows('held')))
        told = prompt(work, 'held', waiting[1])
        check('instruction_in_turn_binds_and_receives_the_structure',
              recorded('held', waiting[1]).get('task_id') == wid and 'Sorted output' in told, told)
        with turn_taken('held'):
            prompt(work, 'held', waiting[2])
        check('instruction_out_of_turn_leaves_the_binding_and_what_was_delivered',
              recorded('held', waiting[2]).get('attribution') == 'unassigned'
              and state('held').get('task_binding', {}).get('work_id') == wid
              and binding_rows('held') == dict(task_bind_attempted=[wid], task_bound=[wid])
              and sum(e.get('kind') == 'structure_delivered' for e in logged('held')) == 1,
              (state('held'), logged('held')))
        rc, refused = quote(work, wid, waiting[0])
        check('instruction_out_of_turn_is_not_adopted', rc != 0 and 'structure_quote' in json.dumps(refused), refused)

        # A selection takes the same turn.
        prompt(peer, 'chooser', 'Sibling window words before selecting.')
        elsewhere = memory_start(peer, workspace=str(peer), work_id=wid)
        assert not elsewhere.get('isError'), elsewhere
        with turn_taken('chooser'):
            receipt(peer, 'chooser', elsewhere, wid, 'chooser-held')
        check('selection_out_of_turn_installs_no_binding', 'task_binding' not in state('chooser'), state('chooser'))
        receipt(peer, 'chooser', elsewhere, wid, 'chooser-free')
        check('selection_in_turn_installs_the_binding',
              state('chooser').get('task_binding', {}).get('work_id') == wid, state('chooser'))

        # Another worktree of the repository names the task itself.
        told = prompt(peer, 'sibling', 'Sibling worktree words.')
        check('other_worktree_is_not_pointed_at_the_registered_task', wid not in told, told)
        check('other_worktree_words_belong_to_no_task', recorded('sibling', 'Sibling worktree words.').get('work_id') is None,
              recorded('sibling', 'Sibling worktree words.'))

        # A default task that was never registered keeps the first-structure ask.
        rc, saved = run(plain, [cli, '--json', 'memory', 'save'], fields)
        assert rc == 0, saved
        told = prompt(plain, 'plain', 'Plain repository words.')
        check('unregistered_task_without_structure_is_still_asked',
              empty_ask in told and bool(recorded('plain', 'Plain repository words.').get('task_id')), told)

        # The registered task is closed: nothing promises a way back in.

        rc, closed = run(work, [cli, '--json', '--work-id', wid, 'memory', 'close', '--carry-over'])
        assert rc == 0, closed
        told = prompt(work, 'after-close', 'New window after the close.')
        check('closed_task_is_named_without_a_way_back_in',
              wid in told and 'closed' in told and 'memory_start' not in told and empty_ask not in told, told)
        refused = memory_start(work, workspace=str(work), work_id=wid)
        receipt(work, 'after-close', refused, wid, 'closed-start')
        prompt(work, 'after-close', 'Words after selecting the closed task.')
        check('closed_task_takes_no_words',
              recorded('after-close', 'Words after selecting the closed task.').get('work_id') is None,
              recorded('after-close', 'Words after selecting the closed task.'))
        told = prompt(work, 'idle', 'Old window after the close.')
        event = recorded('idle', 'Old window after the close.')
        check('old_session_of_a_closed_task_is_told_it_ended', event.get('attribution_error') == 'task_binding_stale'
              and 'memory_start' not in told, (told, event))
        # Saves on a second task registered from a default task, its own repository.
        second = out / 'second'
        repository(second)
        rc, saved = run(second, [cli, '--json', 'memory', 'save'], dict(fields, objective='second registered task'))
        assert rc == 0, saved
        prompt(second, 'second', 'Second task words.')
        sid = recorded('second', 'Second task words.').get('task_id')
        rc, latest = run(second, [cli, '--json', 'start'])
        register = [cli, '--json', 'memory', 'register-task', '--workspace', second, '--work-id', sid,
                    '--expected-capsule', latest['continuation']['capsule_sha256']]
        rc, preview = run(second, [*register, '--dry-run'])
        assert rc == 0, preview
        rc, registered = run(second, [*register, '--apply-plan', preview['plan_sha256']])
        assert rc == 0, registered

        def save_counters(note):
            p = subprocess.run([cli, '--json', '--work-id', sid, 'memory', 'save', '--merge'], cwd=second,
                               env=dict(env, CORD_PLG_TIMING='1'), text=True, capture_output=True, timeout=180,
                               input=json.dumps(dict(stage_note=note)))
            traces = [json.loads(line) for line in p.stderr.splitlines() if line.startswith('{"schema":"cord-plg-timing/')]
            return p.returncode, (traces[-1].get('counters', {}) if traces else {}), p.stdout

        def from_facts(rc, counted):
            return (rc == 0 and counted.get('fork_join.generation_roots', 0) >= 1
                    and counted.get('fork_join.chain_fallbacks', 0) == 0
                    and counted.get('fork_join.chain_reads', 0) == 0)

        def locator(saved):
            return Path(json.loads(saved)['capsule_locator'].removeprefix('file://'))

        save_counters('registered progress 1')
        rc, counted, saved = save_counters('registered progress 2')
        check('save_on_a_task_registered_from_the_default_reads_its_root_without_a_walk',
              from_facts(rc, counted), (counted, saved))

        # The repository's identity moves; the registration keeps naming the root.
        branch = subprocess.check_output(['git', 'branch', '--show-current'], cwd=second, env=env, text=True).strip()
        for argv in (['checkout', '-q', '--orphan', 'another-root'],
                     ['-c', 'commit.gpgsign=false', 'commit', '--allow-empty', '-qm', 'another root'],
                     ['checkout', '-q', branch]):
            subprocess.run(['git', *argv], cwd=second, env=env, check=True, capture_output=True)
        rc, moved = run(second, [cli, '--json', 'memory', 'migrate-identity', '--apply'])
        assert rc == 0 and moved.get('result') == 'pass', moved
        moved_saves = [save_counters('after the identity moved %d' % n) for n in (1, 2, 3)]
        later = [one[:2] for one in moved_saves[1:]]
        check('saves_after_an_identity_migration_read_the_root_without_a_walk',
              all(from_facts(*one) for one in later), later)

        # Facts that name another default task's root are not this task's. Later
        # saves inherit a fact, so this comes last.
        third = out / 'third'
        repository(third)
        rc, other = run(third, [cli, '--json', 'memory', 'save'], dict(fields, objective='another default root'))
        assert rc == 0, other
        other_capsule = json.loads(locator(json.dumps(other)).read_text())
        other_root = 'sha256:' + locator(json.dumps(other)).parent.name
        facts = prefix / 'workspace-checkpoints' / '.task-generation-v1'
        forged = 0
        for capsule in (locator(one[2]) for one in moved_saves[1:]):
            fact = facts / (capsule.parent.name + '.json')
            if fact.exists():
                body = json.loads(fact.read_bytes())['body']
                assert (other_capsule.get('work_id') is None
                        and other_capsule['lineage']['parent_capsule_sha256'] is None
                        and body['generation'] != other_root), (other_capsule['lineage'], body)
                body['generation'] = other_root
                raw = json.dumps(body, separators=(',', ':')).encode()
                fact.write_text(json.dumps(dict(body=body, sha256='sha256:' + hashlib.sha256(raw).hexdigest()),
                                           separators=(',', ':')))
                forged += 1
        assert forged
        rc, counted, saved = save_counters('facts name another root')
        check('facts_naming_another_default_root_fall_back_to_the_walk',
              rc == 0 and counted.get('fork_join.chain_fallbacks', 0) >= 1
              and counted.get('fork_join.chain_reads', 0) >= 1, (counted, saved))
    finally:
        for server, log in servers:
            server.stdin.close()
            try:
                server.wait(timeout=30)
            except subprocess.TimeoutExpired:
                server.terminate()
            log.close()
    good = sum(checks)
    print(f'summary pass={good} failed={len(checks) - good}')
    return len(checks) != good


if __name__ == '__main__':
    raise SystemExit(main())
