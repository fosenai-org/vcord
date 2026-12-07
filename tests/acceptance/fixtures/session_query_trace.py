"""Public-query work counts. Scale is opt-in; no wall-time success threshold.

CORD_QUERY_TRACE_SESSIONS=1000 (or 2000) and
CORD_QUERY_TRACE_DISTRIBUTION=distributed exercise the same assertions. This
fixture measures session scale only, not capsule-chain scale or real hosts.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
work.mkdir()
cli = str(prefix / 'bin/cord-plg')
size = int(os.environ.get('CORD_QUERY_TRACE_SESSIONS', '16'))
distribution = os.environ.get('CORD_QUERY_TRACE_DISTRIBUTION', 'concentrated')
assert 2 <= size <= 2000
assert distribution in ('concentrated', 'distributed')
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name +
          ((' -- ' + str(detail)[:600]) if not ok else ''), flush=True)


def call(label, args, payload=None, timing=True):
    env = dict(os.environ, CORD_PLG_TIMING='1' if timing else '0')
    began = time.monotonic()
    p = subprocess.run([cli, *args], cwd=work, env=env, text=True,
                       input=None if payload is None else json.dumps(payload),
                       capture_output=True, timeout=180)
    wall = time.monotonic() - began
    (box / (label + '.stdout')).write_text(p.stdout)
    (box / (label + '.stderr')).write_text(p.stderr)
    traces = [json.loads(line) for line in p.stderr.splitlines()
              if line.startswith('{"schema":"cord-plg-timing/')]
    p.counts = traces[-1].get('counters', {}) if traces else {}
    observation = dict(entry='shell-cli', label=label, distribution=distribution,
                       synthetic_sessions=size, wall_seconds=wall,
                       exit_code=p.returncode, counters=p.counts,
                       trace_count=len(traces), load=os.getloadavg())
    (box / (label + '.observation.json')).write_text(json.dumps(observation) + '\n')
    print('# observation ' + json.dumps(observation), flush=True)
    return p


def summary(p):
    return json.loads(p.stdout).get('unassigned') or {'status': 'pass', 'matched': 0}


def originals():
    return {str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for name in ('meta.json', 'events.jsonl')
            for p in (prefix / 'sessions').glob('*/' + name)}


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = call('setup-save', ['--json', 'memory', 'save'],
             dict(objective='trace fixture', stage='initial', constraints=[],
                  unresolved=[], evidenceRefs=[], next='read'))
assert saved.returncode == 0, saved.stdout + saved.stderr
opened = call('setup-hook', ['start', '--hook'],
              dict(session_id='native', cwd=str(work), hook_event_name='SessionStart'))
assert opened.returncode == 0, opened.stdout + opened.stderr
assert (prefix / 'sessions/.active-index').is_dir()
for n in range(size):
    sid = f'trace-{n}'
    directory = prefix / 'sessions' / sid
    directory.mkdir()
    scope = str(work) if distribution == 'concentrated' or n == 0 else str(box / f'other-{n}')
    meta = dict(schema='cord-plg-session/v1', session_id=sid, workspace=scope,
                host='fixture', source='startup', started='2000-01-01T00:00:00Z',
                ended='2000-01-01T00:00:01Z', end_kind='stopped', events=1)
    (directory / 'meta.json').write_text(json.dumps(meta))
    (directory / 'events.jsonl').write_text(json.dumps(dict(kind='prompt', text=sid,
         attribution='unassigned', ts='2000-01-01T00:00:00Z')) + '\n')
expected = size if distribution == 'concentrated' else 1
before = originals()
cold = call('cold-start', ['--json', 'start'])
hot = call('hot-start', ['--json', 'start'])
check('cold_and_hot_facts_agree', cold.returncode == hot.returncode == 0 and
      summary(cold) == summary(hot) and summary(hot)['matched'] == expected)
check('cold_discovery_is_visible', cold.counts.get('session.catalog_scan_calls', 0) >= 1 and
      cold.counts.get('session.meta_reads', 0) >= size, cold.counts)
check('hot_does_not_scan_or_decode_source', hot.counts.get('session.catalog_scan_calls', 0) == 0 and
      hot.counts.get('session.validation_bytes', 0) == 0 and
      hot.counts.get('session.events_bytes', 0) == 0, hot.counts)
check('hot_still_checks_workspace_members', hot.counts.get('session.catalog_load_calls', 0) >= 1 and
      hot.counts.get('session.catalog_source_stats', 0) >= 2 * (expected + 1), hot.counts)
check('cache_io_and_decoding_are_separate_counts', hot.counts.get('session.cache_read_calls', 0) >=
      hot.counts.get('session.cache_decodes', 0) > 0 and hot.counts.get('session.cache_bytes', 0) > 0,
      hot.counts)
first = call('first-report', ['--json', 'memory', 'report'])
second = call('hot-report', ['--json', 'memory', 'report'])
off = call('timing-off-report', ['--json', 'memory', 'report'], timing=False)
check('timing_does_not_change_report', first.returncode == second.returncode == off.returncode == 0 and
      json.loads(first.stdout) == json.loads(second.stdout) == json.loads(off.stdout))
check('timing_off_emits_no_counters', not off.counts and
      'cord-plg-timing/v1' not in off.stderr)
check('hot_report_routes_are_visible', second.counts.get('session.catalog_query_calls', 0) >= 1 and
      second.counts.get('session.report_input_calls', 0) >= expected and
      second.counts.get('session.contribution_read_calls', 0) >= expected, second.counts)
check('hot_validation_uses_stamp_cache', second.counts.get('session.validation_calls', 0) >=
      second.counts.get('session.validation_hits', 0) > 0 and
      second.counts.get('session.validation_bytes', 0) == 0, second.counts)
check('diagnostic_reads_preserve_originals', originals() == before)
source = prefix / 'sessions/trace-0/events.jsonl'
source.write_bytes(source.read_bytes() + b'{broken\n')
bad_start = call('damaged-start', ['--json', 'start'])
bad_report = call('damaged-report', ['--json', 'memory', 'report'])
check('damaged_member_is_not_cached_success', summary(bad_start)['status'] == 'inconclusive' and
      summary(bad_start)['matched'] is None and bad_report.returncode != 0)
check('damage_fallback_work_is_visible', bad_start.counts.get('session.catalog_scan_calls', 0) >= 1 and
      bad_start.counts.get('session.validation_calls', 0) > 0, bad_start.counts)
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}', flush=True)
raise SystemExit(0 if all(checks) else 1)
