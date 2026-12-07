#!/bin/sh
# A save is never refused because another window holds a session. Sessions
# that already hold another task's facts are not waited for, and the save
# still counts its own window's facts. When a session that may be this
# task's stays held (the save's own, or an ended one a start is folding), the
# save publishes, says its session coverage is unconfirmed (also in the
# compact reply), and leaves those facts for a later fold.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/save-coverage-lock.XXXXXX")")
bad=1
trap 'if [ "$bad" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=save-coverage-lock\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

python3 -B - "$BOX" "$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")" <<'PY'
import fcntl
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


def invoke(args, payload=None, extra=None):
    p = subprocess.run([cli, *args], cwd=work, env=dict(env, **(extra or {})), input=payload,
                       text=True, capture_output=True, timeout=120)
    assert p.returncode == 0 and not p.stderr, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mcp(name, args, extra=None):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params=dict(name=name, arguments=dict(workspace=str(work), **args)))]
    rows = invoke(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages), extra)
    return next(json.loads(s)['result'] for s in rows.splitlines()
                if json.loads(s).get('id') == 1)['structuredContent']


def prompt(sid, work_id, text):
    # A host-attributed prompt: this window's facts belong to work_id.
    invoke(['hook', 'user-prompt'], json.dumps(dict(
        session_id=sid, cwd=str(work), hook_event_name='UserPromptSubmit',
        prompt=text, work_id=work_id)))


def ended(sid):
    directory = prefix / 'sessions' / sid
    with open(directory / 'events.jsonl', 'a') as events:
        events.write(json.dumps(dict(kind='ended', end_kind='killed', noticed_by='other',
                                     ts='2026-12-04T00:00:00Z')) + '\n')
    data = json.loads((directory / 'meta.json').read_text())
    data.update(ended='2026-12-04T00:00:00Z', end_kind='killed')
    (directory / 'meta.json').write_text(json.dumps(data))


def covered(sid, work_id):
    # Bytes of this window's log the task's checkpoints already account for.
    path = prefix / 'sessions' / sid / f'.file-fold-v1-{work_id}' / 'coverage.json'
    return json.loads(path.read_text())['value'].get('_cord_folded_bytes') if path.exists() else None


def stage(work_id):
    digest = mcp('memory_start', dict(work_id=work_id, full=True))['task']['capsule_sha256']
    capsule = prefix / 'workspace-checkpoints' / digest.removeprefix('sha256:') / 'capsule.json'
    return json.loads(capsule.read_text())['fields']['stage']['value']


def length(sid):
    return (prefix / 'sessions' / sid / 'events.jsonl').stat().st_size


def unresolved(work_id):
    task = mcp('memory_start', dict(work_id=work_id, full=True))['task']
    reply = json.loads(invoke(['--json', '--work-id', work_id, 'memory', 'details', '--field',
                               'unresolved', '--capsule', task['capsule_sha256']]))
    return reply.get('items'), reply.get('complete')


class Held:
    """Another process holding a session, as a hook or a fold writing it does."""

    def __init__(self, sid):
        self.file = open(prefix / 'sessions' / sid / '.session-v1.lock', 'a')
        fcntl.flock(self.file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def release(self):
        fcntl.flock(self.file, fcntl.LOCK_UN)
        self.file.close()


mine = json.loads(invoke(['--json', 'start', '--new-task']))['work_id']
theirs = json.loads(invoke(['--json', 'start', '--new-task']))['work_id']
for task in (mine, theirs):
    mcp('memory_save', dict(work_id=task, fields=dict(objective=f'Task {task[-4:]}'),
                            stage_note='Task exists', next='Work'))
prompt('old', mine, 'Earlier window of this task.')
ended('old')
prompt('reader', theirs, 'Read the other task.')
prompt('reader-old', theirs, 'Earlier window of the other task.')
ended('reader-old')
prompt('own', mine, 'Close the open item when done.')
mcp('memory_save', dict(work_id=mine, unresolved_add=['Close me in the next save']))
check('own_window_facts_counted_by_its_save', covered('own', mine) == length('own'))

# The other task's reader is being written (its Stop autosave) while this
# window closes its item: the scenario a real save was refused in.
prompt('own', mine, 'Now close it.')
held = [Held('reader'), Held('reader-old')]
reply = mcp('memory_save', dict(work_id=mine, unresolved_done=[
    dict(index=0, evidence=dict(locator='session:own/turn-2'))]))
for h in held:
    h.release()
items, complete = unresolved(mine)
print(f"# save with others held: result={reply.get('result')} reason={str(reply.get('reason') or reply.get('error'))[:90]}", flush=True)
check('other_task_sessions_held_save_passes', reply.get('result') == 'pass')
check('item_closed_and_read_back_empty', items == [] and complete is True)
check('own_window_facts_still_counted', 'session_coverage' not in reply
      and covered('own', mine) == length('own'))

# This task's ended window is held, as a start folding it holds it: it may
# be reopening, so the save does not count the live window either.
held = Held('old')
reply = mcp('memory_save', dict(work_id=mine, stage_note='Saved while a fold ran'))
held.release()
check('own_task_ended_session_held_save_publishes_unconfirmed', reply.get('result') == 'pass'
      and 'Saved while a fold ran' in str(stage(mine))
      and (reply.get('session_coverage') or {}).get('result') == 'inconclusive')

# The save's own window is held: the save publishes, says so in the compact
# reply hosts are registered with, and leaves the window's facts pending.
prompt('own', mine, 'Record the decision.')
before = covered('own', mine)
held = Held('own')
reply = mcp('memory_save', dict(work_id=mine, stage_note='Decision recorded while held'),
            extra=dict(CORD_PLG_MCP_DETAIL='compact'))
held.release()
check('own_session_held_save_publishes', reply.get('result') == 'pass'
      and 'Decision recorded while held' in str(stage(mine)))
coverage = reply.get('session_coverage') or {}
check('compact_reply_says_coverage_unconfirmed', coverage.get('result') == 'inconclusive'
      and 'session_lock_timeout' in str(coverage.get('reason')))
check('held_window_facts_left_pending', covered('own', mine) == before < length('own'))

# Released, the next save counts the window again.
reply = mcp('memory_save', dict(work_id=mine, stage_note='Next save'))
check('released_save_counts_the_window_again', reply.get('result') == 'pass'
      and 'session_coverage' not in reply and covered('own', mine) == length('own'))

(box / 'counts').write_text(f'{sum(checks)} {sum(not x for x in checks)}\n')
PY
read ok_count bad_count <"$BOX/counts"
bad=$bad_count
printf 'summary pass=%d failed=%d\n' "$ok_count" "$bad_count"
[ "$bad" -eq 0 ]
