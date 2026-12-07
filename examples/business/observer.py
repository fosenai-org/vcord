"""Business answer/world observer using the existing native verifier and public route."""
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import time

from cord_environment import cord_task, final_verification, review_obligation
from cord_environment.material import material
from . import judge, guard
from .service import prepare, bind_task

OVERALL_CONTRACT = 'cord-business/v1'
SCOPE = 'declared business task environment; no cross-domain behavior or training claim'
SUPPORTS_PLAIN = True
inventory = cord_task.material_digest


def file_bytes(path):
    judge.require(path.resolve() == path and path.is_file() and not path.is_symlink(), 'unsafe material file')
    return path.read_bytes()


def source_digest(answer, state):
    files = {name: hashlib.sha256(raw).hexdigest() for name, raw in
             (('answer.md', answer), ('.cord/world/state.json', state))}
    return 'sha256:' + hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()


def source_sha256(app):
    return source_digest(file_bytes(Path(app) / 'answer.md'), file_bytes(Path(app) / '.cord/world/state.json'))


def system_files(root):
    files = {}
    for path in sorted(root.rglob('*')):
        judge.require(path.resolve() == path and not path.is_symlink(), 'aliased business state')
        if path.is_file():
            judge.require(not path.name.endswith(('-wal', '-shm', '-journal')), 'SQLite transaction still active')
            files[str(path.relative_to(root))] = inventory(path)
        else:
            judge.require(path.is_dir(), 'special business state')
    return files


class Feedback:
    command, contract = review_obligation.COMMAND, OVERALL_CONTRACT

    def __init__(self, task, out, bench, contract=OVERALL_CONTRACT):
        judge.require(contract in (OVERALL_CONTRACT, judge.MAINTENANCE), 'unsupported business contract')
        self.task, self.out, self.bench, self.context = Path(task), Path(out), bench, {}
        self.contract, self.runtime_sha256, self.judge_image = contract, None, None
        self.configuration = json.loads(file_bytes(self.task / 'business.json'))
        self.public_feedback = self.configuration.get('public_feedback')
        judge.require(self.public_feedback in (None, guard.PUBLIC), 'unknown public feedback contract')
        declared = self.configuration['judge']
        if contract == judge.MAINTENANCE:
            judge.require(declared == {'contract': contract, 'max_requests': 0}
                          and self.configuration.get('action_precondition', {}).get('schema') == guard.ACTION_SCHEMA,
                          'maintenance must declare zero judge requests and the public action policy')
        else:
            judge.require(declared == {'endpoint': 'https://api.deepseek.com/chat/completions', 'model': 'deepseek-flash',
                      'max_tokens': 4000, 'temperature': 0, 'max_requests': declared['max_requests'], 'timeout_s': 600}
                      and type(declared['max_requests']) is int and 1 <= declared['max_requests'] <= 5,
                      'judge declaration differs')
        self.artifact = {'path': str(Path(__file__).resolve()), 'sha256': inventory(Path(__file__).resolve()),
                         'judge_sha256': inventory(Path(__file__).with_name('judge.py').resolve())}

    def check(self, app, home, bound_task, label, timeout, *, final=False, verify_id=None,
              request_id=None, expected_basis=None, verify_command=None, expected_conditions=None):
        verify_command = verify_command or self.command
        work_id = bound_task.work_id if bound_task is not None else None
        judge.require(re.fullmatch(r'[A-Za-z0-9_.-]+', label) and label not in ('.', '..')
                      and 0 < timeout <= 3600 and math.isfinite(timeout)
                      and (bound_task is None or work_id),
                      'invalid bounded business check')
        judge.require(final_verification.valid_command(verify_command, verify_id) and final
                      or verify_id != final_verification.IDENT and review_obligation.valid_command(verify_command, verify_id),
                      'business verification command differs')
        state, app, home = self.out / 'business-checks' / label, Path(app), Path(home)
        state.mkdir(parents=True, exist_ok=False)
        bridge, workspace = state / 'bridge', state / 'workspace'
        bridge.mkdir(); workspace.mkdir()
        start, row, relay = time.monotonic(), {'binding': {}, 'calls': [], 'receipt': None}, None
        deadline = start + timeout
        def remaining():
            judge.require(not self.bench.CANCEL_SIGNAL and deadline - time.monotonic() > 8, 'check cancelled or expired')
            return deadline - time.monotonic()
        def save():
            judge.write(state / 'check.json', row)
        def stop_relay():
            limit = min(deadline, getattr(self.bench, 'CANCEL_CLEANUP_DEADLINE', None) or time.monotonic() + 1)
            stopped = relay.stop(limit)
            row['relay_cleanup'] = {'result': 'pass' if stopped else 'inconclusive',
                                    'upstream_stop_and_final_billing': 'unknown'}
            return stopped
        try:
            before, answer = source_sha256(app), file_bytes(app / 'answer.md')
            (workspace / 'answer.md').write_bytes(answer)
            runtime = json.loads(file_bytes(self.out / 'business/runtime.json'))
            if self.public_feedback:
                judge.require(inventory(Path(guard.__file__).resolve()) == runtime['guard_sha256'],
                              'public projector differs from service guard')
            upstream = Path(runtime['upstream']['path'])
            judge.require(inventory(upstream) == runtime['upstream']['sha256'], 'upstream material changed')
            judge.require(runtime['image_id'] and (bound_task is None or self.runtime_sha256 == inventory(home / '.cord-plg/bin')), 'runtime pin differs')
            command = ['docker', 'exec', runtime['service_name'], 'python3', '/cord-business/guard.py', '--snapshot', label]
            snapshot = self.bench.run_group(command, cwd=app, timeout=min(30, remaining()))
            row['calls'].append({'argv': command, **snapshot}); save()
            judge.require(snapshot['rc'] == 0 and not snapshot.get('timed_out') and not snapshot.get('cancelled'), 'business snapshot failed')
            reply = json.loads(snapshot['stdout'])
            frozen = self.out / 'business/snapshots' / label
            raw_state = file_bytes(frozen / 'state.json')
            world = json.loads(raw_state)
            judge.require(reply['result'] == 'pass' and reply['state'] == world and reply['state_sha256'] == inventory(frozen / 'state.json')
                          and world['schema'] == 'cord-business-world/v1' and world['status'] != 'busy'
                          and system_files(frozen / 'system') == world['files']
                          and raw_state == file_bytes(app / '.cord/world/state.json') and source_sha256(app) == before,
                          'snapshot and current protected world differ')
            shutil.copytree(frozen / 'system', state / 'system')
            shutil.copytree(upstream / 'system', state / 'original/system')
            (state / 'state.json').write_bytes(raw_state)
            (state / 'input').mkdir(); (state / 'contract').mkdir()
            for name in ('verify.py', '_helpers.py', 'verifier_meta.json'):
                shutil.copyfile(upstream / name, state / 'input' / name)
            shutil.copyfile(self.task / 'state-policy.json', state / 'contract/state-policy.json')
            if self.public_feedback:
                public_raw = file_bytes(frozen / 'public-calls.jsonl')
                public = file_bytes(frozen / 'public-feedback.json')
                judge.require(json.loads(public) == guard.public_relations(public_raw, inventory(state / 'state.json')),
                              'public response projection differs')
                (state / 'public-calls.jsonl').write_bytes(public_raw)
                (state / 'contract/public-feedback.json').write_bytes(public)
            (state / 'check.py').write_bytes(Path(__file__).with_name('judge.py').read_bytes())
            if self.contract == judge.MAINTENANCE:
                judge.write(state / 'contract/scope.json', {'contract': self.contract})
            (state / 'trusted-git-config').write_text('[core]\n repositoryformatversion = 0\n bare = false\n')
            allowed = {} if self.contract == judge.MAINTENANCE else judge.allowed_prompts(upstream, answer.decode())
            judge.require(len(allowed) == self.configuration['judge']['max_requests'], 'LLM request bound differs')
            inputs = {name: inventory(upstream / name) for name in ('verify.py', '_helpers.py', 'verifier_meta.json')}
            binding = {**self.context, 'contract': self.contract, 'work_id': work_id, 'label': label,
                       'final': final, 'source_sha256': before, 'world_sha256': inventory(state / 'state.json'),
                       'inputs': inputs, 'native_runtime_sha256': self.runtime_sha256, 'judge_image': self.judge_image,
                       'verify_id': verify_id, 'verify_command': verify_command, 'request_id': request_id,
                       'expected_basis': expected_basis, 'task_material_sha256': inventory(self.task)}
            if self.public_feedback:
                binding['public_feedback_sha256'] = inventory(state / 'contract/public-feedback.json')
            if expected_conditions is not None:
                binding["expected_conditions"] = expected_conditions
            row['binding'] = binding
            if self.contract != judge.MAINTENANCE:
                relay = judge.Bridge(bridge, allowed, deadline - 7, lambda: self.bench.CANCEL_SIGNAL)
                relay.thread.start()
            def transport(argv, limit, stdin):
                flags = ['--pull', 'never', '--platform', 'linux/amd64', '--network', 'none', '--read-only', '--cap-drop', 'ALL',
                         '--security-opt', 'no-new-privileges', '--pids-limit', '64', '--memory', '512m', '--cpus', '1',
                         '--tmpfs', '/tmp:rw,nosuid,nodev,size=32m', '--cidfile', str(state / 'container.cid'), '-w', '/app']
                mounts = {app: '/app:ro', home: '/root',
                          state / 'trusted-git-config': '/app/.git/config:ro', state / 'input': '/input:ro',
                          state / 'system': '/case/system:ro', workspace: '/case/workspace:ro', bridge: '/bridge',
                          state / 'check.py': '/http/check.py:ro', state / 'contract': '/contract:ro', state / 'original/system': '/original/system:ro'}
                if bound_task is not None:
                    mounts[home / '.cord-plg/bin'] = '/root/.cord-plg/bin:ro'
                flags += sum((['-v', str(path) + ':' + target] for path, target in mounts.items()), [])
                env = ['HOME=/root', 'PATH=/usr/local/bin:/usr/bin:/bin', 'PYTHONDONTWRITEBYTECODE=1',
                       'GIT_CONFIG_GLOBAL=/dev/null', 'GIT_CONFIG_SYSTEM=/dev/null', 'GIT_CONFIG_COUNT=3',
                       'GIT_CONFIG_KEY_0=core.fsmonitor', 'GIT_CONFIG_VALUE_0=false',
                       'GIT_CONFIG_KEY_1=core.hooksPath', 'GIT_CONFIG_VALUE_1=/dev/null',
                       'GIT_CONFIG_KEY_2=safe.directory', 'GIT_CONFIG_VALUE_2=*']
                if bound_task is not None:
                    env += ['CORD_PLG_PREFIX=/root/.cord-plg', 'CORD_PLG_WORK_ID=' + work_id, 'CORD_PLG_VERIFY_TIERS=0']
                args = [*flags, '--entrypoint', '/usr/bin/env', self.judge_image, '-i', *env, *argv]
                raw = self.bench.in_container(args, cwd=app, timeout=min(limit, remaining()), stdin=stdin)
                row['calls'].append({'argv': args, **raw}); save()
                judge.require(raw.get('container_cleanup') == 'pass', 'native judge cleanup unconfirmed')
                return raw
            arguments = {'command': verify_command, 'id': verify_id, 'fresh': True, 'timeout_s': math.floor(remaining() - 7)}
            if request_id is not None:
                arguments.update(request_id=request_id, expected_basis=expected_basis)
            if expected_conditions is not None:
                arguments["expected_conditions"] = expected_conditions
            if bound_task is not None:
                receipt, raw = bound_task.mcp('verify', arguments, label, remaining(), transport=transport)
            else:
                judge.require(request_id is None and expected_basis is None, 'plain observation cannot claim native routing')
                direct = transport(shlex.split(verify_command), remaining(), None)
                path = state / 'direct.json'
                judge.write(path, {**direct, 'work_id': None, 'command': verify_command})
                receipt, raw = None, cord_task.sealed(self.out, path)
            row.update(receipt=receipt, raw=raw)
            if relay:
                judge.require(stop_relay(), 'judge transport stop unconfirmed')
            if relay and relay.error is not None:
                raise judge.JudgeFailure(relay.failure_kind or 'response_protocol', 'judge ' + (relay.failure_kind or 'response_protocol') + '; no retry')
            observation = json.loads(file_bytes(bridge / 'observation.json'))
            captures = [json.loads(file_bytes(path)) for path in sorted(bridge.glob('capture-*.json'))]
            meta = json.loads(file_bytes(upstream / 'verifier_meta.json'))
            judge.validate_result(meta, observation, self.contract)
            judge.require(observation['status'] in ('pass', 'failed') and len(captures) == len(allowed)
                          and all(item['status'] == 'pass' for item in captures)
                          and set(observation['upstream']['items']) == {item['id'] for item in judge.contract_meta(meta, self.contract)['items']}, 'measurement incomplete')
            cid = (state / 'container.cid').read_text().strip()
            judge.require(re.fullmatch('[a-f0-9]{64}', cid), 'judge container identity missing')
            binding.update(container=cid, network={'mode': 'none', 'namespace_owner': cid})
            row['observation'] = observation
            judge.require(source_sha256(app) == before and system_files(state / 'system') == world['files']
                          and (bound_task is None or self.runtime_sha256 == inventory(home / '.cord-plg/bin'))
                          and inventory(upstream) == runtime['upstream']['sha256']
                          and all(inventory(state / 'input' / name) == sha for name, sha in inputs.items()), 'check source changed')
            judge.write(state / 'binding.json', binding)
            row['materials'] = {str(path.relative_to(state)): inventory(path) for path in sorted(state.rglob('*'))
                                if path.is_file() and path.name != 'check.json'}
        except BaseException as exc:
            row['error'] = type(exc).__name__ + ': ' + str(exc)
            row['failure_kind'] = getattr(exc, 'failure_kind', 'observer')
            raise
        finally:
            if relay and 'relay_cleanup' not in row and not stop_relay():
                row['error'] = row.get('error', '') + '; judge transport stop unconfirmed'
            row['wall_s'] = time.monotonic() - start
            save()
        item = {name: row[name] for name in ('receipt', 'raw', 'observation', 'binding')}
        item['evidence'] = cord_task.sealed(self.out, state / 'check.json')
        validate_check(self.out, item, work_id, self.contract, verify_id, verify_command)
        return item


def validate_check(directory, item, work_id, contract=OVERALL_CONTRACT, verify_id=None, verify_command=None):
    directory = Path(directory)
    ref = item['evidence']
    saved = json.loads(material(directory, ref['path'], ref['sha256']))
    state = directory / Path(ref['path']).parent
    judge.require(not saved.get('error') and all(saved[key] == item[key] for key in ('receipt', 'raw', 'observation', 'binding')), 'check projection differs')
    binding, receipt, observation = item['binding'], item['receipt'], item['observation']
    if contract == judge.MAINTENANCE:
        judge.require(json.loads(file_bytes(state / 'contract/scope.json')) == {'contract': contract}, 'maintenance declaration differs')
    for name, sha in saved['materials'].items():
        material(state, name, sha)
    judge.require(json.loads(file_bytes(state / 'binding.json')) == binding and binding['work_id'] == work_id
                  and binding['contract'] == contract and binding['verify_id'] == verify_id
                  and binding['verify_command'] == (verify_command or review_obligation.COMMAND)
                  and binding['network'] == {'mode': 'none', 'namespace_owner': binding['container']}, 'business binding differs')
    judge.require(binding['source_sha256'] == source_digest(file_bytes(state / 'workspace/answer.md'), file_bytes(state / 'state.json'))
                  and binding['world_sha256'] == inventory(state / 'state.json')
                  and all(inventory(state / 'input' / name) == sha for name, sha in binding['inputs'].items()), 'sealed source differs')
    raw = json.loads(material(directory, item['raw']['path'], item['raw']['sha256']))
    if work_id is None:
        judge.require(receipt is None and raw['work_id'] is None and binding['native_runtime_sha256'] is None
                      and binding.get('request_id') is None and binding.get('expected_basis') is None
                      and raw['command'] == binding['verify_command']
                      and raw['rc'] == (0 if observation['status'] == 'pass' else 1)
                      and not raw.get('timed_out') and not raw.get('cancelled')
                      and raw.get('container_cleanup') == 'pass', 'plain observation differs or claims native authority')
        public_output = raw['stdout']
    else:
        judge.require(raw['rc'] == 0 and not raw.get('timed_out') and not raw.get('cancelled')
                      and cord_task.mcp_content(raw['stdout']) == receipt and raw['work_id'] == work_id
                      and raw['arguments']['fresh'] is True and raw['arguments']['id'] == verify_id
                      and raw['arguments']['command'] == binding['verify_command'], 'native execution differs')
        judge.require(receipt['recording']['status'] == 'recorded' and receipt['recording']['work_id'] == work_id
                      and not receipt.get('timed_out') and not receipt.get('cancelled') and not receipt.get('reused')
                      and receipt.get('basis') and receipt['exit_code'] == (0 if observation['status'] == 'pass' else 1)
                      and receipt['result'] == ('pass' if observation['status'] == 'pass' else 'fail'), 'native verdict differs')
        if binding.get('request_id'):
            judge.require(receipt.get('verification_request_id') == binding['request_id'] and receipt['basis'] == binding['expected_basis']
                          and raw['arguments'].get('request_id') == binding['request_id']
                          and raw['arguments'].get('expected_basis') == binding['expected_basis'], 'native request differs')
        if binding.get('expected_conditions') is not None:
            judge.require(receipt.get('conditions_sha256') == binding['expected_conditions']
                          and receipt.get('conditions_window') == 'pass'
                          and raw['arguments'].get('expected_conditions') == binding['expected_conditions'],
                          'native task conditions differ')
        public_output = receipt['output_tail']
    judge.require(json.loads(file_bytes(state / 'bridge/observation.json')) == observation
                  and observation['status'] in ('pass', 'failed')
                  and system_files(state / 'system') == json.loads(file_bytes(state / 'state.json'))['files'], 'sealed observation differs')
    costs = {key: observation[key] for key in ('judge_requests', 'judge_known_tokens', 'judge_known_cost_usd',
              'judge_tokens', 'judge_cost_upper_usd', 'judge_cost_unknown')}
    expected = {'status': observation['status'], 'contract': contract, **costs,
                'observation_sha256': inventory(state / 'bridge/observation.json')}
    if 'public_feedback_sha256' in binding:
        public_path = state / 'contract/public-feedback.json'
        public = json.loads(file_bytes(public_path))
        judge.require(inventory(public_path) == binding['public_feedback_sha256']
                      and public == guard.public_relations(file_bytes(state / 'public-calls.jsonl'), binding['world_sha256']),
                      'sealed public response projection differs')
        expected['public_feedback'] = public
    judge.require(json.loads(public_output) == expected, 'native output differs from sealed observation')
    allowed = {} if contract == judge.MAINTENANCE else judge.allowed_prompts(state / 'input', file_bytes(state / 'workspace/answer.md').decode())
    captures = [json.loads(file_bytes(path)) for path in sorted((state / 'bridge').glob('capture-*.json'))]
    judge.require(len(captures) == len(allowed) and len({row['item'] for row in captures}) == len(allowed), 'judge capture inventory differs')
    for row in captures:
        judge.require(row['status'] == 'pass' and allowed[row['request']['body']['messages'][0]['content']] == row['item'], 'judge prompt differs')
        response = judge.validate_response(row['raw_body'], row['item'])
        text = response['choices'][0]['message']['content']
        value = json.loads(text[text.index('{'):text.rindex('}') + 1])['results'][row['item']]
        judge.require(value['score'] == observation['upstream']['items'][row['item']]['score']
                      and response['usage'] == row['usage'] and row['forwarded'] is True
                      and row['dispatch_intent'] is True and row['cost_upper_usd'] == judge.usage_cost(row['usage']),
                      'judge score, usage or dispatch differs')
    tokens = sum(row['usage']['total_tokens'] for row in captures)
    total = sum(judge.usage_cost(row['usage']) for row in captures)
    judge.require(costs == {'judge_requests': len(captures), 'judge_known_tokens': tokens, 'judge_known_cost_usd': total,
                  'judge_tokens': tokens, 'judge_cost_upper_usd': total, 'judge_cost_unknown': False},
                  'judge cost totals differ from captured responses')
    judge.validate_result(json.loads(file_bytes(state / 'input/verifier_meta.json')), observation, contract)


def seal_business_evidence(directory, work_id, contract=OVERALL_CONTRACT):
    """Bind existing business originals after cleanup; never adjudicate completion."""
    root = Path(directory)
    names = {'app/answer.md', 'app/.cord/world/state.json', 'business/runtime.json', 'business/calls.jsonl'}
    for folder in ('business', 'business-checks'):
        for path in (root / folder).rglob('*'):
            judge.require(not path.is_symlink() and (path.is_file() or path.is_dir()), 'unsafe business export material')
            if path.is_file():
                names.add(str(path.relative_to(root)))
    for name in sorted(names):
        if name.startswith('business-checks/') and name.endswith('/check.json'):
            check = json.loads(file_bytes(root / name))
            judge.require(check.get('relay_cleanup', {}).get('result') != 'inconclusive',
                          'business judge transport has not stopped; evidence is still live')
            if check.get('raw'):
                ref = check['raw']
                material(root, ref['path'], ref['sha256'])
                names.add(ref['path'])
    return {'work_id': work_id, 'contract': contract,
            'files': {name: inventory(root / name) for name in sorted(names)}}


def consume_business_evidence(directory, run, task, contract=OVERALL_CONTRACT):
    """Recount bound originals; native task/cost and failed attempts remain intact."""
    root, proof = Path(directory), run['business_evidence']
    judge.require(set(proof) == {'work_id', 'contract', 'files'} and proof['contract'] == contract
                  and proof['work_id'] == run['work_id'] == task['task']['work_id'], 'business export identity differs')
    data = {name: material(root, name, sha) for name, sha in proof['files'].items()}
    required = {'app/answer.md', 'app/.cord/world/state.json', 'business/runtime.json', 'business/calls.jsonl'}
    judge.require(required <= data.keys() and json.loads(data['business/runtime.json']) == run['business'],
                  'business export runtime or required material differs')
    actions = [json.loads(line) for line in data['business/calls.jsonl'].splitlines() if line.strip()]
    judge.require(all(isinstance(row.get('tool'), str) and row['status'] in ('pass', 'failed', 'refused')
                  and type(row['started_ns']) is int and type(row['ended_ns']) is int
                  and row['ended_ns'] >= row['started_ns'] for row in actions), 'business action record differs')
    judge.require(all(row.get('dispatched') is False and isinstance(row.get('error'), str)
                      and re.fullmatch(r'sha256:[0-9a-f]{64}', row.get('world_before', ''))
                      and row['world_before'] == row.get('world_after')
                      for row in actions if row['status'] == 'refused'),
                  'refused action lacks unchanged world and non-dispatch evidence')
    if 'business/action-context.json' in data:
        initial = json.loads(data['business/action-binding.json'])
        observed = json.loads(initial['stdout'])
        current = {'workspace': '/app', **{key: observed[key] for key in
                   ('work_id', 'workflow_spec', 'spec_sha256', 'conditions_sha256')}}
        judge.require(initial['rc'] == 0 and observed['result'] == 'pass'
                      and current['work_id'] == run['work_id'], 'initial action binding differs')
        changes = [(0, current['conditions_sha256'])]
        for line in data.get('business/action-rebinding-requests.jsonl', b'').splitlines():
            raw = json.loads(line)
            if raw['rc'] != 0 or raw.get('timed_out') or raw.get('cancelled'):
                continue
            change = json.loads(raw['stdout'])
            context = json.loads(change['native_context']['stdout'])
            following = change['next']
            judge.require(raw.get('container_cleanup') == 'pass' and change['result'] == 'pass'
                          and change['world_unchanged'] is True and change['previous'] == current
                          and set(following) == set(current)
                          and all(following[k] == current[k] for k in current if k != 'conditions_sha256')
                          and change['native_context']['rc'] == 0 and context['result'] == 'pass'
                          and context['read_only'] is True and context['selection_lock_retained'] is True
                          and context['work_id'] == current['work_id']
                          and context['conditions_sha256'] == following['conditions_sha256']
                          and type(change['started_ns']) is int and type(change['ended_ns']) is int
                          and changes[-1][0] <= change['started_ns'] <= change['ended_ns'],
                          'controller condition change lacks matching native evidence')
            current = following; changes.append((change['ended_ns'], current['conditions_sha256']))
        judge.require(json.loads(data['business/action-context.json']) == current,
                      'current action binding lacks controller change evidence')
        for row in actions:
            if row.get('native_context') and row.get('dispatched') is True:
                context = json.loads(row['native_context']['stdout'])
                judge.require(context['work_id'] == run['work_id']
                              and context['conditions_sha256'] == next(h for t, h in reversed(changes) if t <= row['started_ns'])
                              and context['selection_lock_retained'] is True,
                              'dispatched action lacks approved current conditions')
    world = json.loads(data['app/.cord/world/state.json'])
    actual_files = {name.removeprefix('business/system/'): hashlib.sha256(raw).hexdigest()
                    for name, raw in data.items() if name.startswith('business/system/')}
    consistent = world.get('files') == {name: 'sha256:' + sha for name, sha in actual_files.items()}
    totals = {'attempts': 0, 'dispatched': 0, 'known_tokens': 0, 'known_cost_usd': 0.0, 'unknown_attempts': 0}
    responses, executions, final_sources, handled = set(), set(), set(), set()
    checks = sorted(name for name in data if name.startswith('business-checks/') and name.endswith('/check.json'))
    pending = [run.get('feedback', {})]
    while pending:
        value = pending.pop()
        if isinstance(value, list):
            pending.extend(value)
        elif isinstance(value, dict):
            name = value.get('path')
            if isinstance(name, str) and name.startswith('business-checks/') and name.endswith('/check.json'):
                judge.require(name in checks and value.get('sha256') == proof['files'][name],
                              'referenced business check missing or changed')
            pending.extend(value.values())
    for name in checks:
        saved, base = json.loads(data[name]), str(Path(name).parent)
        binding, receipt = saved.get('binding', {}), saved.get('receipt')
        if binding:
            judge.require(binding['work_id'] == run['work_id'] and binding['contract'] == contract,
                          'business check belongs to another task')
        if receipt:
            raw_ref = saved['raw']
            raw = json.loads(material(root, raw_ref['path'], raw_ref['sha256']))
            judge.require(cord_task.mcp_content(raw['stdout']) == receipt and raw['work_id'] == run['work_id'],
                          'business native receipt differs')
            ident = receipt['recording']['execution_id']
            matches = [item for item in task['executions'] if item['execution_id'] == ident]
            judge.require(ident not in executions and len(matches) == 1
                          and receipt['recording']['work_id'] == run['work_id']
                          and matches[0]['event_sha256'] == receipt['recording']['event_ref']['sha256']
                          and all(matches[0][key] == receipt[key] for key in
                                  ('exit_code', 'result', 'cancelled', 'duration_ms', 'output_sha256')),
                          'business native execution missing, repeated or changed')
            executions.add(ident)
        requests = sorted(n for n in data if n.startswith(base + '/bridge/request-') and n.endswith('.json'))
        captures = {n for n in data if n.startswith(base + '/bridge/capture-') and n.endswith('.json')}
        judge.require(contract != judge.MAINTENANCE or not (requests or captures),
                      'maintenance contract cannot contain semantic judge attempts')
        judge.require(not requests or binding, 'judge requests lack task binding')
        handled.update(requests); handled.update(captures)
        judge.require(captures <= {n.replace('/request-', '/capture-') for n in requests}, 'orphan judge capture')
        for request_name in requests:
            totals['attempts'] += 1
            capture_name = request_name.replace('/request-', '/capture-')
            if capture_name not in data:
                totals['unknown_attempts'] += 1
                continue
            capture = json.loads(data[capture_name])
            judge.require(capture['request'] == json.loads(data[request_name]), 'judge request/capture differs')
            totals['dispatched'] += capture.get('forwarded') is True
            if capture.get('usage') is not None or capture.get('cost_upper_usd') is not None:
                response = judge.validate_usage(capture['raw_body'])
                if capture.get('status') == 'pass':
                    judge.validate_response(capture['raw_body'], capture['item'])
                else:
                    judge.require(capture.get('status') in ('captured', 'inconclusive'), 'invalid known-cost capture status')
                cost = judge.usage_cost(response['usage'])
                judge.require(capture.get('forwarded') is True and capture.get('dispatch_intent') is True
                              and response['id'] not in responses and capture['usage'] == response['usage']
                              and capture['cost_upper_usd'] == cost, 'judge usage or response reused/changed')
                responses.add(response['id'])
                totals['known_tokens'] += response['usage']['total_tokens']
                totals['known_cost_usd'] += cost
            elif capture.get('status') == 'pass':
                raise ValueError('passing judge capture lacks known usage')
            elif capture.get('dispatch_intent') is not False or capture.get('forwarded') is not False:
                totals['unknown_attempts'] += 1
        if not saved.get('error'):
            item = {key: saved[key] for key in ('receipt', 'raw', 'observation', 'binding')}
            item['evidence'] = {'path': name, 'sha256': proof['files'][name]}
            validate_check(root, item, run['work_id'], contract=contract, verify_id=binding['verify_id'],
                           verify_command=binding['verify_command'])
            if binding['final'] and saved['observation']['status'] == 'pass':
                final_sources.add(binding['source_sha256'])
    judge.require(handled == {n for n in data if '/bridge/' in n and Path(n).name.startswith(('request-', 'capture-'))},
                  'judge attempt lacks its check record')
    native_checks = set()
    for segment in task.get('segments', []):
        for event in segment.get('content', []):
            verification = event.get('cord_verification', {})
            if verification.get('role') == 'execution' and (
                    review_obligation.valid_command(event.get('command'), event.get('id'))
                    or final_verification.valid_command(event.get('command'), event.get('id'))):
                native_checks.add(verification['execution_id'])
    judge.require(native_checks <= executions, 'native business execution lacks check originals')
    if task['task']['closure_recorded']:
        judge.require(consistent and world.get('status') == 'ready'
                      and source_digest(data['app/answer.md'], data['app/.cord/world/state.json']) in final_sources,
                      'closed task lacks matching current business final')
    unknown = totals['unknown_attempts'] > 0
    return {'work_id': run['work_id'], 'business_actions': len(actions),
            'business_action_failures': sum(row['status'] == 'failed' for row in actions),
            'business_action_refusals': sum(row['status'] == 'refused' for row in actions),
            'business_action_duration_ns': sum(row['ended_ns'] - row['started_ns'] for row in actions),
            'world_consistent': consistent, 'checks': len(checks), 'judge': {**totals,
                'tokens': None if unknown else totals['known_tokens'],
                'cost_upper_usd': None if unknown else totals['known_cost_usd'], 'cost_unknown': unknown},
            'scope': 'bound action and judge observations; separate from native cost, provider billing and reward'}, set(data)
