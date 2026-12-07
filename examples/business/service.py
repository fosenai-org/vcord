"""Prepare one declared external task service; no alternate task authority."""
import json
from pathlib import Path
import re
import shutil
import time
import uuid

from cord_environment import cord_task, execution

def encoded(value):
    return (json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False) + '\n').encode()

def regular_tree(root):
    if root.is_symlink() or not root.is_dir():
        raise ValueError('business material must be a regular directory')
    for path in root.rglob('*'):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError('business material contains an alias or special file')

def files(root):
    regular_tree(root)
    return {str(p.relative_to(root)): cord_task.material_digest(p)
            for p in sorted(root.rglob('*')) if p.is_file()}

def declaration(task_material):
    raw = json.loads((Path(task_material) / 'business.json').read_text())
    required = {'upstream', 'service_image', 'read_only_databases', 'writable_databases', 'judge'}
    if (not required <= set(raw) or set(raw) - required - {'public_feedback', 'action_precondition'}
            or 'public_feedback' in raw and raw['public_feedback'] != 'cord-business-public-relations/v1'):
        raise ValueError('unsupported business declaration')
    ref = raw['upstream']
    if not isinstance(ref, dict) or set(ref) != {'path', 'sha256'}:
        raise ValueError('invalid upstream material reference')
    source = Path(ref['path'])
    if (not source.is_absolute() or source.resolve() != source
            or cord_task.material_digest(source) != ref['sha256']):
        raise ValueError('upstream material identity differs')
    regular_tree(source)
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', raw['service_image']):
        raise ValueError('service image must be pinned by digest')
    ro, rw = raw['read_only_databases'], raw['writable_databases']
    if (not isinstance(ro, list) or not isinstance(rw, list) or len(rw) > 1
            or any(not isinstance(n, str) or not re.fullmatch(r'[A-Za-z0-9_-]+/state\.db', n) for n in ro + rw)
            or len(set(ro + rw)) != len(ro + rw)
            or set(ro + rw) != {str(p.relative_to(source / 'system')) for p in (source / 'system').rglob('*.db')}):
        raise ValueError('every business database must have one declared access mode')
    manifest = json.loads((source / 'manifest.json').read_text())
    tools = sorted(p.stem for p in (source / 'tools').glob('*.py')
                   if not p.name.startswith('_') and p.name != 'tools_test.py')
    expected = [{'name': name, 'url': f'http://127.0.0.1:{39101 + i}/mcp'} for i, name in enumerate(tools)]
    targets = {'workspace': ('/work/workspace', 'main'), 'system': ('/work/system', 'sidecar'),
               'tools': ('/work/tools', 'sidecar'), 'sidecar_entrypoint.py': ('/installed-agent/sidecar_entrypoint.py', 'sidecar'),
               'mcp_http.py': ('/installed-agent/mcp_http.py', 'sidecar'), 'mcp_bridge.py': ('/work/_setup/mcp_bridge.py', 'main')}
    uploads = [{'source': k, 'target': v[0], 'container': v[1]} for k, v in targets.items()]
    if (manifest.get('cwd') != '/work/workspace' or manifest.get('uploads') != uploads
            or manifest.get('mcp_servers') != expected or manifest.get('wait_ports') != list(range(39101, 39101 + len(tools)))
            or manifest.get('setup') != {'command': 'python3 /installed-agent/sidecar_entrypoint.py --start-and-detach',
                                        'container': 'sidecar', 'timeout_sec': 300} or not tools):
        raise ValueError('unsupported upstream manifest; arbitrary setup is never executed')
    for name in rw:
        if {p.name for p in (source / 'system' / name).parent.iterdir()} - {'state.db', 'schema.sql'}:
            raise ValueError('writable database directory contains undeclared files')
    return raw, source, expected

def basis_declaration(app, config, container):
    """Require the existing native dataset provider to observe both live inputs."""
    from cord_environment.public_verification import read
    manifest = Path(app) / 'cord-basis.json'
    value = read(manifest)
    wanted = {'answer.md', '.cord/world/state.json'}
    entries = value.get('files') if isinstance(value, dict) else None
    if (not isinstance(value, dict) or value.get('kind') != 'cord-dataset-manifest'
            or any(not isinstance(value.get(k), str) or not value[k].strip()
                   for k in ('dataset_id', 'version', 'schema_version'))
            or not isinstance(entries, list) or len(entries) != 2
            or any(not isinstance(item, dict) or set(item) != {'path', 'sha256'}
                   or not isinstance(item['path'], str) or item['path'] not in wanted
                   or item['sha256'] is not None for item in entries)
            or {item['path'] for item in entries} != wanted):
        raise ValueError('business requires the native two-file dataset basis with unspecified seed digests')
    expected = config.get('materials', {}).get('cord-basis.json')
    mounts = [m[:-len(':/app/cord-basis.json:ro')] for m in container.public_mounts
              if m.endswith(':/app/cord-basis.json:ro')]
    if (cord_task.material_digest(manifest) != expected or len(mounts) != 1
            or cord_task.material_digest(Path(mounts[0])) != expected):
        raise ValueError('dataset manifest must be frozen and mounted read-only')
    answer = Path(app) / 'answer.md'
    if not answer.is_file() or answer.resolve() != answer or answer.is_symlink():
        raise ValueError('answer.md must exist before native task allocation')

def prepare(task_material, app, out, container, config):
    basis_declaration(app, config, container)
    feedback = config
    config, source, endpoints = declaration(task_material)
    action = config.get('action_precondition')
    if action is not None:
        public = Path(app) / 'action-precondition.json'
        mounts = [m[:-len(':/app/action-precondition.json:ro')] for m in container.public_mounts
                  if m.endswith(':/app/action-precondition.json:ro')]
        if (not isinstance(action, dict) or set(action) != {'schema', 'source_document_row_key'}
                or action['schema'] != 'cord-benchmark-eligibility/v1'
                or not isinstance(action['source_document_row_key'], str) or not action['source_document_row_key'].strip()
                or len(action['source_document_row_key']) > 200
                or config['writable_databases'] != ['hcss_heavybid_benchmarks/state.db']
                or public.is_symlink() or json.loads(public.read_bytes()) != action
                or cord_task.material_digest(public) != feedback['materials'].get('action-precondition.json')
                or len(mounts) != 1 or cord_task.material_digest(Path(mounts[0])) != cord_task.material_digest(public)):
            raise ValueError('action precondition must be public, frozen and limited to the declared benchmark database')
        if not (Path(out) / 'home/.cord-plg/bin/cord-plg-native').is_file():
            raise ValueError('action precondition requires the installed Cord arm')
    image = config['service_image']
    inspected = json.loads(container.inspect(['image', 'inspect', image], 10))
    if len(inspected) != 1 or inspected[0]['Id'] != image or inspected[0]['Os'] != 'linux':
        raise ValueError('declared service image is unavailable; no pull or build')
    root, world = Path(out) / 'business', Path(app) / '.cord/world'
    if any(any(c in str(p) for c in (':', '\n', ',')) for p in (root, world, source, Path(__file__))):
        raise ValueError('business mount paths contain Docker delimiters')
    root.mkdir(exist_ok=False)
    world.mkdir(parents=True, exist_ok=False)
    guard_source, guard = Path(__file__).with_name('guard.py'), root / 'guard.py'
    guard_sha256 = cord_task.material_digest(guard_source)
    shutil.copyfile(guard_source, guard)
    if cord_task.material_digest(guard) != guard_sha256 or cord_task.material_digest(guard_source) != guard_sha256:
        raise ValueError('business guard copy differs from the frozen source')
    system = root / 'system'
    shutil.copytree(source / 'system', system)
    (root / 'lock').touch(exist_ok=False)
    (root / 'calls.jsonl').touch(exist_ok=False)
    (root / 'snapshots').mkdir()
    if action is not None:
        (root / 'action.json').write_bytes(encoded(action))
    if 'public_feedback' in config:
        (root / 'public-feedback.json').write_bytes(encoded({'schema': config['public_feedback']}))
    initial = {'schema': 'cord-business-world/v1', 'status': 'ready', 'files': files(system), 'failure_count': 0}
    (world / 'state.json').write_bytes(encoded(initial))
    name = 'cordbench-business-' + uuid.uuid4().hex
    args = ['docker', 'run', '-d', '--pull', 'never', '--name', name,
            '--network', container.network, '--read-only', '--cap-drop', 'ALL',
            '--security-opt', 'no-new-privileges', '--pids-limit', '96', '--memory', '512m',
            '--tmpfs', '/tmp:rw,nosuid,nodev,size=32m', '-e', 'PYTHONDONTWRITEBYTECODE=1',
            '-v', f'{system}:/work/system:ro', '-v', f'{source / "tools"}:/work/tools:ro',
            '-v', f'{root}:/business:ro', '-v', f'{root / "lock"}:/business/lock',
            '-v', f'{root / "calls.jsonl"}:/business/calls.jsonl',
            '-v', f'{root / "snapshots"}:/business/snapshots', '-v', f'{world}:/world',
            '-v', f'{guard}:/cord-business/guard.py:ro']
    if action is not None:
        args += ['-v', f'{Path(out) / "home/.cord-plg"}:/root/.cord-plg:ro',
                 '-v', f'{app}:/app:ro']
    for script in ('sidecar_entrypoint.py', 'mcp_http.py', 'mcp_bridge.py'):
        args += ['-v', f'{source / script}:/installed-agent/{script}:ro']
    for database in config['writable_databases']:
        directory = Path(database).parent
        args += ['-v', f'{system / directory}:/work/system/{directory}']
        schema = system / directory / 'schema.sql'
        if schema.exists():
            args += ['-v', f'{schema}:/work/system/{directory}/schema.sql:ro']
    # Explicit binds reject a source missing from the Docker host instead of
    # silently creating a directory (which can happen across a VM boundary).
    for index in range(len(args) - 1):
        if args[index] == '-v':
            host, target, *mode = args[index + 1].split(':')
            args[index:index + 2] = ['--mount', f'type=bind,source={host},target={target}' + (',readonly' if mode == ['ro'] else '')]
    startup = ('import importlib.util,sys; '
               's=importlib.util.spec_from_file_location("sidecar","/installed-agent/sidecar_entrypoint.py"); '
               'm=importlib.util.module_from_spec(s); s.loader.exec_module(m); '
               'm.VENV_PYTHON=sys.executable; m.MCP_HTTP_SCRIPT="/cord-business/guard.py"; m.main()')
    execution.ACTIVE['services'].append(name)
    started = execution.run_group(args + [image, 'python3', '-c', startup], out, timeout=execution.preparation_timeout(20))
    (root / 'start.json').write_bytes(encoded(started))
    if started['rc'] or started.get('timed_out') or started.get('cancelled'):
        raise ValueError('business sidecar failed to start')
    container.service_peers.add(name)
    deadline = time.monotonic() + execution.preparation_timeout(130)
    probe = 'import urllib.request; print(urllib.request.urlopen("http://127.0.0.1:39100/health",timeout=3).read().decode())'
    while time.monotonic() < deadline:
        check = execution.run_group(['docker', 'exec', name, 'python3', '-c', probe], out,
                                    timeout=min(8, max(.01, deadline - time.monotonic())))
        with (root / 'readiness.jsonl').open('a') as stream:
            stream.write(json.dumps(check) + '\n')
        if (check['rc'] == 0 and not check.get('timed_out') and not check.get('cancelled')
                and json.loads(check['stdout']).get('ok') is True):
            break
        if check.get('cancelled'):
            raise InterruptedError('business preparation cancelled')
        time.sleep(.2)
    else:
        logs = execution.run_group(['docker', 'logs', name], out, timeout=execution.preparation_timeout(3))
        (root / 'startup-failure.json').write_bytes(encoded(logs))
        raise ValueError('business MCP services did not become ready within 130s')
    (root / 'ready.json').write_bytes(encoded(check))
    container.public_mounts.append(f'{world}:/app/.cord/world:ro')
    runtime = {'service_name': name, 'image_id': image, 'system_dir': str(system), 'world_dir': str(world),
               'snapshot_root': str(root / 'snapshots'), 'calls_path': str(root / 'calls.jsonl'),
               'upstream': config['upstream'], 'initial_state': initial, 'network': container.network,
               'guard_sha256': guard_sha256}
    (root / 'runtime.json').write_bytes(encoded(runtime))
    return {'mcp_servers': {e['name']: {'type': 'http', 'url': e['url'].replace('127.0.0.1', name)} for e in endpoints},
            'runtime': runtime}

def bind_task(business, task):
    """Freeze native identity/spec observations, never a lasting basis permit."""
    root = Path(business['runtime']['calls_path']).parent
    if not (root / 'action.json').exists():
        return
    if task is None:
        raise ValueError('business action precondition requires an explicit native task')
    request = {'workspace': '/app', 'work_id': task.work_id}
    raw = task.container.run(task.app, task.home,
        ['/root/.cord-plg/bin/cord-plg-native', '--prefix', '/root/.cord-plg', '--mode', 'json', 'work-context'],
        timeout=30, work_id=task.work_id, stdin=json.dumps(request))
    value = json.loads(raw['stdout']) if raw['rc'] == 0 and not raw.get('timed_out') and not raw.get('cancelled') else {}
    if (value.get('result') != 'pass' or value.get('work_id') != task.work_id or value.get('read_only') is not True
            or not re.fullmatch(r'sha256:[0-9a-f]{64}', value.get('conditions_sha256') or '')):
        raise ValueError('native action context binding failed')
    binding = {**request, 'workflow_spec': value['workflow_spec'], 'spec_sha256': value['spec_sha256'],
               'conditions_sha256': value['conditions_sha256']}
    target = root / 'action-context.json'
    try:
        with target.open('xb') as stream:
            stream.write(encoded(binding))
    except FileExistsError:
        if target.is_symlink() or json.loads(target.read_bytes()) != binding:
            raise ValueError('registered action conditions changed; prepare a separately declared task')
        return
    (root / 'action-binding.json').write_bytes(encoded(raw))


def rebind_task(business, task, previous, current):
    """The host controller supplies reviewed old/new conditions, not model approval.

    Uses the existing service image and locks in an isolated management process.
    The agent has no Docker socket or writable binding mount. Action rules do not change.
    """
    runtime = business['runtime']; root = Path(runtime['calls_path']).parent
    if previous.get('work_id') != task.work_id or current.get('work_id') != task.work_id:
        raise ValueError('condition change belongs to another task')
    mounts = [(root, '/business', False), (runtime['world_dir'], '/world', False),
              (runtime['system_dir'], '/work/system', True), (task.app, '/app', True),
              (runtime['world_dir'], '/app/.cord/world', True),
              (Path(task.home) / '.cord-plg', '/root/.cord-plg', True),
              (Path(__file__).with_name('guard.py'), '/cord-business/guard.py', True)]
    argv = ['--pull', 'never', '--network', 'none', '--read-only',
            '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges', '--pids-limit', '32', '--memory', '128m']
    for source, target, readonly in mounts:
        argv += ['--mount', f'type=bind,source={source},target={target}' + (',readonly' if readonly else '')]
    raw = execution.in_container([*argv, '--entrypoint', 'python3', runtime['image_id'],
        '/cord-business/guard.py', '--rebind'], task.out, timeout=35,
        stdin=json.dumps({'previous': previous, 'next': current}))
    with (root / 'action-rebinding-requests.jsonl').open('a') as stream:
        stream.write(json.dumps(raw) + '\n')
    result = json.loads(raw['stdout']) if raw['rc'] == 0 and raw.get('container_cleanup') == 'pass' and not raw.get('timed_out') and not raw.get('cancelled') else {}
    if result.get('result') != 'pass' or result.get('world_unchanged') is not True:
        raise ValueError('condition rebinding refused; retain request and inspect current binding before retry')
    return result
