"""Compare the public readers on one synthetic workspace at four independent sizes."""
import concurrent.futures
import contextlib
import ctypes
import fcntl
import hashlib
import json
import os
import platform
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import time


def exec_read_only(argv):
    # Linux Landlock confines this child and its descendants without changing
    # the ownership and modes that Cord checks on its source files.
    libc = ctypes.CDLL(None, use_errno=True)

    def checked(result):
        if result < 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))
        return result

    create, add_rule, restrict = 444, 445, 446
    abi = checked(libc.syscall(create, 0, 0, 1))
    write_file = 1 << 1
    writes = write_file | sum(1 << bit for bit in range(4, 13))
    if abi >= 2:
        writes |= 1 << 13  # REFER
    if abi >= 3:
        writes |= 1 << 14  # TRUNCATE
    rights = ctypes.c_uint64(writes)
    rules = checked(libc.syscall(create, ctypes.byref(rights), ctypes.sizeof(rights), 0))
    null = os.open(os.devnull, os.O_PATH)

    class PathRule(ctypes.Structure):
        _pack_ = 1
        _fields_ = [('allowed_access', ctypes.c_uint64), ('parent_fd', ctypes.c_int32)]

    checked(libc.syscall(add_rule, rules, 1, ctypes.byref(PathRule(write_file, null)), 0))
    checked(libc.prctl(38, 1, 0, 0, 0))
    checked(libc.syscall(restrict, rules, 0))
    os.close(null)
    os.close(rules)
    os.execv(argv[0], argv)


if sys.argv[1] == 'read-only':
    exec_read_only(sys.argv[2:])


box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
store = prefix / 'workspace-checkpoints'
generation = store / '.task-generation-v1'
sessions = prefix / 'sessions'
index = sessions / '.active-index'
manifest = index / 'catalog/current.json'
cli = str(prefix / 'bin/cord-plg')
native_hook = [str(prefix / 'bin/cord-plg-native'), '--prefix', str(prefix), '--mode', 'hook']
sid = 'reader-session'
env = {k: v for k, v in os.environ.items() if not k.startswith(('CORD_PLG_', 'GIT_'))}
env.update(HOME=str(prefix / 'home'), CORD_PLG_PREFIX=str(prefix), CORD_PLG_HOST='claude-code',
           CORD_PLG_TIMING='1', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
checks = []


def check(label, value, detail=None):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + label,
          '' if value or detail is None else repr(detail)[:700], flush=True)


def observe(label, since, line=None):
    seconds = round(time.monotonic() - since, 3)
    print('# observation', json.dumps(dict(entry=label, seconds=seconds, reference_seconds=line)),
          flush=True)


def invoke(args, payload=None, label=None, line=None, wrapper=(), overrides=None, entry=(cli,)):
    since = time.monotonic()
    p = subprocess.run([*wrapper, *entry, *args], input=json.dumps(payload) if payload is not None else '',
                       env=dict(env, **(overrides or {})), cwd=work, text=True, capture_output=True, timeout=120)
    if label:
        observe(label, since, line)
    if p.returncode:
        raise RuntimeError((args, p.returncode, p.stdout[-900:], p.stderr[-600:]))
    traces = [json.loads(row) for row in p.stderr.splitlines()
              if row.startswith('{"schema":"cord-plg-timing/')]
    if entry == native_hook and args == ['start']:
        return p.stdout, traces
    return json.loads(p.stdout) if p.stdout.strip() else {}, traces


def query(*args, **kwargs):
    return invoke(['--json', *args], **kwargs)[0]


def report(work_id=None, label=None, line=None, wrapper=(), overrides=None):
    scope = ['--work-id', work_id] if work_id else []
    body, traces = invoke(['--json', *scope, 'memory', 'report'], label=label, line=line, wrapper=wrapper, overrides=overrides)
    assert traces and body['result'] == 'pass', (body, traces)
    return body, traces[-1]['counters']


def hook(name, event, **fields):
    args = ['start'] if name == 'start' else ['hook', name]
    return invoke(args, dict(cwd=str(work), session_id=sid, hook_event_name=event, **fields),
                  label=event, line=2 if name == 'start' else None, entry=native_hook)[0]


def add_checkpoints(seed, count):
    pointers = [p for p in [store / 'active.json', *(store / 'selections').rglob('active.json')]
                if p.exists() and json.loads(p.read_bytes()).get('capsule_sha256') == seed]
    assert pointers and count > 1
    node = json.loads((store / seed[7:] / 'capsule.json').read_bytes())
    head = seed
    for i in range(1, count):
        node['lineage'] = dict(kind='resume', parent_capsule_sha256=head,
                               parent_head=node['workspace_identity']['head'])
        node['fields']['stage']['value'] = f'milestone {i}'
        raw = (json.dumps(node, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
        digest = hashlib.sha256(raw).hexdigest()
        path = store / digest / 'capsule.json'
        path.parent.mkdir(mode=0o700)
        path.write_bytes(raw)
        path.chmod(0o600)
        head = 'sha256:' + digest
    for p in pointers:
        doc = json.loads(p.read_bytes())
        doc.update(capsule_sha256=head, capsule_path=str(path))
        p.write_text(json.dumps(doc) + '\n')
    return head


def add_sessions(start, end):
    for i in range(start, end):
        name = f'synthetic-{i}'
        d = sessions / name
        d.mkdir(mode=0o700)
        stamp = '2020-01-01T00:00:00Z'
        meta = dict(schema='cord-plg-session/v1', session_id=name, workspace=str(work),
                    host='fixture', source='startup', started=stamp, ended=stamp,
                    end_kind='stopped', events=1)
        (d / 'meta.json').write_text(json.dumps(meta))
        (d / 'events.jsonl').write_text(json.dumps(dict(kind='prompt', attribution='unassigned',
                                            text='fixture ' + name, ts=stamp)) + '\n')


def qualify(n, session_count, head):
    label = f'{n}-nodes-{session_count}-sessions'
    start = query('start', label=label + '-first-start')
    hot_start = query('start', label=label + '-hot-start', line=1.5)
    assert hot_start['continuation']['capsule_sha256'] == head
    assert hot_start['unassigned'] == start['unassigned']
    assert start['continuation']['capsule_sha256'] == head, start['continuation']
    check(label + '-sessions', start['unassigned']['matched'] == session_count, start['unassigned'])
    cold, _ = report(label=label + '-report')
    hot, counts = report(label=label + '-repeat', line=3.5)
    check(label + '-report', hot == cold and hot['work']['checkpoints'] == n
          and hot['work']['capsule_sha256'] == head and counts.get('view.hits') == 1, counts)
    return hot


def files_digest(paths):
    return {p: hashlib.sha256(p.read_bytes()).digest() for p in paths}


def facts():
    return [p for p in generation.glob('*.json') if len(p.stem) == 64]


def remove(paths):
    for p in paths:
        if p.is_dir():
            shutil.rmtree(p)
        elif p.exists():
            p.unlink()


def full_cold():
    paths = facts() + [index, generation / 'view-v1', generation / 'history-v1',
                       prefix / 'cache/git-roots', prefix / 'ledger/.report-fold-v1',
                       prefix / 'ledger/.append-coverage-v1.json']
    for pattern in ('*/.validated-v1.json', '*/.report-inputs', '*/.file-fold-v1', '*/.source-origin-v1'):
        paths.extend(sessions.glob(pattern))
    remove(paths)


def strict_reports(label, truth):
    reads = [report(label=label + suffix, line=20) for suffix in ('-first', '-repeat')]
    check(label + '-same-report', all(body == truth for body, _ in reads))
    check(label + '-both-strict', all(counts.get('view.hits', 0) == 0
          and counts.get('capsule.query_reads') == truth['work']['checkpoints'] for _, counts in reads),
          [dict(reads=c.get('capsule.query_reads'), hits=c.get('view.hits', 0)) for _, c in reads])


def reports_after_one_start(truth, missing):
    start = query('start')
    restored = missing.is_file()
    observations = [report() for _ in range(2)]
    print('# after start', json.dumps(dict(fact_restored=restored, reads=[
        [c.get(k, 0) for k in ('capsule.query_reads', 'generation.source_reads', 'view.hits')]
        for _, c in observations])), flush=True)
    assert start['continuation']['capsule_sha256'] == truth['work']['capsule_sha256']
    assert all(body == truth for body, _ in observations)
    return restored, [counts for _, counts in observations]


@contextlib.contextmanager
def locked(path):
    path.parent.mkdir(exist_ok=True, mode=0o700)
    with path.open('a') as guard:
        path.chmod(0o600)
        fcntl.flock(guard, fcntl.LOCK_EX)
        yield


def main():
    native = prefix / 'bin/cord-plg-native'
    print('# platform', platform.system(), platform.machine(), 'cpu', os.cpu_count(),
          'load', os.getloadavg(), 'native', hashlib.sha256(native.read_bytes()).hexdigest(), flush=True)
    work.mkdir()
    settings = prefix / 'home/.claude/settings.json'
    settings.parent.mkdir()
    display = f'env CORD_PLG_HOST=claude-code {prefix}/bin/cord-plg-native --prefix {prefix} --mode hook hook message-display'
    settings.write_text(json.dumps({'hooks': {'MessageDisplay': [
        {'matcher': '', 'hooks': [{'type': 'command', 'command': display, 'timeout': 30}]}]}}))
    for args in (['init', '-q'], ['config', 'user.email', 'test@example.invalid'],
                 ['config', 'user.name', 'fixture']):
        subprocess.run(['git', *args], cwd=work, env=env, check=True)
    (work / 'f').write_text('fixture\n')
    subprocess.run(['git', 'add', 'f'], cwd=work, env=env, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, env=env, check=True)
    hook('start', 'SessionStart', source='startup')
    saved = query('memory', 'save', label='cli-save', payload=dict(objective='reader fixture', constraints=[],
                  stage='begin', unresolved=['keep this'], evidenceRefs=[], next='continue'))
    root = saved['capsule_sha256']
    add_sessions(0, 1)
    qualify(1, 1, root)
    add_sessions(1, 64)
    qualify(1, 64, root)
    for i in range(1, 64):
        shutil.rmtree(sessions / f'synthetic-{i}')
    head = add_checkpoints(root, 1024)
    qualify(1024, 1, head)
    add_sessions(1, 64)
    truth = qualify(1024, 64, head)
    originals = files_digest(store.glob('*/capsule.json'))
    session_sources = files_digest(p for name in ('meta.json', 'events.jsonl') for p in sessions.glob('synthetic-*/' + name))
    missing = facts()
    assert len(missing) == 1024
    remove(missing)
    strict_reports('default-generation-loss', truth)
    restored, observations = reports_after_one_start(truth, generation / (head[7:] + '.json'))
    check('start_can_rebuild_the_same_default_fixture', restored and len(facts()) == len(missing)
          and all(c.get('view.hits') == 1 and c.get('capsule.query_reads', 0) <= 2
                  and c.get('generation.source_reads', 0) == 0 for c in observations), observations)
    parent = json.loads((store / head[7:] / 'capsule.json').read_bytes())['lineage']['parent_capsule_sha256']
    interior = generation / (parent[7:] + '.json')
    assert interior.is_file() and parent not in (head, root)
    remove([interior, generation / 'view-v1'])
    assert (generation / (head[7:] + '.json')).is_file() and not interior.exists()
    strict_reports('missing-interior', truth)
    restored, observations = reports_after_one_start(truth, interior)
    if not restored:
        check('unrepaired_interior_keeps_strict_evidence', all(
            c.get('view.hits', 0) == 0 and c.get('capsule.query_reads') == 1024 for c in observations))
        print('# known gap: one start did not restore the interior generation fact', flush=True)
    full_cold()
    first, counts = report(label='full-cold-report', line=35)
    check('full_cold_report_preserves_all_facts', first == truth and not index.exists()
          and counts.get('capsule.query_reads', 0) >= 1024, counts)
    query('start')
    attachment = hook('start', 'SessionStart', source='resume')
    check('resume_includes_selected_objective', 'reader fixture' in attachment)
    query('start')
    assert manifest.exists()
    remove([manifest])
    with locked(manifest.parent / 'rebuild.lock'):
        start, traces = invoke(['--json', 'start'])
        check('busy_catalog_reads_all_sessions', start['unassigned']['matched'] == 64
              and not manifest.exists() and traces[-1]['counters'].get('session.catalog_build_busy', 0) > 0)
    query('start')
    check('catalog_recovers_after_release', manifest.is_file())
    check('originals_intact_after_rebuild', files_digest(store.glob('*/capsule.json')) == originals
          and files_digest(session_sources) == session_sources)
    exercise_entries(head)
    exercise_registered()
    print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
    return 0 if all(checks) else 1


def events():
    return [json.loads(line) for line in (sessions / sid / 'events.jsonl').read_text().splitlines()]


def provisions():
    return [e for e in events() if e.get('kind') == 'report_delivered' and e.get('channel') == 'display']


@contextlib.contextmanager
def connection():
    with (box / 'mcp.stderr').open('a') as stderr:
        p = subprocess.Popen([cli, 'mcp'], cwd=work, env=env, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=stderr, text=True)
        sequence = 0

        def send(message):
            p.stdin.write(json.dumps(dict(jsonrpc='2.0', **message)) + '\n')
            p.stdin.flush()

        def rpc(method, params):
            nonlocal sequence
            since = time.monotonic()
            sequence += 1
            send(dict(id=sequence, method=method, params=params))
            assert select.select([p.stdout], [], [], 90)[0], 'MCP deadline'
            reply = json.loads(p.stdout.readline())
            label = params.get('name', method)
            if label == 'memory_start':
                label = 'mcp-detail' if 'details' in params.get('arguments', {}) else 'mcp-first-screen'
            observe(label, since)
            assert reply['id'] == sequence and 'error' not in reply, reply
            result = reply['result']
            assert not result.get('isError'), result
            return result

        try:
            init = rpc('initialize', dict(protocolVersion='2025-06-18', capabilities={},
                                         clientInfo=dict(name='reader-fixture', version='1')))
            assert init['serverInfo']['name']
            send(dict(method='notifications/initialized'))
            yield lambda name, args: rpc('tools/call', dict(name=name, arguments=args))['structuredContent']
        finally:
            p.stdin.close()
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
                raise
            p.stdout.close()
            assert p.returncode == 0


def exercise_entries(head):
    structure = query('memory', 'details', '--field', 'structure', '--capsule', head,
                    label='cli-structure', line=2)
    hook('user-prompt', 'UserPromptSubmit', prompt='reader history sentinel')
    history = query('memory', 'history', '--kind', 'prompt', '--last', '5', label='cli-history')
    check('history_selects_this_session_prompt', 1 <= len(history['entries']) <= 5
          and any(row.get('session') == sid and 'reader history sentinel' in json.dumps(row)
                  for row in history['entries']), history['entries'][:1])
    check('cli_structure_names_current_head', structure['capsule_sha256'] == head and structure['field'] == 'structure')
    details = query('memory', 'details', '--field', 'unresolved', '--capsule', head)
    before = set(store.glob('*/capsule.json'))
    with connection() as call:
        for i in range(2):
            selected = call('memory_start', dict(workspace=str(work)))
            assert selected['result'] == 'ready'
            wid = selected['task_context']['work_id']
            page = call('memory_start', dict(details=dict(field='unresolved', capsule_sha256=head)))
            check(f'mcp_detail_{i}_matches_cli', page == details and page['capsule_sha256'] == head
                  and 'keep this' in json.dumps(page['items']), {k: (page[k], v) for k, v in details.items() if page.get(k) != v})
        saved = call('memory_save', dict(stage_note='exactly one new save', report=True))
        check('initialized_save_reports_same_task', saved['task_context']['work_id'] == wid
              and saved['user_report']['work_id'] == wid)
    new = set(store.glob('*/capsule.json')) - before
    assert len(new) == 1, new
    path = new.pop()
    check('mcp_save_appended_once', json.loads(path.read_bytes())['lineage']['parent_capsule_sha256'] == head)
    hook('user-prompt', 'UserPromptSubmit', prompt='inspect f')
    tool = dict(tool_use_id='w6-read', tool_name='Read', tool_input=dict(file_path=str(work / 'f')))
    pre = hook('pre-tool', 'PreToolUse', **tool)
    check('read_tool_allowed', pre.get('hookSpecificOutput', {}).get('permissionDecision') not in ('deny', 'ask'))
    hook('post-tool', 'PostToolUse', tool_response=dict(content='fixture'), **tool)
    check('post_tool_records_one_read_for_selected_task', sum(
        e.get('kind') == 'tool' and e.get('name') == 'Read' and e.get('task_id') == wid
        and e.get('request_id') == 'post-tool:w6-read' for e in events()) == 1)
    marker = dict(final=True, delta='Cord report:', turn_id='fixture-turn', message_id='fixture-display', index=0)
    deadline_retry(marker)
    previous = len(provisions())
    shown = hook('message-display', 'MessageDisplay', **marker)
    provided = provisions()
    assert len(provided) == previous + 1, (shown, provided[-1:])
    last = provided[-1]
    check('display_provides_selected_capsule', last['text'] in shown['hookSpecificOutput']['displayContent']
          and last['scope']['capsule_sha256'] == 'sha256:' + path.parent.name
          and last['level'] == 'provided' and 'displayed' not in last)
    hook('message-display', 'MessageDisplay', **marker)
    stop = hook('stop', 'Stop', last_assistant_message='Cord report:', stop_hook_active=False)
    check('stop_and_repeat_do_not_duplicate_provision', provisions() == provided and 'systemMessage' not in stop,
          [len(provided), len(provisions()), stop])


def deadline_retry(marker):
    # Pause a real repository read in an isolated hook process group. The host
    # deadline covers the whole command, including Git and the launcher.
    shim = box / 'deadline-bin'
    shim.mkdir()
    entered = box / 'entered-git'
    git = shim / 'git'
    git.write_text('#!' + sys.executable + '\n'
                   'import os, signal\n'
                   'open(os.environ["READER_ENTERED"], "w").close()\n'
                   'os.killpg(os.getsid(0), signal.SIGSTOP)\n'
                   'raise SystemExit(99)\n')
    git.chmod(0o700)
    stalled = dict(env, PATH=str(shim) + os.pathsep + env['PATH'], READER_ENTERED=str(entered))
    before = provisions()
    pointers = files_digest((store / 'selections').rglob('active.json'))
    since = time.monotonic()
    proc = subprocess.Popen([*native_hook, 'hook', 'message-display'], cwd=work, env=stalled,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, start_new_session=True)
    payload = dict(marker, cwd=str(work), session_id=sid, hook_event_name='MessageDisplay')
    timed_out = False
    try:
        proc.communicate(json.dumps(payload), timeout=30)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if proc.poll() is None:
            os.killpg(proc.pid, signal.SIGKILL)
        proc.communicate(timeout=10)
    observe('display-host-deadline', since, 30)
    check('interrupted_display_keeps_cursor_and_head', timed_out and entered.exists()
          and before == provisions() and files_digest(pointers) == pointers)


def read_only_prefix(wid, truth):
    if sys.platform == 'darwin':
        rule = '(version 1)(allow default)(deny file-write* (subpath ' + json.dumps(str(prefix)) + '))'
        wrapper = ['/usr/bin/sandbox-exec', '-p', rule]
    else:
        wrapper = [sys.executable, '-B', __file__, 'read-only']
    def contents():
        return files_digest(p for p in prefix.rglob('*') if p.is_file())

    before = contents()
    probe = subprocess.run([*wrapper, sys.executable, '-c',
                            'import sys; open(sys.argv[1], "x").close()', str(prefix / 'write-probe')],
                           cwd=work, env=env, capture_output=True)
    assert probe.returncode != 0 and b'PermissionError' in probe.stderr, probe.stderr
    body, counts = report(wid, wrapper=wrapper)
    check('read_only_report_preserves_content', body == truth
          and counts.get('capsule.query_reads', 0) >= truth['work']['checkpoints']
          and counts.get('view.generation_repair_skips') == 1 and contents() == before)


def exercise_registered():
    start = query('start')
    wid = start['task']['work_id']
    args = ['--work-id', wid, 'memory', 'register-task', '--workspace', str(work),
            '--expected-capsule', start['continuation']['capsule_sha256']]
    plan = query(*args, '--dry-run')
    registered = query(*args, '--apply-plan', plan['plan_sha256'])
    head = registered['capsule_sha256']
    truth, _ = report(wid)
    material = files_digest(store.glob('*/capsule.json'))
    full_cold()
    with locked(store / '.task-generation-builds-v1' / head[7:]):
        body, stats = report(wid)
        check('registered_busy_serves_strict_report', body == truth and stats.get('view.generation_repair_skips') == 1, stats)
    read_only_prefix(wid, truth)
    shim = box / 'interleave-bin'
    shim.mkdir()
    git = shim / 'git'
    git.write_text("""#!/bin/sh
if [ ! -e "$READER_READY" ]; then
    touch "$READER_READY" || exit 1
    while [ ! -e "$READER_RELEASE" ]; do sleep 0.05; done
fi
exec "$READER_REAL_GIT" "$@"
""")
    git.chmod(0o700)

    @contextlib.contextmanager
    def readers_at_git(pool, labels):
        release = box / (labels[0] + '-release')
        ready = [box / (label + '-ready') for label in labels]
        futures = [pool.submit(report, wid, overrides=dict(PATH=str(shim) + os.pathsep + env['PATH'],
                         READER_REAL_GIT=shutil.which('git', path=env['PATH']), READER_READY=str(marker),
                         READER_RELEASE=str(release))) for marker in ready]
        try:
            deadline = time.monotonic() + 30
            while not all(p.exists() for p in ready):
                for f in futures:
                    if f.done():
                        raise RuntimeError(('report left before rendezvous', f.result()))
                if time.monotonic() >= deadline:
                    raise RuntimeError('report did not reach its git query')
                time.sleep(0.025)
            yield futures
        finally:
            release.touch()

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        with readers_at_git(pool, ['first-a', 'first-b']) as futures:
            pass
        replies = [f.result() for f in futures]
    warm, stats = report(wid)
    check('registered_parallel_first_reads_converge', all(b == truth for b, _ in replies)
          and any(t.get('capsule.query_reads', 0) >= truth['work']['checkpoints'] for _, t in replies)
          and warm == truth and stats.get('view.hits') == 1 and files_digest(material) == material)
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
        with readers_at_git(pool, ['read-across-publication']) as reads:
            saved = query('--work-id', wid, 'memory', 'save', '--merge',
                          payload=dict(stage_note='parallel save'))
        body, _ = reads[0].result()
    after, _ = report(wid)
    check('reader_racing_save_observes_one_complete_revision', body in (truth, after)
          and after['work']['capsule_sha256'] == saved['capsule_sha256']
          and after['work']['checkpoints'] == truth['work']['checkpoints'] + 1
          and len(set(store.glob('*/capsule.json')) - material.keys()) == 1)


if __name__ == '__main__':
    sys.exit(main())
