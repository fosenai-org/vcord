"""Real report/start readers: explicit failure before unbounded input allocation.

The large-file fixture is sparse, so it does not consume the advertised bytes
on disk. It must be refused before reading, not after parsing invalid padding.
"""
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
    p = subprocess.run([cli, '--json', *args], cwd=work,
                       env=dict(os.environ, CORD_PLG_TIMING='1'), text=True,
                       input=None if payload is None else json.dumps(payload),
                       capture_output=True, timeout=180)
    return p


def counts(p):
    traces = [json.loads(line) for line in p.stderr.splitlines()
              if line.startswith('{"schema":"cord-plg-timing/')]
    return traces[-1].get('counters', {}) if traces else {}


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'fixture')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = call(['memory', 'save'], dict(objective='query budget', stage='initial',
             constraints=[], unresolved=[], evidenceRefs=[], next='read'))
assert saved.returncode == 0, saved.stdout + saved.stderr
head = json.loads(saved.stdout)['capsule_sha256']
capsule = prefix / 'workspace-checkpoints' / head[7:] / 'capsule.json'
capsule_before = capsule.read_bytes()
sid = 'query-budget'
directory = prefix / 'sessions' / sid
directory.mkdir(parents=True)
meta = dict(schema='cord-plg-session/v1', session_id=sid, workspace=str(work),
            host='fixture', source='startup', started='2000-01-01T00:00:00Z',
            ended='2000-01-01T00:00:01Z', end_kind='stopped', events=1)
(directory / 'meta.json').write_text(json.dumps(meta))
source = directory / 'events.jsonl'
original = b'{"kind":"prompt","text":"fixture","ts":"2000-01-01T00:00:00Z"}\n'
source.write_bytes(original)
baseline = call(['memory', 'report'])
check('ordinary_query_succeeds', baseline.returncode == 0, baseline.stdout)

for kind in ('byte', 'line'):
    if kind == 'byte':
        with source.open('wb') as f:
            f.write(original)
            f.truncate(256 * 1024 * 1024 + 1)
    else:
        source.write_bytes(b'{"kind":"prompt","text":"' + b'x' * (8 * 1024 * 1024) + b'"}\n')
    before = source.stat()
    reason = 'session_query_incomplete:' + kind + '_limit'
    report = call(['memory', 'report'])
    check(kind + '_report_refuses_incomplete_input',
          report.returncode != 0 and reason in report.stdout + report.stderr
          and 'result_part' not in report.stdout, report.stdout + report.stderr)
    check(kind + '_budget_failure_is_counted', counts(report).get('session.query_budget_failures') == 1, counts(report))
    if kind == 'byte':
        check('oversized_source_refused_before_read', counts(report).get('session.validation_bytes', 0) == 0
              and counts(report).get('session.events_bytes', 0) == 0, counts(report))
    start = call(['start'])
    result = json.loads(start.stdout)
    # Locate the original diagnostic without depending on unrelated projection layout.
    def diagnostics(value):
        if isinstance(value, dict):
            yield value
            for child in value.values():
                yield from diagnostics(child)
        elif isinstance(value, list):
            for child in value:
                yield from diagnostics(child)
    check(kind + '_start_keeps_unknown_instead_of_zero',
          any(d.get('status') == 'inconclusive' and reason in json.dumps(d)
              and d.get('matched') is None for d in diagnostics(result)), result)
    after = source.stat()
    check(kind + '_source_and_capsule_unchanged',
          (before.st_size, before.st_mtime_ns) == (after.st_size, after.st_mtime_ns)
          and capsule.read_bytes() == capsule_before)
    if kind == 'line':
        messages = [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {}},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {
                'name': 'memory_start', 'arguments': {'workspace': str(work)}}},
            {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call', 'params': {
                'name': 'memory_save', 'arguments': {'workspace': str(work),
                    'stage_note': 'saved despite unavailable report', 'report': True}}},
        ]
        for detail in ('full', 'compact'):
            mcp = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True,
                input=''.join(json.dumps(m) + '\n' for m in messages), timeout=180,
                env=dict(os.environ, CORD_PLG_MCP_DETAIL=detail))
            replies = {r['id']: r for r in map(json.loads, mcp.stdout.splitlines()) if 'id' in r}
            result = replies.get(3, {}).get('result', {})
            receipt = result.get('structuredContent', {})
            user_report = receipt.get('user_report', {})
            check(detail + '_save_survives_report_budget_failure',
                  mcp.returncode == 0 and not result.get('isError')
                  and reason in json.dumps(result)
                  and user_report.get('report_status') == 'unavailable'
                  and not user_report.get('text') and not user_report.get('report_id'), result)
        provisions = [json.loads(line) for path in (prefix / 'sessions').glob('*/events.jsonl')
                      if path != source for line in path.read_text().splitlines()
                      if json.loads(line).get('kind') == 'report_delivered']
        check('failed_mcp_report_never_advances_provision', not provisions, provisions)
    source.write_bytes(original)
    recovered = call(['memory', 'report'])
    check(kind + '_next_request_recovers_after_source_repair', recovered.returncode == 0, recovered.stdout)

print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}', flush=True)
raise SystemExit(0 if all(checks) else 1)
