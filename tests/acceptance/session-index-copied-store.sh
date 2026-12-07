#!/bin/sh
# A copied, restored or moved store: every session directory is a new one
# under its old name. Sessions that are never candidates by kind (MCP
# connections) are classified once from their metadata and stay out of the
# active-session index; kept as candidates they would never leave again and
# every save would read every one of them.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/index-copied.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=index-copied\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/f"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json, os, shutil, subprocess, sys, time
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
sessions = p / 'sessions'; index = sessions / '.active-index' / 'candidates.json'
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:600]), flush=True)
def run(args, data=None, timing=False):
    r = subprocess.run([cli, *args], cwd=w, env=dict(env, **({'CORD_PLG_TIMING': '1'} if timing else {})),
                       input=data if isinstance(data, str) else (json.dumps(data) if data is not None else ''),
                       text=True, capture_output=True, timeout=180)
    lines = [json.loads(l) for l in r.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return r, (lines[-1].get('counters', {}) if lines else {})
def save(note):
    r, counters = run(['--json', 'memory', 'save', '--merge'], {'stage_note': note}, timing=True)
    try: reply = json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): reply = {'raw': r.stdout[-300:], 'stderr': r.stderr[-300:]}
    return r.returncode, reply, counters
def connect(n):
    # A connection session is opened by the connection's first accepted save.
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params={'name': 'memory_save', 'arguments': {'workspace': str(w), 'stage_note': f'connection {n}'}})]
    return run(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages))[0].returncode
def connections():
    found = []
    for d in sessions.iterdir():
        meta = d / 'meta.json'
        if d.is_dir() and meta.is_file():
            m = json.loads(meta.read_text())
            if m.get('host') == 'cord_mcp' and m.get('source') == 'mcp-connection':
                found.append(d.name)
    return sorted(found)
def candidates():
    return sorted(json.loads(index.read_bytes())['value']['names'])
def settle():
    deadline = time.monotonic() + 8
    while time.time_ns() - sessions.stat().st_mtime_ns <= 2_000_000_000 and time.monotonic() < deadline:
        time.sleep(0.05)

run(['start', '--hook'], dict(session_id='s-1', cwd=str(w), hook_event_name='SessionStart', source='startup'))
r, _ = run(['--json', 'memory', 'save'], dict(objective='ship it', constraints=[], stage='started',
           unresolved=['one'], evidenceRefs=[], next='go'))
assert r.returncode == 0, r.stdout[-300:]
for n in range(8):
    assert connect(n) == 0
mcp = connections()
check('fixture_has_connection_sessions', len(mcp) >= 8, mcp)
settle()
rc, reply, c0 = save('before the copy')
rc, reply, base = save('before the copy, settled')
before = candidates()
check('connection_sessions_are_not_candidates', rc == 0 and not set(mcp) & set(before), [before, mcp])
# The control for the sentinel below: before any copy, a save does not read a
# connection session's metadata either.
victim = sessions / mcp[0] / 'meta.json'
kept = victim.read_bytes(); victim.write_bytes(b'{damaged connection metadata')
rc, reply, _ = save('with a damaged connection metadata file, before the copy')
check('connection_metadata_is_not_read_before_the_copy', rc == 0 and reply.get('result') == 'pass', reply)
victim.write_bytes(kept)
settle()
save('before the copy, settled again')
rc, reply, base = save('before the copy, the steady state')
before = candidates()

# The whole sessions directory is replaced by a plain copy of itself. A plain
# copy does not keep the root's modification time, so the index cannot take
# the listing as unchanged and compares it: every directory is a new one.
staged, retired = p / 'sessions.copied', p / 'sessions.replaced'
shutil.copytree(sessions, staged, symlinks=True)
sessions.rename(retired); staged.rename(sessions); os.utime(sessions)
rc, reply, first = save('after the copy')
after = candidates()
check('copied_store_keeps_connection_sessions_out', rc == 0 and not set(mcp) & set(after), [after, mcp])
settle()
rc, reply, second = save('after the copy, settled')
rc2, reply2, third = save('after the copy, again')
reads = [base.get('session.meta_reads'), second.get('session.meta_reads'), third.get('session.meta_reads')]
print('# session.meta_reads before, after, after again:', reads, flush=True)
rereads = [base.get('session.validation_bytes', 0), second.get('session.validation_bytes', 0), third.get('session.validation_bytes', 0)]
print('# session.validation_bytes before, after, after again:', rereads, flush=True)
# The open session of this workspace was saved before the copy. Its source is
# another file now; its content proof confirms the fold progress, the first
# save after the copy stores the new stamp, and no later save rereads it.
check('copied_store_stops_rereading_session_sources', 'session.meta_reads' in third
      and rereads[1] == 0 and rereads[2] == 0, rereads)
# A save that printed no timing line would compare nothing with nothing.
check('copied_store_reads_no_more_metadata_than_before', rc == 0 and rc2 == 0
      and base.get('session.meta_reads', 0) > 0 and 'session.meta_reads' in third
      and third['session.meta_reads'] <= base['session.meta_reads'], reads)
settled = candidates()
check('copied_store_settles_without_connection_sessions', not set(mcp) & set(settled)
      and set(before) <= set(settled), [before, settled])
# A connection session's metadata is not read again: a damaged one is the sentinel.
victim = sessions / mcp[0] / 'meta.json'
kept = victim.read_bytes(); victim.write_bytes(b'{damaged connection metadata')
rc, reply, _ = save('with a damaged connection metadata file')
check('copied_store_does_not_read_connection_metadata_again', rc == 0 and reply.get('result') == 'pass', reply)
victim.write_bytes(kept)

# --- A published session is not published again after the store was copied.
# The fold progress of a session is bound to its source file; in a copy that
# is another file with the same bytes. Its content proof confirms the
# progress, so the next SessionStart finds nothing unpublished in a session
# that was saved and ended before the copy.
store = p / 'workspace-checkpoints'
def begin(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))[0]
def tool(sid, n):
    return run(['hook', 'post-tool'], dict(session_id=sid, cwd=str(w), hook_event_name='PostToolUse', tool_name='Edit',
               tool_input={'file_path': str(w / 'f')}, tool_response={'ok': True}, duration_ms=10 + n))[0]
def capsules():
    return sorted(d.name for d in store.iterdir() if (d / 'capsule.json').is_file())
def head():
    r = run(['--json', 'start'])[0]
    try: return json.loads(r.stdout.strip().splitlines()[-1]).get('continuation', {}).get('capsule_sha256')
    except (ValueError, IndexError): return None
begin('old-1')
for n in range(5):
    tool('old-1', n)
rc, reply, _ = save('the old session is published')
assert rc == 0, reply
settle()
begin('new-2')   # a newer session ends old-1; it is published, so nothing is saved for it
settle()
rc, reply, _ = save('settled before the second copy'); assert rc == 0, reply
old_meta = json.loads((sessions / 'old-1' / 'meta.json').read_text())
count, at = len(capsules()), head()
check('old_session_is_ended_and_published', bool(old_meta.get('ended')) and old_meta.get('_cord_folded_bytes', 0) > 0, old_meta)
begin('new-3')
check('next_session_start_publishes_nothing_without_a_copy', len(capsules()) == count and head() == at, [count, len(capsules())])
staged, retired = p / 'sessions.copied-2', p / 'sessions.replaced-2'
shutil.copytree(sessions, staged, symlinks=True)
sessions.rename(retired); staged.rename(sessions); os.utime(sessions)
begin('new-4')
check('copied_store_does_not_publish_a_published_session_again', len(capsules()) == count and head() == at,
      [count, len(capsules()), at, head()])

# --- The same for an explicit task, whose fold progress is kept per task.
AID = json.loads(run(['--json', 'start', '--new-task'])[0].stdout.strip().splitlines()[-1])['work_id']
def begin_for(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup', work_id=AID))[0]
def tool_for(sid, n):
    return run(['hook', 'post-tool'], dict(session_id=sid, cwd=str(w), hook_event_name='PostToolUse', tool_name='Edit', work_id=AID,
               tool_input={'file_path': str(w / 'f')}, tool_response={'ok': True}, duration_ms=10 + n))[0]
def head_for():
    r = run(['--json', '--work-id', AID, 'start'])[0]
    try: return json.loads(r.stdout.strip().splitlines()[-1]).get('continuation', {}).get('capsule_sha256')
    except (ValueError, IndexError): return None
begin_for('task-old-1')
for n in range(5):
    tool_for('task-old-1', n)
r = run(['--json', '--work-id', AID, 'memory', 'save'], dict(objective='explicit task', constraints=[], stage='published',
        unresolved=['one'], evidenceRefs=[], next='go'))[0]
assert r.returncode == 0, r.stdout[-300:]
settle()
begin_for('task-new-2')
settle()
progress = sessions / 'task-old-1' / f'.file-fold-v1-{AID}' / 'coverage.json'
count, at = len(capsules()), head_for()
check('explicit_task_session_is_published', progress.is_file() and bool(at), [progress.is_file(), at])
begin_for('task-new-3')
check('explicit_task_start_publishes_nothing_without_a_copy', len(capsules()) == count and head_for() == at, [count, len(capsules())])
staged, retired = p / 'sessions.copied-3', p / 'sessions.replaced-3'
shutil.copytree(sessions, staged, symlinks=True)
sessions.rename(retired); staged.rename(sessions); os.utime(sessions)
begin_for('task-new-4')
check('copied_store_does_not_publish_an_explicit_tasks_session_again', len(capsules()) == count and head_for() == at,
      [count, len(capsules()), at, head_for()])

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}', flush=True)
sys.exit(0 if all(checks) else 1)
PY
