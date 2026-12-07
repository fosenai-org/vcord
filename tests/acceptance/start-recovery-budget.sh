#!/bin/sh
# A session start records the window's opening basis before it recovers other
# sessions and never waits for a session another process holds. Its first
# screen says when it left earlier sessions unchecked, and counts only those
# it found with facts to fold. Starts at once fold each pending session once,
# and a window whose snapshot another start's fold changed gets a retry hint
# that leads back to its task; a start the host cancels after the basis
# still lets a read-only window end its first turn; a fold replayed after a
# crash does not count a fact twice.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/start-recovery.XXXXXX")")
bad=1
trap 'if [ "$bad" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=start-recovery\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

python3 -B - "$BOX" "$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")" <<'PY'
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import threading
import time

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), CORD_PLG_VERIFY_TIERS='0')
checks = []
HOST_LIMIT = 30  # Claude Code and Codex cancel a SessionStart hook here.
FIRST_SCREEN = '# Cord PLG handoff projection'
UNCHECKED = 'were not checked by this start'
COUNTED = 'ended session(s) in this workspace have facts this start did not fold'


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def invoke(args, payload=None):
    p = subprocess.run([cli, *args], cwd=work, env=env, input=payload, text=True,
                       capture_output=True, timeout=120)
    assert p.returncode == 0 and not p.stderr, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mcp(name, args):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params=dict(name=name, arguments=dict(workspace=str(work), **args)))]
    rows = invoke(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages))
    return next(json.loads(s)['result'] for s in rows.splitlines()
                if json.loads(s).get('id') == 1)


def event(sid, name, **fields):
    return json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name=name, **fields))


def start(sid):
    return invoke(['start', '--hook'], event(sid, 'SessionStart', source='startup'))


def post(sid, name, tool_input, response, n):
    invoke(['hook', 'post-tool'], event(sid, 'PostToolUse', tool_name=name,
                                        tool_use_id=f'{sid}-{n}', tool_input=tool_input,
                                        tool_response=response))


def worked(sid):
    # A window that binds to the task and changes a file: a fact to fold.
    invoke(['hook', 'user-prompt'], event(sid, 'UserPromptSubmit', prompt='Change the file'))
    (work / f'{sid}.txt').write_text(sid + '\n')
    post(sid, 'Write', dict(file_path=str(work / f'{sid}.txt')), dict(type='create'), 1)


def swept_then_cut(sid):
    # A start that marked the session killed and was cancelled before its
    # fold: the session has ended and its facts are not folded.
    directory = prefix / 'sessions' / sid
    with open(directory / 'events.jsonl', 'a') as events:
        events.write(json.dumps(dict(kind='ended', end_kind='killed', noticed_by='cut',
                                     ts='2026-12-03T00:00:00Z')) + '\n')
    data = meta(sid)
    data.update(ended='2026-12-03T00:00:00Z', end_kind='killed')
    (directory / 'meta.json').write_text(json.dumps(data))


def stop(sid):
    text = invoke(['hook', 'stop'], event(sid, 'Stop', stop_hook_active=False)).strip()
    return json.loads(text) if text else {}


def state(sid):
    path = prefix / 'hook-state' / f'{sid}.json'
    return json.loads(path.read_text()) if path.exists() else {}


def start_state(sid):
    # A start bound to a task keeps its recovery state under the task's key.
    key = f'{sid}\0{json.dumps(task)}\0null'
    path = prefix / 'hook-state' / f'task-{hashlib.sha256(key.encode()).hexdigest()}.json'
    return json.loads(path.read_text()) if path.exists() else {}


def meta(sid):
    return json.loads((prefix / 'sessions' / sid / 'meta.json').read_text())


def folds(sid):
    # Checkpoints whose stage is the fold of this session.
    marks = (f'session {sid} was killed', f'ended session {sid} had unpublished facts')
    n = 0
    for capsule in (prefix / 'workspace-checkpoints').glob('*/capsule.json'):
        stage = json.loads(capsule.read_text()).get('fields', {}).get('stage', {}).get('value')
        if isinstance(stage, str) and any(m in stage for m in marks):
            n += 1
    return n


def mentions(name):
    # How often the task's current checkpoint names a file: a fact counted
    # twice is named twice.
    digest = mcp('memory_start', dict(work_id=task, full=True))['structuredContent']['task']['capsule_sha256']
    capsule = prefix / 'workspace-checkpoints' / digest.removeprefix('sha256:') / 'capsule.json'
    return json.dumps(json.loads(capsule.read_text())['fields']).count(name)


def outcome(out):
    # What a window got: its first screen, the documented retry hint for a
    # snapshot that changed while it read (naming this task), or anything else.
    if FIRST_SCREEN in out:
        return 'first_screen'
    try:
        context = json.loads(out)['hookSpecificOutput']['additionalContext']
    except (ValueError, KeyError, TypeError):
        return 'other'
    named = re.search(r'--work-id (work-[0-9a-f]+)', context)
    if 'projection_snapshot_changed' in context and named and named.group(1) == task:
        return 'retry_hint'
    return 'other'


def recovered():
    # The hint's own read, in the same workspace, once nothing publishes: the
    # original task at its current continuation.
    p = subprocess.run([cli, '--json', 'start', '--work-id', task], cwd=work, env=env,
                       text=True, capture_output=True, timeout=120)
    try:
        reply = json.loads(p.stdout)
    except ValueError:
        return False
    current = mcp('memory_start', dict(work_id=task, full=True))['structuredContent']['task']
    return (p.returncode == 0 and reply.get('task', {}).get('work_id') == task
            and reply.get('continuation', {}).get('capsule_sha256') == current['capsule_sha256'])


class Held:
    """Another process holding a session, as a hook appending to it does."""

    def __init__(self, sid):
        self.file = open(prefix / 'sessions' / sid / '.session-v1.lock', 'a')
        fcntl.flock(self.file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def release(self):
        fcntl.flock(self.file, fcntl.LOCK_UN)
        self.file.close()


def at_once(sids):
    # Starts launched together, each under the host's limit: a start past it
    # is cancelled and its first screen never reaches the window.
    results = {}

    def one(sid):
        began = time.monotonic()
        p = subprocess.Popen([cli, 'start', '--hook'], cwd=work, env=env, text=True,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE)
        try:
            out, err = p.communicate(event(sid, 'SessionStart', source='startup'),
                                     timeout=HOST_LIMIT)
            results[sid] = (p.returncode, out, err, time.monotonic() - began)
        except subprocess.TimeoutExpired:
            p.kill()
            p.communicate()
            results[sid] = ('cancelled', '', '', time.monotonic() - began)

    threads = [threading.Thread(target=one, args=(sid,)) for sid in sids]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return results


mcp('memory_save', dict(fields=dict(objective='Recovery budget'), stage_note='Task exists', next='Work'))
latest = json.loads(invoke(['--json', 'start']))
task = latest['task']['work_id']
register = ['--json', 'memory', 'register-task', '--workspace', str(work), '--work-id', task,
            '--expected-capsule', latest['continuation']['capsule_sha256']]
plan = json.loads(invoke([*register, '--dry-run']))['plan_sha256']
invoke([*register, '--apply-plan', plan])

# (1) Three windows worked and were never stopped; a fourth start finds one
# of them held by another process. Every start sweeps the windows before it,
# so open them all first; their first event afterwards reopens them.
for sid in ('w1', 'w2', 'w3'):
    start(sid)
for sid in ('w1', 'w2', 'w3'):
    worked(sid)
held = Held('w2')
began = time.monotonic()
screen = start('x1')
waited = time.monotonic() - began
held.release()
check('busy_session_left_open', 'ended' not in meta('w2'))
check('others_swept_and_folded', meta('w1').get('end_kind') == 'killed'
      and meta('w3').get('end_kind') == 'killed' and folds('w1') == 1 and folds('w3') == 1)
check('opening_basis_recorded', state('x1').get('open_workspace_basis', {}).get('head'))
check('busy_session_not_waited_for', waited < HOST_LIMIT)
# It did not look into the held session, so it says so without a number.
check('unchecked_said_without_count', UNCHECKED in screen and COUNTED not in screen)
check('unchecked_in_state', start_state('x1').get('recovery_unchecked') is True
      and start_state('x1').get('folds_deferred') == 0)

# (2) An ended session with facts still to fold, held while a start runs:
# still unchecked, so no count; the next start folds it, once.
swept_then_cut('w2')
check('cut_session_pending', meta('w2').get('ended') and folds('w2') == 0)
held = Held('w2')
screen = start('x2')
held.release()
check('held_pending_said_unchecked', UNCHECKED in screen and COUNTED not in screen)
check('held_pending_not_folded', folds('w2') == 0)
screen = start('x3')
check('later_start_folds_it', folds('w2') == 1 and '## Not folded yet' not in screen)
check('nothing_left_in_state', start_state('x3').get('recovery_unchecked') is False
      and start_state('x3').get('folds_deferred') == 0)
start('x4')
check('folded_once', folds('w2') == 1 and folds('w1') == 1 and folds('w3') == 1)

# (3) Four starts at once over six pending sessions. Each window gets its
# basis and, inside the host's limit, either its first screen or the retry
# hint for a snapshot another window's fold changed (a known limitation);
# that hint leads back to the task. Whether the first screen arrived is a
# separate reading per window. Each pending session is folded once.
pending = [f'p{n}' for n in range(6)]
for sid in pending:
    start(sid)
for sid in pending:
    worked(sid)
    swept_then_cut(sid)
windows = [f'c{i}' for i in range(4)]
results = at_once(windows)
got = {}
for sid in windows:
    code, out, err, seconds = results[sid]
    got[sid] = outcome(out) if code == 0 else 'other'
    print(f'# {sid}: first screen {"pass" if got[sid] == "first_screen" else "failed"};'
          f' got {got[sid]}; exit {code} in {seconds:.2f}s (observed)', flush=True)
    folds_failed = re.findall(r'fold (\S+): (\w+)', err)
    if folds_failed:
        print(f'# {sid} fold failures said: {folds_failed}', flush=True)
    if got[sid] == 'other':
        print(f'# {sid} stdout: {out[:300]!r} stderr: {err[:300]!r}', flush=True)
delivered = sum(got[s] == 'first_screen' for s in windows)
print(f'# first screen delivered: {delivered}/{len(windows)} (reading, not a gate)', flush=True)
check('no_start_cancelled_by_host', all(results[s][0] == 0 for s in windows))
check('every_window_first_screen_or_retry_hint',
      all(got[s] in ('first_screen', 'retry_hint') for s in windows))
check('every_window_has_its_basis',
      all(state(s).get('open_workspace_basis', {}).get('head') for s in windows))
if any(got[s] == 'retry_hint' for s in windows):
    check('retry_hint_recovers_the_task', recovered())
start('c-after')
check('each_pending_folded_once', all(folds(sid) == 1 for sid in pending))

# (4) A read-only window whose start the host cancels after the basis is
# recorded (here: killed while it folds other sessions) ends its first turn
# without the reminder.
slow = [f'k{n}' for n in range(6)]
for sid in slow:
    start(sid)
for sid in slow:
    worked(sid)
    swept_then_cut(sid)
p = subprocess.Popen([cli, 'start', '--hook'], cwd=work, env=env, text=True,
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
p.stdin.write(event('r', 'SessionStart', source='startup'))
p.stdin.close()
deadline = time.monotonic() + HOST_LIMIT
while (p.poll() is None and time.monotonic() < deadline
       and not state('r').get('open_workspace_basis')):
    time.sleep(0.01)
cancelled = p.poll() is None
if cancelled:
    p.kill()
p.wait()
left = sum(folds(sid) == 0 for sid in slow)
print(f'# cancelled with {left} of {len(slow)} sessions not yet folded', flush=True)
check('start_cancelled_during_its_recovery', cancelled and left > 0)
check('cancelled_start_has_basis', state('r').get('open_workspace_basis', {}).get('head'))
invoke(['hook', 'user-prompt'], event('r', 'UserPromptSubmit', prompt='Where does the task stand?'))
args = dict(work_id=task)
post('r', 'mcp__vcord__memory_start', args, mcp('memory_start', args), 1)
check('cancelled_read_only_window_not_held', 'decision' not in stop('r'))
start('r-after')
check('cancelled_recovery_finished_later', all(folds(sid) >= 1 for sid in slow))

# (5) A start that published a fold and was killed before it recorded the
# coverage: the next start may publish it again (one more checkpoint,
# accepted), but checks the same events, so the fact is still counted once.
start('d')
worked('d')
swept_then_cut('d')
start('d1')
once = mentions('d.txt')
check('fold_names_the_fact', folds('d') == 1 and once >= 1)
for coverage in (prefix / 'sessions' / 'd').glob('.file-fold-v1-*'):
    shutil.rmtree(coverage)
data = meta('d')
data.pop('_cord_folded_bytes', None)
(prefix / 'sessions' / 'd' / 'meta.json').write_text(json.dumps(data))
start('d2')
print(f'# fold checkpoints after the replay: {folds("d")} (one more is accepted)', flush=True)
check('replay_adds_at_most_one_checkpoint', folds('d') in (1, 2))
check('replayed_fact_counted_once', mentions('d.txt') == once)

# (6) The control for (3): HEAD moves after every Git command the start runs,
# so its two snapshot reads always differ. It gets the retry hint, and the
# hint's read recovers the task with ordinary Git.
real_git = shutil.which('git')
shim = box / 'moving-git'
shim.mkdir()
(shim / 'git').write_text(f"""#!/bin/sh
"{real_git}" "$@"; rc=$?
c=$("{real_git}" -C "{work}" commit-tree 'HEAD^{{tree}}' -p HEAD -m meanwhile 2>/dev/null) \\
  && "{real_git}" -C "{work}" update-ref HEAD "$c" 2>/dev/null
exit $rc
""")
(shim / 'git').chmod(0o755)
before = subprocess.run([real_git, '-C', str(work), 'rev-list', '--count', 'HEAD'],
                        capture_output=True, text=True, timeout=10).stdout.strip()
p = subprocess.run([cli, 'start', '--hook'], cwd=work, text=True, capture_output=True, timeout=120,
                   env=dict(env, PATH=f'{shim}:{env["PATH"]}'),
                   input=event('g', 'SessionStart', source='startup'))
after = subprocess.run([real_git, '-C', str(work), 'rev-list', '--count', 'HEAD'],
                       capture_output=True, text=True, timeout=10).stdout.strip()
print(f'# control: HEAD moved {int(after) - int(before)} times; got {outcome(p.stdout)}', flush=True)
check('control_read_changed_under_it', p.returncode == 0 and outcome(p.stdout) == 'retry_hint')
check('control_hint_recovers_the_task', recovered())

(box / 'counts').write_text(f'{sum(checks)} {sum(not x for x in checks)}\n')
PY
read ok_count bad_count <"$BOX/counts"
bad=$bad_count
printf 'summary pass=%d failed=%d\n' "$ok_count" "$bad_count"
[ "$bad" -eq 0 ]
