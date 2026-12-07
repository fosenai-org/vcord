#!/usr/bin/env python3
"""The user report names its task and the workspace it was read from, through
the real CLI and hook entries on an isolated prefix. No live host is involved."""
import argparse
import json
import os
from pathlib import Path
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
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=report-task-line\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
''', 'setup', str(root), str(prefix)], env=env, check=True, timeout=120)
    cli = str(prefix / 'bin/cord-plg')
    checks = []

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

    def session(ws, sid, words):
        run(ws, [cli, 'start', '--hook'], dict(session_id=sid, cwd=str(ws), hook_event_name='SessionStart'))
        rc, reply = hook(ws, sid, 'user-prompt', hook_event_name='UserPromptSubmit', prompt=words)
        assert rc == 0, reply

    def shown(ws, sid, line='Done.\nCord report:\n'):
        rc, reply = hook(ws, sid, 'message-display', hook_event_name='MessageDisplay', delta=line, final=True)
        return reply.get('hookSpecificOutput', {}).get('displayContent', '')

    def task_line(text, label):
        return next((row for row in text.splitlines() if row.startswith(f'- **{label}**')), '')

    def started_id(ws):
        rc, started = run(ws, [cli, '--json', 'start'])
        assert rc == 0, started
        return started['task']['work_id'], started['continuation']['capsule_sha256']

    def report(ws, *selection):
        rc, reply = run(ws, [cli, '--json', *selection, 'memory', 'report'])
        assert rc == 0, reply
        return reply.get('task', {})

    def fields(objective):
        return dict(objective=objective, constraints=[], stage='progress', unresolved=[], evidenceRefs=[],
                    next='continue')

    work = out / 'a'
    peer = out / 'b'
    work.mkdir()
    for args in [('init', '-q'), ('config', 'user.name', 'fixture'), ('config', 'user.email', 'fixture@example.invalid')]:
        subprocess.run(['git', '-C', str(work), *args], env=env, check=True, capture_output=True)
    (work / 'f').write_text('fixture\n')
    for args in [('add', 'f'), ('-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture'),
                 ('worktree', 'add', '-qb', 'peer', str(peer))]:
        subprocess.run(['git', '-C', str(work), *args], env=env, check=True, capture_output=True)
    work, peer = work.resolve(), peer.resolve()

    # Two worktrees of one repository, each with its own default task.
    session(work, 'en-a', 'Keep the output sorted.')
    rc, saved = run(work, [cli, '--json', 'memory', 'save'], fields('first worktree goal'))
    assert rc == 0, saved
    session(peer, 'zh-b', '把错误信息改得更清楚。')
    rc, saved = run(peer, [cli, '--json', 'memory', 'save'], fields('第二棵工作树的目标'))
    assert rc == 0, saved
    id_a, head_a = started_id(work)
    id_b, _ = started_id(peer)
    assert id_a and id_b, (id_a, id_b)
    line_a = task_line(shown(work, 'en-a'), 'Task:')
    line_b = task_line(shown(peer, 'zh-b', '完成。\nCord report：\n'), '任务：')
    check('report_names_the_task_and_workspace',
          line_a == f'- **Task:** {id_a} (the default task of workspace a)', line_a)
    check('chinese_report_names_the_task_and_workspace',
          line_b == f'- **任务：** {id_b}（工作区 b 的默认任务）', line_b)
    check('two_worktrees_default_tasks_show_different_ids', id_a != id_b, (line_a, line_b))
    check('report_data_carries_the_same_identity',
          report(work) == dict(work_id=id_a, kind='default', workspace=str(work))
          and report(peer) == dict(work_id=id_b, kind='default', workspace=str(peer)), (report(work), report(peer)))

    # A task created by id in the second worktree is neither of the defaults.
    rc, created = run(peer, [cli, '--json', 'start', '--new-task'])
    named = created.get('work_id')
    assert rc == 0 and named, created
    rc, saved = run(peer, [cli, '--json', '--work-id', named, 'memory', 'save'], fields('named task goal'))
    assert rc == 0, saved
    check('task_created_by_id_is_not_reported_as_a_default',
          report(peer, '--work-id', named) == dict(work_id=named, kind='named', workspace=str(peer)),
          report(peer, '--work-id', named))

    # Registered, the first task is one task read from either worktree.
    register = [cli, '--json', 'memory', 'register-task', '--workspace', work, '--work-id', id_a,
                '--expected-capsule', head_a]
    rc, preview = run(work, [*register, '--dry-run'])
    assert rc == 0, preview
    rc, registered = run(work, [*register, '--apply-plan', preview['plan_sha256']])
    assert rc == 0, registered
    check('registered_task_read_from_the_other_worktree_keeps_its_id',
          report(peer, '--work-id', id_a) == dict(work_id=id_a, kind='named', workspace=str(peer)),
          report(peer, '--work-id', id_a))
    check('the_other_worktrees_default_task_is_still_its_own',
          report(peer) == dict(work_id=id_b, kind='default', workspace=str(peer)), report(peer))

    print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
    raise SystemExit(0 if all(checks) else 1)


if __name__ == '__main__':
    main()
