#!/bin/sh
# W4: CORD_PLG_TIMING is a default-off diagnostic. Off: no stderr line. On: one
# versioned JSON line per native invocation / MCP tool call on stderr, naming
# spans and microseconds only; stdout, exit codes and every record identical.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/timing-flag.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=timing-flag\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
[ -x "$PREFIX/bin/cord-plg-native" ] || { echo "not_run: this suite needs the native pair (PLG_TEST_NATIVE_DIR)"; exit 0; }
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0 HOME="$PREFIX/home"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_POLICY CORD_PLG_MCP_TOOLS CORD_PLG_MCP_START_BUNDLE CORD_PLG_WORK_ID CORD_PLG_MCP_DETAIL CORD_PLG_TIMING
python3 -B - "$BOX" "$ROOT" <<'PY'
import json, os, re, shutil, subprocess, sys
from pathlib import Path

box = Path(sys.argv[1])
checks = []


def check(name, ok, detail=''):
    checks.append((name, bool(ok)))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or not detail else ' -- ' + str(detail)[:400]), flush=True)


def git(work, *args):
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)


def make_workspace(path):
    path.mkdir(parents=True)
    git(path, 'init', '-q'); git(path, 'config', 'user.email', 'x@y'); git(path, 'config', 'user.name', 'x')
    (path / 'f').write_text('base\n'); git(path, 'add', 'f'); git(path, 'commit', '-qm', 'base')


def normalize(text, root):
    text = text.replace(str(root), '/fixture')
    text = re.sub(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z', '<ts>', text)
    text = re.sub(r'\d{4}-\d{2}-\d{2} \d{2}:\d{2}Z', '<minute>', text)
    text = re.sub(r'#\d{2}:\d{2}:\d{2}', '#<time>', text)
    text = re.sub(r'"at":\s*\d{9,}', '"at":<epoch>', text)
    # Rendered byte counts follow the raw (clock-bearing) text, not the normalized one.
    text = re.sub(r'"bytes":\s*\d+', '"bytes":<n>', text)
    text = re.sub(r'"(duration_ms|elapsed_ms|admitted_ms|wall_ms)":\s*\d+', r'"\1":<n>', text)
    text = re.sub(r'took \d+(?:\.\d+)? s|took \d+ min \d+ s', 'took <t>', text)
    digests = {}
    def stable(m):
        real = m.group(0)
        return digests.setdefault(real, ('h%03d' % len(digests) + '0' * 64)[:len(real)])
    text = re.sub(r'(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])', stable, text)
    # The default task id hashes the workspace path, which differs per copy.
    text = re.sub(r'(?<=work-)[0-9a-f]{32}(?![0-9a-f])', stable, text)
    def prefix(m):
        h = m.group(0)
        for real, placeholder in digests.items():
            if real.startswith(h):
                return placeholder[:len(h)]
        return h
    text = re.sub(r'(?<![0-9a-f])[0-9a-f]{12,63}(?![0-9a-f])', prefix, text)
    return text


def run(root, args, cwd, stdin=None, timing=False):
    env = dict(os.environ, CORD_PLG_PREFIX=str(root / 'prefix'), HOME=str(root / 'prefix/home'))
    env.pop('CORD_PLG_TIMING', None)
    if timing:
        env['CORD_PLG_TIMING'] = '1'
    p = subprocess.run([str(root / 'prefix/bin/cord-plg'), *args], cwd=cwd, env=env, text=True,
                       input=stdin, capture_output=True, timeout=120)
    return p


def sequence(root, timing):
    """The same calls on an isolated copy; returns (normalized outputs, stderr lines)."""
    work = root / 'work'
    outs, errs = [], []
    hook = json.dumps(dict(session_id='t', cwd=str(work), hook_event_name='SessionStart', source='startup'))
    post = json.dumps(dict(session_id='t', cwd=str(work), hook_event_name='PostToolUse', tool_name='Bash',
                           tool_input={'command': 'python3 -m unittest -q'},
                           tool_response={'stdout': 'Ran 3 tests in 0.01s\n\nOK\n', 'stderr': '', 'exit_code': 0},
                           duration_ms=4200))
    calls = [
        (['--json', 'start'], None),
        (['start', '--hook'], hook),
        (['--json', 'memory', 'save', '--merge'], json.dumps({'stage_note': 'timing fixture', 'next': 'compare'})),
        (['hook', 'post-tool'], post),
        (['start', '--agent'], None),
        (['--json', 'start'], None),
    ]
    for args, stdin in calls:
        p = run(root, args, work, stdin, timing)
        outs.append((' '.join(args), p.returncode, normalize(p.stdout, root)))
        errs.append((' '.join(args), p.stderr))
    # MCP: one connection, one memory_start
    msgs = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'}),
            dict(jsonrpc='2.0', method='notifications/initialized'),
            dict(jsonrpc='2.0', id=1, method='tools/call', params={'name': 'memory_start', 'arguments': {'workspace': str(work)}})]
    p = run(root, ['mcp'], work, ''.join(json.dumps(m) + '\n' for m in msgs), timing)
    reply = [json.loads(l) for l in p.stdout.splitlines() if l.strip()]
    reply = [r for r in reply if r.get('id') == 1]
    outs.append(('mcp memory_start', p.returncode, normalize(json.dumps(reply, sort_keys=True), root)))
    errs.append(('mcp memory_start', p.stderr))
    return outs, errs


def records(root):
    """Complete ledger/events/hook state/capsules (not selected field counts).
    One normalization pass preserves repeated identifier equality across records.
    Capsule traversal follows parent links, not digest lexical ordering.
    """
    prefix = root / 'prefix'
    out = {}
    ledger = prefix / 'ledger/projections.jsonl'
    out['ledger'] = [json.loads(l) for l in ledger.read_text().splitlines() if l.strip()] if ledger.exists() else []
    out['sessions'] = [[json.loads(l) for l in f.read_text().splitlines() if l.strip()]
                       for f in sorted((prefix / 'sessions').glob('*/events.jsonl'))]
    out['hook_state'] = [json.loads(f.read_text()) for f in sorted((prefix / 'hook-state').glob('*.json'))]
    caps = {f.parent.name: json.loads(f.read_text()) for f in (prefix / 'workspace-checkpoints').glob('*/capsule.json')}
    def depth(k, seen=()):
        assert k not in seen, 'capsule cycle'
        parent = caps[k].get('lineage', {}).get('parent_capsule_sha256')
        if parent:
            parent = parent.removeprefix('sha256:')
            assert parent in caps, 'dangling parent reference'
            return 1 + depth(parent, seen + (k,))
        return 0
    out['capsules'] = [{'sha': k, 'content': caps[k]} for k in sorted(caps, key=lambda k: (depth(k), json.dumps(caps[k].get('fields'), sort_keys=True)))]
    return {'snapshot': normalize(json.dumps(out, sort_keys=True), root)}


# One snapshot, two isolated copies (the saves write), the same sequence.
snapshot = box / 'snapshot'
shutil.copytree(box / 'prefix', snapshot / 'prefix', symlinks=True)
make_workspace(snapshot / 'work')
copies = {}
for label in ('off', 'on'):
    root = box / label
    shutil.copytree(snapshot, root, symlinks=True)
    # The git workspace path must be the same string in both copies for the
    # outputs to compare; normalize() maps each copy's root to /fixture.
    copies[label] = (sequence(root, timing=(label == 'on')), records(root))

(off_outs, off_errs), off_records = copies['off']
(on_outs, on_errs), on_records = copies['on']

check('exit_codes_identical', [o[1] for o in off_outs] == [o[1] for o in on_outs],
      [(o[0], o[1]) for o in off_outs] + [(o[0], o[1]) for o in on_outs])
def first_difference(a, b):
    i = next((k for k, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
    return (a[max(0, i - 80):i + 120], b[max(0, i - 80):i + 120])


for (name, _, a), (_, _, b) in zip(off_outs, on_outs):
    check('stdout_identical:' + name.replace(' ', '_'), a == b, first_difference(a, b) if a != b else '')
check('stdout_identical_every_call', all(a == b for (_, _, a), (_, _, b) in zip(off_outs, on_outs)) and len(off_outs) == len(on_outs) == 7)
def record_difference(a, b):
    keys = sorted(set(a) ^ set(b))
    if keys:
        return ('keys', keys[:5])
    for k in a:
        if a[k] != b.get(k):
            x, y = a[k], b[k]
            if isinstance(x, list) and isinstance(y, list):
                for i, (p, q) in enumerate(zip(x, y)):
                    if p != q:
                        return (k, i, p, q)
                return (k, 'length', len(x), len(y))
            return (k, x, y)
    return None


check('records_identical', off_records == on_records, record_difference(off_records, on_records))
check('off_has_no_stderr', all(not e.strip() for _, e in off_errs), [(n, e[:200]) for n, e in off_errs if e.strip()])

lines_by_call = {}
for name, err in on_errs:
    lines = [l for l in err.splitlines() if l.strip()]
    lines_by_call[name] = lines
check('on_has_exactly_one_line_per_native_call', all(len(v) == 1 for k, v in lines_by_call.items()),
      {k: len(v) for k, v in lines_by_call.items()})
parsed = {}
ok_schema = True
for name, lines in lines_by_call.items():
    try:
        v = json.loads(lines[0])
    except Exception:
        ok_schema = False
        break
    parsed[name] = v
    ok_schema = ok_schema and v.get('schema') == 'cord-plg-timing/v1' and isinstance(v.get('spans'), list) \
        and isinstance(v.get('total_us'), int) and v.get('complete') is True and v.get('truncated') is False
check('on_lines_are_versioned_json', ok_schema, {k: lines_by_call[k][0][:200] for k in lines_by_call})
names = {n: [s['name'] for s in parsed[n]['spans']] for n in parsed} if ok_schema else {}
check('start_json_names_the_segments', ok_schema and {'native.execute', 'git.scope_fast', 'git.observe_scope'} <= set(names.get('--json start', [])), names.get('--json start'))
check('start_agent_renders_through_a_span', ok_schema and {'render.first_screen', 'ledger.append'} <= set(names.get('start --agent', [])), names.get('start --agent'))
check('post_tool_names_its_segments', ok_schema and {'hook_state.load', 'hook.post_tool'} <= set(names.get('hook post-tool', [])), names.get('hook post-tool'))
check('mcp_call_is_one_line_named_by_tool', ok_schema and parsed.get('mcp memory_start', {}).get('context') == 'mcp memory_start'
      and {'mcp.tools_call', 'store.read_selected'} <= set(names.get('mcp memory_start', [])) and names.get('mcp memory_start', [''])[0] == 'mcp.tools_call',
      (parsed.get('mcp memory_start', {}).get('context'), names.get('mcp memory_start')))
check('nesting_and_exclusive_time_are_consistent', ok_schema and all(
    s['dur_us'] is not None and s['exclusive_us'] <= s['dur_us'] and (s['parent'] is None or s['parent'] < i)
    for v in parsed.values() for i, s in enumerate(v['spans'])))
check('spans_have_no_private_paths_or_text', ok_schema and all(
    str(box) not in l and '/Users/' not in l and 'timing fixture' not in l and 'unittest' not in l
    for lines in lines_by_call.values() for l in lines))
# Residual cost of the off branch: one atomic load per span; not zero. Reported, not asserted.
print('metric off_stderr_bytes=0 on_stderr_bytes=' + str(sum(len(l.encode()) for ls in lines_by_call.values() for l in ls)), flush=True)

exec(compile((Path(sys.argv[2]) / 'tests/acceptance/fixtures/timing-negative.py').read_text(), 'timing-negative.py', 'exec'))

# An explicit task's start reads the ledger for the time of another task's
# save only when that save changed a file both touched.
overlap = box / 'overlap'
shutil.copytree(snapshot, overlap, symlinks=True)
shared = overlap / 'shared'
make_workspace(shared)
(shared / 'f').write_text('draft before either save\n')
saved = lambda label: json.dumps(dict(objective=label, constraints=[], stage=label, unresolved=[label],
                                      evidenceRefs=[{'locator': 'f'}], next=label))
first, second = (json.loads(run(overlap, ['--json', 'start', '--new-task'], shared).stdout)['work_id'] for _ in range(2))
for wid, label in ((first, 'FIRST'), (second, 'SECOND')):
    run(overlap, ['--json', '--work-id', wid, 'memory', 'save'], shared, saved(label))


def explicit_start():
    p = run(overlap, ['--json', '--work-id', first, 'start'], shared, timing=True)
    spans = [s['name'] for s in json.loads(p.stderr.strip().splitlines()[-1])['spans']]
    return json.loads(p.stdout).get('other_task_changes'), spans


changes, spans = explicit_start()
check('explicit_start_without_an_overlap_does_not_read_ledger_times', changes == []
      and 'report.ledger_times' not in spans and 'start.git_observation' in spans, (changes, spans))
(shared / 'f').write_text('changed by SECOND\n')
run(overlap, ['--json', '--work-id', second, 'memory', 'save', '--merge'], shared, json.dumps({'stage_note': 'SECOND edited f'}))
changes, spans = explicit_start()
check('overlapping_change_still_carries_the_time_it_was_saved', len(changes or []) == 1
      and changes[0].get('work_id') == second and isinstance(changes[0].get('observed_at'), str)
      and 'report.ledger_times' in spans, (changes, spans))

ok = sum(1 for _, o in checks if o)
bad = sum(1 for _, o in checks if not o)
print(f'summary pass={ok} failed={bad}')
raise SystemExit(1 if bad else 0)
PY
