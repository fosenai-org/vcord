"""Saved MCP start shares the report's checked world summary, never an old read."""
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'tests/bench'))
import timing_transport as transport

box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
cli = str(prefix / 'bin/cord-plg')
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name +
          ((' -- ' + str(detail)[:600]) if not ok else ''), flush=True)


def repo(path):
    path.mkdir()
    for args in [('init', '-q'), ('config', 'user.email', 'x@y'),
                 ('config', 'user.name', 'fixture')]:
        subprocess.run(['git', *args], cwd=path, check=True, capture_output=True)
    (path / 'f').write_text('fixture\n')
    subprocess.run(['git', 'add', 'f'], cwd=path, check=True)
    subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=path, check=True)


def call(label, args, payload=None, where=None):
    r = subprocess.run([cli, *([] if '--hook' in args else ['--json']), *args], cwd=where or work,
                       env=dict(os.environ, CORD_PLG_TIMING='1'), text=True,
                       input=None if payload is None else json.dumps(payload),
                       capture_output=True, timeout=180)
    (box / (label + '.stdout')).write_text(r.stdout)
    (box / (label + '.stderr')).write_text(r.stderr)
    return r


def source(sid, scope):
    d = prefix / 'sessions' / sid
    d.mkdir(parents=True)
    (d / 'meta.json').write_text(json.dumps(dict(
        schema='cord-plg-session/v1', session_id=sid, workspace=str(scope),
        host='fixture', source='startup', started='2000-01-01T00:00:00Z',
        ended='2000-01-01T00:00:01Z', end_kind='stopped', events=1)))
    p = d / 'events.jsonl'
    p.write_text(json.dumps(dict(kind='prompt', text=sid, attribution='unassigned',
                                ts='2000-01-01T00:00:00Z')) + '\n')
    return p


def traces(path):
    return [json.loads(line) for line in path.read_text().splitlines()
            if line.startswith('{"schema":"cord-plg-timing/')]


def child_counts(path):
    return [child['trace']['counters'] for t in traces(path)
            for child in t.get('children', []) if child.get('status') == 'present'
            and child['trace']['context'] == 'native start json']


def start(client, where=work):
    r = client.tool('memory_start', {'workspace': str(where), 'full': True})['response']['result']
    value = r.get('structuredContent')
    if not isinstance(value, dict):
        value = json.loads(next(x['text'] for x in r['content'] if x['type'] == 'text'))
    assert not r.get('isError') and value['result'] == 'ready', r
    return value


repo(work)
saved = call('save', ['memory', 'save'], dict(objective='shared report observation',
             stage='initial', constraints=[], unresolved=[], evidenceRefs=[], next='read'))
assert saved.returncode == 0, saved.stdout + saved.stderr
opened = call('open', ['start', '--hook'], dict(session_id='native', cwd=str(work),
                                             hook_event_name='SessionStart'))
assert opened.returncode == 0, opened.stdout + opened.stderr
local = source('local', work)
foreign = source('foreign', box / 'elsewhere')
originals = {p: p.read_bytes() for p in (local, foreign)}
raw = call('raw-summary', ['start'])
assert raw.returncode == 0, raw.stdout
expected = json.loads(raw.stdout)['unassigned']
check('raw_summary_excludes_other_workspace', expected['matched'] == 1)
check('raw_start_keeps_summary_only_route',
      all(s['name'] != 'report.build' for t in traces(box / 'raw-summary.stderr') for s in t['spans']))
original_environment = transport.environment

for mode, load_check in (
        ('full', 'mcp_full_reuses_one_catalog_load'),
        ('compact', 'mcp_compact_reuses_one_catalog_load')):
    transport.environment = lambda p, timing=True: dict(
        original_environment(p, timing), CORD_PLG_MCP_DETAIL=mode)
    out = box / ('mcp-' + mode)
    client = transport.MCP(prefix, work, out, timeout=180)
    try:
        client.initialize()
        first = start(client)
        repeated = start(client)
    finally:
        client.close()
    if mode == 'full':
        check('mcp_full_summary_matches_raw',
              first['unassigned'] == repeated['unassigned'] == expected)
        summary_line = next(line for line in first['agent_view']['text'].splitlines()
                            if line.startswith('- Unassigned world facts'))
    else:
        check('mcp_compact_summary_matches_full',
              summary_line in first['view'] and summary_line in repeated['view'])
    counts = child_counts(out / 'stderr')
    check(load_check, len(counts) == 2 and all(
        c.get('session.catalog_load_calls') == 1 and c.get('session.summary_hits', 0) == 0
        for c in counts), counts)
    check('mcp_' + mode + '_still_checks_sources', len(counts) == 2 and all(
        c.get('session.catalog_source_stats', 0) >= 4 and c.get('session.validation_calls', 0) >= 2
        for c in counts), counts)

check('queries_preserve_source_bytes', all(p.read_bytes() == b for p, b in originals.items()))
transport.environment = original_environment
out = box / 'mcp-changes'
client = transport.MCP(prefix, work, out, timeout=180)
try:
    client.initialize()
    before = start(client)
    with local.open('ab') as f:
        f.write(b'{"kind":"prompt","text":"later","attribution":"unassigned","ts":"2000-01-02T00:00:00Z"}\n')
    appended = local.read_bytes()
    after = start(client)
    check('changed_source_is_visible_on_next_request',
          before['unassigned']['matched'] == 1 and after['unassigned']['matched'] == 2)
    with local.open('ab') as f:
        f.write(b'{broken\n')
    damaged = start(client)
    check('damaged_source_stays_inconclusive', damaged['unassigned']['status'] == 'inconclusive'
          and damaged['unassigned']['matched'] is None)
    local.write_bytes(appended)
    repaired = start(client)
    check('source_repair_is_visible_on_next_request', repaired['unassigned']['matched'] == 2)
    # A failure outside the session input must not erase the readable summary.
    ledger = prefix / 'ledger/projections.jsonl'
    assert ledger.is_file()
    with ledger.open('ab') as f:
        f.write(b'{broken\n')
    failed_report = start(client)
    check('report_failure_preserves_independent_summary',
          failed_report['unassigned']['status'] == 'pass' and failed_report['unassigned']['matched'] == 2
          and failed_report['evidence_basis']['recorded_runs'] is None, failed_report)
finally:
    client.close()

# No saved task: do not invoke the complete-report route just for a summary.
fresh = box / 'fresh'
repo(fresh)
source('fresh-source', fresh)
client = transport.MCP(prefix, fresh, box / 'mcp-fresh', timeout=180)
try:
    client.initialize()
    value = start(client, fresh)
    check('unsaved_start_keeps_world_summary', value['unassigned']['matched'] == 1)
finally:
    client.close()
check('unsaved_start_does_not_build_report', all(
    s['name'] != 'report.build' for t in traces(box / 'mcp-fresh/stderr')
    for ch in t.get('children', []) for s in ch.get('trace', {}).get('spans', [])))
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}', flush=True)
raise SystemExit(0 if all(checks) else 1)
