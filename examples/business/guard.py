"""Guard the upstream MCP wrapper; task decisions remain native Cord's."""
import fcntl
from contextlib import closing, ExitStack
import hashlib
import importlib.util
import inspect
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import time

ROOT = Path('/business')
SYSTEM = Path('/work/system')
STATE = Path('/world/state.json')
NATIVE_PREFIX = Path('/root/.cord-plg')

def encoded(value):
    return (json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False) + '\n').encode()

def files(root=SYSTEM):
    result = {}
    for path in sorted(root.rglob('*')):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError('business state contains an alias or special file')
        if path.is_file():
            result[str(path.relative_to(root))] = 'sha256:' + hashlib.sha256(path.read_bytes()).hexdigest()
    return result

def publish(value):
    temp = STATE.with_suffix('.publishing')
    with temp.open('wb') as stream:
        stream.write(encoded(value))
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temp, STATE)

def locked():
    stream = (ROOT / 'lock').open('a+b')
    fcntl.flock(stream, fcntl.LOCK_EX)
    return stream

def state():
    value = json.loads(STATE.read_bytes())
    if (set(value) != {'schema', 'status', 'files', 'failure_count'}
            or value['schema'] != 'cord-business-world/v1'
            or value['status'] not in ('ready', 'failed')
            or type(value['failure_count']) is not int or value['failure_count'] < 0
            or value['files'] != files()):
        raise ValueError('business state is busy, malformed or stale')
    return value

PUBLIC = 'cord-business-public-relations/v1'

def digest(raw):
    return 'sha256:' + hashlib.sha256(raw).hexdigest()

def public_relations(raw, world):
    """Describe returned data only; no answer, rubric, amounts or approval decision."""
    value = {'schema': PUBLIC, 'world_sha256': world, 'calls_sha256': digest(raw),
             'coverage': 'inconclusive', 'notices': []}
    if len(raw) > 8 * 1024 * 1024:
        return value
    try:
        records = [(index, json.loads(line)) for index, line in enumerate(raw.splitlines(), 1) if line.strip()]
    except (ValueError, UnicodeError):
        return value
    tax, totals, notes = {}, [], []
    ident = lambda x: isinstance(x, str) and re.fullmatch(r'[A-Za-z0-9_.:-]{1,128}', x)
    kinds = {'california_withholding_clearance', 'federal_nonforeign_affidavit',
             'buyer_solvency_diligence', 'seller_note_collateral', 'payment_covenant'}
    def incomplete(x):
        if isinstance(x, dict):
            return bool(x.get('_truncated') or x.get('next_page_token')) or any(incomplete(v) for v in x.values())
        return isinstance(x, list) and any(incomplete(v) for v in x)
    for index, row in records:
        if (not isinstance(row, dict) or row.get('status') != 'pass' or row.get('world_before') != world
                or row.get('world_after') != world):
            continue
        result, tool = row.get('result'), row.get('tool', '')
        if not isinstance(tool, str) or not isinstance(result, dict) or incomplete(result):
            continue
        if tool.endswith('.get_transfer_tax_requirements'):
            txn = result.get('transaction_id')
            if ident(txn) and isinstance(result.get('items'), list):
                tax[txn] = index
        elif tool.endswith('.recompute_documentary_transfer_tax'):
            ids = result.get('included_transaction_ids')
            if isinstance(ids, list) and 1 < len(ids) <= 32 and all(ident(x) for x in ids):
                if len(set(ids)) > 1:
                    totals.append((index, sorted(set(ids))))
        elif tool.endswith('.get_withholding_and_closing_status'):
            requirements, activities = result.get('requirements'), result.get('latest_activities')
            if (not ident(result.get('transaction_id')) or not isinstance(requirements, list)
                    or not isinstance(activities, list) or not all(isinstance(x, dict) for x in requirements + activities)
                    or not all(isinstance(x.get('requirement_type'), str) and x['requirement_type'] in kinds for x in requirements)):
                continue
            returned = {x['requirement_type'] for x in requirements}
            for kind in sorted({x.get('activity_type') for x in activities
                                if isinstance(x.get('activity_type'), str) and x['activity_type'] in kinds and x.get('activity_status') == 'completed'} - returned):
                notes.append({'kind': 'returned_activity_without_same_named_requirement',
                              'calls': [index], 'transaction_id': result['transaction_id'], 'requirement_type': kind})
    for index, ids in totals:
        for txn in ids:
            if txn in tax:
                notes.append({'kind': 'scope_difference', 'calls': [tax[txn], index],
                              'transaction_id': txn, 'included_transaction_ids': ids})
    if len(notes) <= 16 and len(encoded(notes)) <= 1800:
        value['notices'] = notes
    return value

def snapshot(label):
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,99}', label):
        raise ValueError('invalid snapshot label')
    with locked():
        value = state()
        if any(name.endswith(('-wal', '-shm', '-journal')) for name in value['files']):
            raise ValueError('SQLite auxiliary state remains; snapshot refused')
        target = ROOT / 'snapshots' / label
        target.mkdir(parents=True, exist_ok=False)
        shutil.copytree(SYSTEM, target / 'system')
        (target / 'state.json').write_bytes(encoded(value))
        if (ROOT / 'public-feedback.json').exists():
            if json.loads((ROOT / 'public-feedback.json').read_bytes()) != {'schema': PUBLIC}:
                raise ValueError('unknown public feedback contract')
            raw = (ROOT / 'calls.jsonl').read_bytes()
            (target / 'public-calls.jsonl').write_bytes(raw)
            (target / 'public-feedback.json').write_bytes(encoded(public_relations(raw, digest(encoded(value)))))
        if files(target / 'system') != value['files'] or state() != value:
            raise ValueError('snapshot state changed')
        return {'result': 'pass', 'snapshot': str(target), 'state': value,
                'state_sha256': 'sha256:' + hashlib.sha256(encoded(value)).hexdigest()}

ACTION_SCHEMA = 'cord-benchmark-eligibility/v1'

def check_action(fn, args, kwargs, system, contract):
    """Check one public commit precondition without writes, under the world lock."""
    module = 'hcss_heavybid_benchmarks'
    if contract is None or fn.__module__ not in (module, 'env_tools_' + module) or fn.__name__ != 'set_sample_basket_eligibility':
        return False
    if (not isinstance(contract, dict) or set(contract) != {'schema', 'source_document_row_key'}
            or contract['schema'] != ACTION_SCHEMA or not isinstance(contract['source_document_row_key'], str)
            or not contract['source_document_row_key'].strip()):
        raise ValueError('invalid public action precondition')
    try:
        bound = inspect.signature(fn).bind(*args, **kwargs)
        bound.apply_defaults()
        values = bound.arguments
        dry_run = values['dry_run']
    except (TypeError, KeyError) as exc:
        raise ValueError('invalid benchmark action arguments') from exc
    if dry_run is True:
        return False
    if dry_run is not False:
        raise ValueError('dry_run must be boolean')
    ids, flag, reason = (values.get(name) for name in ('benchmark_item_ids', 'sample_basket_flag', 'reason'))
    expected = values.get('expected_source_versions')
    if (not isinstance(ids, list) or not ids or any(not isinstance(x, str) or not x.strip() for x in ids)
            or len(set(ids)) != len(ids) or type(flag) is not bool
            or not isinstance(reason, str) or not reason.strip()):
        raise ValueError('invalid benchmark identifiers, eligibility or reason')
    if expected is None:
        expected = {}
    if (not isinstance(expected, dict) or set(expected) - set(ids)
            or any(type(v) is not int or v < 1 for v in expected.values())):
        raise ValueError('invalid expected source versions')
    path = Path(system) / module / 'state.db'
    if path.is_symlink() or not path.is_file():
        raise ValueError('public benchmark database is unavailable')
    try:
        with closing(sqlite3.connect(path.absolute().as_uri() + '?mode=ro', uri=True)) as connection:
            connection.row_factory = sqlite3.Row
            rows = {row['benchmark_item_id']: row for row in connection.execute(
                'SELECT benchmark_item_id,source_document_row_key,source_version,active_flag,sample_basket_flag '
                'FROM benchmark_bid_items WHERE benchmark_item_id IN (' + ','.join('?' for _ in ids) + ')', ids)}
            highest = connection.execute(
                'SELECT MAX(source_version) FROM benchmark_bid_items WHERE source_document_row_key=? AND active_flag=1',
                (contract['source_document_row_key'],)).fetchone()[0]
    except sqlite3.Error as exc:
        raise ValueError('public benchmark state cannot be read') from exc
    for item in ids:
        row = rows.get(item)
        if row is None:
            raise ValueError('benchmark item not found')
        if item in expected and expected[item] != row['source_version']:
            raise ValueError('source version conflict')
        if row['sample_basket_flag'] == int(flag):
            continue
        if row['source_document_row_key'] != contract['source_document_row_key'] or row['active_flag'] != 1:
            raise ValueError('change is outside the declared active source row')
        if flag != (row['source_version'] == highest):
            raise ValueError('highest active source version must control eligibility')
    return True

def native_context(request, resources, record=None):
    request = dict(request)
    fd = os.open(NATIVE_PREFIX / 'workspace-checkpoints/.selection-scope-v1.lock',
                 os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    resources.callback(os.close, fd)
    request['selection_lock_fd'] = fd
    raw = subprocess.run([str(NATIVE_PREFIX / 'bin/cord-plg-native'), '--prefix', str(NATIVE_PREFIX),
        '--mode', 'json', 'work-context'], input=json.dumps(request), text=True, capture_output=True,
        timeout=30, pass_fds=(fd,), env={**os.environ, 'CORD_PLG_WORK_ID': request['work_id']})
    value = {'rc': raw.returncode, 'stdout': raw.stdout, 'stderr': raw.stderr}
    if record is not None:
        record['native_context'] = value
    context = json.loads(raw.stdout) if raw.returncode == 0 else {}
    if (context.get('result') != 'pass' or context.get('work_id') != request['work_id']
            or context.get('read_only') is not True or context.get('native_effect') != 'not_run'
            or context.get('selection_lock_retained') is not True
            or context.get('conditions_sha256') != request['conditions_sha256']):
        raise ValueError('native task conditions refused; explicit controller rebinding required after a legitimate change')
    return value

def rebind(request):
    """Controller-only management call; never exported as a business MCP tool."""
    keys = {'workspace', 'work_id', 'workflow_spec', 'spec_sha256', 'conditions_sha256'}
    if (not isinstance(request, dict) or set(request) != {'previous', 'next'}
            or any(not isinstance(request[k], dict) or set(request[k]) != keys for k in request)
            or any(request['previous'][k] != request['next'][k] for k in keys - {'conditions_sha256'})
            or any(not isinstance(request[k]['conditions_sha256'], str)
                   or not re.fullmatch(r'sha256:[0-9a-f]{64}', request[k]['conditions_sha256']) for k in request)):
        raise ValueError('invalid condition change; task, workflow and action policy must stay fixed')
    with locked(), ExitStack() as resources:
        started = time.monotonic_ns()
        previous_world = state()
        target = ROOT / 'action-context.json'
        if target.is_symlink() or json.loads(target.read_bytes()) != request['previous']:
            raise ValueError('action binding conflict')
        raw = native_context(request['next'], resources)
        temp = ROOT / 'action-context.publishing'
        with temp.open('xb') as stream:
            stream.write(encoded(request['next'])); stream.flush(); os.fsync(stream.fileno())
        os.replace(temp, target)
        return {'result': 'pass', **request, 'native_context': raw,
                'world_unchanged': state() == previous_world,
                'started_ns': started, 'ended_ns': time.monotonic_ns()}

def guarded(original):
    def wrap(fn):
        action = json.loads((ROOT / 'action.json').read_bytes()) if (ROOT / 'action.json').exists() else None
        if action is not None:
            if fn.__name__ == 'set_sample_basket_eligibility':
                fn.__doc__ = ('Task write precondition: preserve the declared source row’s highest active version; '
                    'only its superseded eligibility may be disabled, and mistaken disabling may be repaired. '
                    'See action-precondition.json; other rows must stay unchanged; reads and dry-run remain available.\n' + (fn.__doc__ or ''))
        capped = original(fn)
        if inspect.iscoroutinefunction(capped):
            raise ValueError('this business adapter supports synchronous upstream tools only')
        def call(*args, **kwargs):
            with locked(), ExitStack() as resources:
                previous = state()
                record = {'tool': fn.__module__ + '.' + fn.__name__, 'args': args,
                          'kwargs': kwargs, 'started_ns': time.monotonic_ns()}
                current = None
                began = False
                try:
                    if check_action(fn, args, kwargs, SYSTEM, action):
                        request = json.loads((ROOT / 'action-context.json').read_bytes())
                        if not re.fullmatch(r'sha256:[0-9a-f]{64}', request.get('conditions_sha256', '')):
                            raise ValueError('registered native task conditions are missing')
                        native_context(request, resources, record)
                    publish({**previous, 'status': 'busy'})
                    began = True
                    result = capped(*args, **kwargs)
                    current = {**previous, 'status': 'ready', 'files': files()}
                    record.update(result=result, status='pass')
                except BaseException as exc:
                    if began:
                        current = {**previous, 'status': 'failed', 'files': files(),
                                   'failure_count': previous['failure_count'] + 1}
                    record.update(status='failed' if began else 'refused', error=type(exc).__name__ + ': ' + str(exc))
                    raise
                finally:
                    record['ended_ns'] = time.monotonic_ns()
                    if action is not None or (ROOT / 'public-feedback.json').exists():
                        record.update(dispatched=began, world_before=digest(encoded(previous)),
                                      world_after=digest(encoded(current if current is not None else previous)))
                    with (ROOT / 'calls.jsonl').open('a') as stream:
                        stream.write(json.dumps(record, ensure_ascii=False, default=str) + '\n')
                        stream.flush()
                        os.fsync(stream.fileno())
                    # Failed logging/hashing leaves the prior busy marker intact.
                    if current is not None:
                        publish(current)
                return result
        for name in ('__signature__', '__annotations__', '__name__', '__qualname__', '__doc__'):
            if hasattr(capped, name):
                setattr(call, name, getattr(capped, name))
        return call
    return wrap

def main():
    if sys.argv[1:] == ['--rebind']:
        print(json.dumps(rebind(json.loads(sys.stdin.read(16384))), sort_keys=True))
        return
    if len(sys.argv) == 3 and sys.argv[1] == '--snapshot':
        print(json.dumps(snapshot(sys.argv[2]), sort_keys=True))
        return
    spec = importlib.util.spec_from_file_location('upstream_mcp_http', '/installed-agent/mcp_http.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module._wrap_capped = guarded(module._wrap_capped)
    module.main()

if __name__ == '__main__':
    main()
