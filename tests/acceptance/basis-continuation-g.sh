#!/bin/sh
# Combined plan G (#379 review): a continuation across another line keeps the
# task without re-dating old conclusions; a change during a save, a gone
# commit and the strict paths are still refused, each with its own reason.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/basis-g.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=basis-g\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
python3 -B - "$BOX" <<'PY'
import json, os, select, shutil, subprocess, sys, time
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_VERIFY_TIERS='0')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:300]), flush=True)
def git(*args):
    r = subprocess.run(['git', '-C', str(w), *args], capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    return r.stdout.strip()
def run(args, data=None, extra=None):
    e = dict(env, **(extra or {}))
    r = subprocess.run([cli, *args], cwd=w, env=e, input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def capsule(digest):
    return json.loads((p / 'workspace-checkpoints' / digest.removeprefix('sha256:') / 'capsule.json').read_text())
def selected(task):
    return run(['--json', 'start', '--work-id', task])[1].get('continuation', {}).get('capsule_sha256')
def commit(name):
    (w / name).write_text(name + '\n'); git('add', name); git('commit', '-qm', name); return git('rev-parse', 'HEAD')
class MCP:
    def __init__(self, detail):
        self.p = subprocess.Popen([cli, 'mcp'], cwd=w, env=dict(env, CORD_PLG_MCP_DETAIL=detail), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.i = 1; self.send('initialize', {'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'basis-g', 'version': '1'}})
        self.p.stdin.write(json.dumps({'jsonrpc': '2.0', 'method': 'notifications/initialized'}) + '\n'); self.p.stdin.flush()
    def send(self, method, params):
        self.i += 1
        self.p.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': self.i, 'method': method, 'params': params}) + '\n'); self.p.stdin.flush()
        assert select.select([self.p.stdout], [], [], 120)[0], 'mcp timeout'
        return json.loads(self.p.stdout.readline()).get('result', {})
    def call(self, name, **args):
        r = self.send('tools/call', {'name': name, 'arguments': {'workspace': str(w), **args}})
        return r.get('structuredContent', r)
    def close(self): self.p.stdin.close(); self.p.wait(timeout=15)

git('init', '-q', '-b', 'main'); git('config', 'user.email', 't@example.invalid'); git('config', 'user.name', 't')
a = commit('a'); git('branch', 'line-a'); bh = commit('b')
task = run(['--json', 'start', '--new-task'])[1]['work_id']
rc, saved = run(['--json', '--work-id', task, 'memory', 'save'], {'objective': 'g', 'constraints': [], 'stage': 'done on B', 'unresolved': ['keep-1', 'keep-2'], 'evidenceRefs': [{'locator': 'b'}], 'next': 'n-b'})
check('setup_saved_on_b', rc == 0 and saved.get('result') == 'pass', saved)
# Two pending agent proposals (no user words): they must survive the round trip as proposals.
rc, st = run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'keep the api stable'},
    {'kind': 'boundary', 'text': 'no edits to docs', 'paths': ['docs/']}]}})
structure_b = capsule(st.get('capsule_sha256', '')).get('structure', {})
check('setup_pending_structure', rc == 0 and [r.get('accepted') for r in structure_b.get('relations', [])] == ['proposed', 'proposed'], st)

# A verification on B is reused on B only.
m = MCP('full')
first = m.call('verify', work_id=task, command='true', timeout_s=30)
again = m.call('verify', work_id=task, command='true', timeout_s=30)
check('verify_reused_on_same_basis', again.get('reused') is True, again)

# Another line: the save goes on, nothing from B is re-dated.
git('checkout', '-q', 'line-a')
rc, only_next = run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'next': 'n-a'})
cap = capsule(only_next.get('capsule_sha256', ''))
check('other_line_next_only_save_continues', rc == 0 and only_next.get('result') == 'pass', only_next)
check('other_line_stage_keeps_b_basis', cap.get('field_basis', {}).get('stage', {}).get('head') == bh, cap.get('field_basis'))
check('other_line_obligations_kept', [x for x in cap['fields']['unresolved']['value']] == ['keep-1', 'keep-2'], cap['fields']['unresolved'])
other = m.call('verify', work_id=task, command='true', timeout_s=30)
check('verify_not_reused_on_other_line', other.get('reused') is not True and other.get('exit_code') == 0, other)
rc, appended = run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'unresolved_done': [{'text': 'keep-1', 'evidence': {'locator': 'a', 'note': 'closed on A'}}]})
cap2 = capsule(appended.get('capsule_sha256', ''))
check('appended_evidence_keeps_b_basis', rc == 0 and cap2.get('field_basis', {}).get('evidenceRefs', {}).get('head') == bh, {'reply': appended, 'fb': cap2.get('field_basis')})

# Back to B: the task is still the same, the open obligation is still there.
git('checkout', '-q', 'main')
rc, back = run(['--json', 'start', '--work-id', task])
check('back_on_b_resumes_same_task', rc == 0 and back.get('mode') == 'resume' and back.get('work_id', task) == task, back)
rc, back_save = run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'next': 'n-b2'})
check('back_on_b_keeps_open_obligation', capsule(back_save.get('capsule_sha256', ''))['fields']['unresolved']['value'] == ['keep-2'], back_save)
structure_back = capsule(back_save.get('capsule_sha256', '')).get('structure', {})
check('round_trip_keeps_structure_and_pending_state',
      structure_back.get('revision') == structure_b.get('revision')
      and [(r['id'], r.get('accepted')) for r in structure_back.get('relations', [])] == [(r['id'], r.get('accepted')) for r in structure_b.get('relations', [])],
      {'before': structure_b, 'after': structure_back})

# The strict path: fork from another line is still refused.
git('checkout', '-q', 'line-a')
parent = selected(task)
rc, fork = run(['--json', '--work-id', task, 'memory', 'fork'], {'kind': 'fork', 'expected_parent': parent})
check('fork_on_other_line_still_strict', rc != 0 and 'workspace_head_drift' in json.dumps(fork), fork)
# Managed execution reads the same strict check at its own entry.
r = subprocess.run([str(p / 'bin/cord-plg-native'), '--prefix', str(p), '--mode', 'json', 'work-context'], cwd=w, env=env,
                   input=json.dumps({'workspace': str(w), 'work_id': task}), text=True, capture_output=True, timeout=120)
check('work_context_on_other_line_still_strict', r.returncode != 0 and 'workspace_head_drift' in r.stdout + r.stderr, {'out': r.stdout[-300:], 'err': r.stderr[-300:]})
git('checkout', '-q', 'main')

# A change during the save (after its last classification) is refused and publishes nothing.
real = shutil.which('git'); wrap = b / 'wrap'; wrap.mkdir()
(wrap / 'git').write_text('#!/usr/bin/env python3\nimport os,sys,time\nfrom pathlib import Path\nroot=Path(%r)\nreal=%r\nargs=sys.argv[1:]\nif "cat-file" in args and "-e" in args:\n p=root/"count";n=int(p.read_text())+1 if p.exists() else 1;p.write_text(str(n))\n if n==2:\n  (root/"entered").write_text("1")\n  end=time.monotonic()+30\n  while not (root/"release").exists():\n   if time.monotonic()>end: sys.exit(94)\n   time.sleep(.01)\nos.execv(real,[real,*args])\n' % (str(b), real))
(wrap / 'git').chmod(0o755)
git('checkout', '-q', 'line-a')
before = selected(task)
e = dict(env, PATH=str(wrap) + os.pathsep + env['PATH'])
proc = subprocess.Popen([cli, '--json', '--work-id', task, 'memory', 'save', '--merge'], cwd=w, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
proc.stdin.write(json.dumps({'next': 'race'})); proc.stdin.close(); proc.stdin = None
end = time.monotonic() + 60
while not (b / 'entered').exists() and proc.poll() is None and time.monotonic() < end: time.sleep(.02)
reached = (b / 'entered').exists()
git('checkout', '-q', 'main'); (b / 'release').write_text('go')
out, err = proc.communicate(timeout=90)
check('race_reached_the_window', reached, err)
check('change_during_save_refused', proc.returncode != 0 and 'workspace_changed_during_preparation' in out + err, {'out': out[-300:], 'err': err[-300:]})
check('change_during_save_published_nothing', selected(task) == before)
rc, calm = run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'next': 'calm'})
check('save_without_change_succeeds', rc == 0 and calm.get('result') == 'pass', calm)

# A gone commit: start, MCP full and compact say the exact reason and the way back.
git('checkout', '-q', '-b', 'gone'); commit('g')
run(['--json', '--work-id', task, 'memory', 'save', '--merge'], {'next': 'on-g'})
git('checkout', '-q', 'main'); git('branch', '-q', '-D', 'gone'); git('reflog', 'expire', '--expire=now', '--all'); git('gc', '-q', '--prune=now')
rc, gone = run(['--json', 'start', '--work-id', task])
check('gone_commit_start_reason', rc != 0 and gone.get('reason_class') == 'workspace_head_unverifiable' and 'restore or fetch' in gone.get('next', ''), gone)
full = m.call('memory_start', work_id=task)
check('gone_commit_mcp_full_reason', 'workspace_head_unverifiable' in json.dumps(full), full)
m.close()
mc = MCP('compact'); compact = mc.call('memory_start', work_id=task); mc.close()
check('gone_commit_mcp_compact_reason', 'workspace_head_unverifiable' in json.dumps(compact), compact)
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
