"""Public reader facts and cold-stage work counts, never speed thresholds."""
import hashlib
import fcntl
from concurrent.futures import ThreadPoolExecutor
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
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name +
          ((' -- ' + str(detail)[:600]) if not ok else ''), flush=True)


def call(args, payload=None):
    return subprocess.run([cli, *args], cwd=work,
                          env=dict(os.environ, CORD_PLG_TIMING='1'), text=True,
                          input=None if payload is None else json.dumps(payload),
                          capture_output=True, timeout=180)


def counts(p):
    traces = [json.loads(line) for line in p.stderr.splitlines()
              if line.startswith('{"schema":"cord-plg-timing/')]
    return traces[-1].get('counters', {}) if traces else {}


def summary(p):
    return json.loads(p.stdout).get('unassigned') or {'status': 'pass', 'matched': 0}


def sources():
    return {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for name in ('events.jsonl', 'meta.json')
            for p in (prefix / 'sessions').glob('*/' + name)}


def bucket(s):
    return hashlib.sha256(s.encode()).hexdigest()[:2]


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = call(['--json', 'memory', 'save'], dict(objective='bulk fixture', stage='initial',
             constraints=[], unresolved=[], evidenceRefs=[], next='read'))
assert saved.returncode == 0, saved.stdout + saved.stderr
# Create the real publication owner through SessionStart, not a fake index.
opened = call(['start', '--hook'], dict(session_id='native', cwd=str(work), hook_event_name='SessionStart'))
assert opened.returncode == 0, opened.stdout + opened.stderr
assert (prefix / 'sessions/.active-index').is_dir()

# Deliberate bucket collisions: a per-row builder must rewrite this same
# bucket repeatedly. Separate workspace coverage must remain independent.
ids = []
n = 0
while len(ids) < 32:
    sid = f'collision-{n}'
    n += 1
    if bucket(sid) == '00':
        ids.append(sid)
other = ['elsewhere-0', 'elsewhere-1']
for sid in ids + other:
    directory = prefix / 'sessions' / sid
    directory.mkdir()
    workspace = str(work) if sid in ids else str(box / 'elsewhere')
    meta = dict(schema='cord-plg-session/v1', session_id=sid, workspace=workspace,
                host='fixture', source='startup', started='2000-01-01T00:00:00Z',
                ended='2000-01-01T00:00:01Z', end_kind='stopped', events=1)
    (directory / 'meta.json').write_text(json.dumps(meta))
    (directory / 'events.jsonl').write_text(json.dumps(dict(kind='prompt', text=sid,
         attribution='unassigned', ts='2000-01-01T00:00:00Z')) + '\n')
before = sources()
cold = call(['--json', 'start'])
hot = call(['--json', 'start'])
c = counts(cold)
expected_buckets = len({bucket(s) for s in ids + ['native']}) + len({bucket(s) for s in other})
check('bulk_cold_start_preserves_all_workspace_facts', cold.returncode == 0 and
      summary(cold)['matched'] == len(ids), cold.stdout)
check('bulk_hot_start_equals_cold', hot.returncode == 0 and summary(hot) == summary(cold), hot.stdout)
check('bulk_one_stage_row_per_source', c.get('session.catalog_stage_rows') == 35, c)
check('bulk_one_write_per_workspace_bucket', c.get('session.catalog_stage_bucket_writes') == expected_buckets, c)
check('bulk_one_index_and_summary_per_workspace', c.get('session.catalog_stage_scope_writes') == 4, c)
check('bulk_hot_query_does_not_restage', counts(hot).get('session.catalog_stage_rows', 0) == 0, counts(hot))
check('bulk_query_preserves_originals', sources() == before)
report1 = call(['--json', 'memory', 'report'])
report2 = call(['--json', 'memory', 'report'])
check('bulk_full_report_cold_hot_equal', report1.returncode == report2.returncode == 0 and
      json.loads(report1.stdout) == json.loads(report2.stdout), report1.stdout)

source = prefix / 'sessions' / ids[0] / 'events.jsonl'
original = source.read_bytes()
source.write_bytes(original + b'{"kind":"prompt","text":"append","attribution":"unassigned"}\n')
appended = call(['--json', 'start'])
check('bulk_external_append_visible_in_next_start', appended.returncode == 0 and
      summary(appended)['matched'] == len(ids) + 1, appended.stdout)
source.write_bytes(b'{broken\n')
broken = call(['--json', 'start'])
check('bulk_bad_source_stays_unknown_not_zero', summary(broken)['status'] == 'inconclusive' and
      summary(broken)['matched'] is None, broken.stdout)
source.write_bytes(original)
repaired = call(['--json', 'start'])
check('bulk_repaired_source_recovers_without_report', repaired.returncode == 0 and
      summary(repaired)['matched'] == len(ids), repaired.stdout)
unrelated = prefix / 'sessions' / other[0] / 'events.jsonl'
unrelated.write_bytes(b'{broken\n')
isolated = call(['--json', 'start'])
check('bulk_other_workspace_damage_does_not_poison_scope', isolated.returncode == 0 and
      summary(isolated)['matched'] == len(ids), isolated.stdout)

# Hold the actual advisory lock in another process for the entire calls.
# This is deterministic contention, not a race arranged with sleep.
catalog = prefix / 'sessions/.active-index/catalog'
manifest = catalog / 'current.json'
manifest.unlink()
lock = catalog / 'rebuild.lock'
with lock.open('a') as guard:
    fcntl.flock(guard, fcntl.LOCK_EX)
    before = sources()
    with ThreadPoolExecutor(max_workers=3) as workers:
        competing = list(workers.map(lambda _: call(['--json', 'start']), range(3)))
    check('busy_builder_parallel_starts_keep_complete_facts', all(
        p.returncode == 0 and summary(p)['matched'] == len(ids) for p in competing))
    check('busy_builder_parallel_starts_never_stage', all(
        counts(p).get('session.catalog_build_busy', 0) >= 1 and
        counts(p).get('session.catalog_stage_rows', 0) == 0 for p in competing),
        [counts(p) for p in competing])
    check('busy_builder_does_not_publish_or_mutate_sources', not manifest.exists() and sources() == before)
    full = call(['--json', 'memory', 'report'])
    check('busy_builder_report_keeps_complete_facts', full.returncode == 0 and
          json.loads(full.stdout) == json.loads(report1.stdout), full.stdout)
    source.write_bytes(b'{broken\n')
    damaged = call(['--json', 'start'])
    check('busy_builder_bad_source_stays_unknown', summary(damaged)['status'] == 'inconclusive'
          and summary(damaged)['matched'] is None, damaged.stdout)
    source.write_bytes(original)
    writer = call(['start', '--hook'], dict(session_id='writer-during-build', cwd=str(work),
                  hook_event_name='SessionStart'))
    check('busy_builder_does_not_block_native_session_writer', writer.returncode == 0 and
          (prefix / 'sessions/writer-during-build/meta.json').is_file(), writer.stdout)
after_release = call(['--json', 'start'])
check('released_builder_rebuilds_without_deleting_lock_file', after_release.returncode == 0 and
      summary(after_release)['matched'] == len(ids) and manifest.is_file() and
      counts(after_release).get('session.catalog_build_acquired', 0) >= 1 and
      counts(after_release).get('session.catalog_stage_rows', 0) > 0, counts(after_release))
lock.unlink()
sentinel = box / 'lock-sentinel'
sentinel.write_text('untouched')
lock.symlink_to(sentinel)
manifest.unlink()
unsafe = call(['--json', 'start'])
check('unsafe_builder_lock_falls_back_without_following_link', unsafe.returncode == 0 and
      summary(unsafe)['matched'] == len(ids) and sentinel.read_text() == 'untouched' and
      not manifest.exists() and counts(unsafe).get('session.catalog_build_unavailable', 0) >= 1,
      unsafe.stdout)
print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}', flush=True)
sys.exit(0 if all(checks) else 1)
