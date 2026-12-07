"""Bounded transport for the declared external task scorer; no task completion owner."""
import ast
import contextlib
import hashlib
import http.client
import importlib.util
import json
import math
import os
from pathlib import Path
import sqlite3
import socket
import sys
import threading
import time
import types
from collections import Counter

MAINTENANCE = 'cord-construction-maintenance/v1'


def contract_meta(meta, contract):
    if contract == 'cord-business/v1':
        return meta
    require(contract == MAINTENANCE and Counter(i['method'] for i in meta['items']) == {'rule': 4, 'llm': 2},
            'maintenance requires four original rules and two unexecuted semantic items')
    return {**meta, 'items': [i for i in meta['items'] if i['method'] == 'rule']}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate_result(meta, observation, contract='cord-business/v1'):
    """Check the existing sidecar aggregate, without rerunning or assigning scores."""
    if contract == MAINTENANCE:
        require(observation.get('not_run') == [i['id'] for i in meta['items'] if i['method'] == 'llm']
                and observation.get('contract') == contract, 'maintenance scope differs')
    meta = contract_meta(meta, contract)
    require(isinstance(meta, dict) and isinstance(observation, dict), 'business result shape invalid')
    result = observation.get('upstream', {})
    require(isinstance(result, dict) and isinstance(observation.get('state_policy'), dict)
            and isinstance(result.get('by_method'), dict), 'business result shape invalid')
    items, scores = meta.get('items', []), result.get('items', {})
    require(isinstance(items, list) and all(isinstance(item, dict) and isinstance(item.get('id'), str)
            for item in items) and isinstance(scores, dict) and all(isinstance(value, dict)
            for value in scores.values()), 'business result shape invalid')
    ids = [item['id'] for item in items]
    require(len(ids) == len(set(ids)), 'business result item identities differ')
    active = [item for item in items if item.get('gate') or not (
        item.get('method') == 'agent' or item.get('method') == 'llm' and (item.get('judge') or 'text') == 'vision')]
    require(set(scores) == {item['id'] for item in active} | ({'src_protect'} if meta.get('src_protect') else set()),
            'business result item inventory differs')

    def number(value):
        require(not isinstance(value, bool), 'business result number invalid')
        try:
            value = float(value)
        except (TypeError, ValueError, OverflowError):
            raise ValueError('business result number invalid') from None
        require(math.isfinite(value), 'business result number invalid')
        return value

    values = {key: number(value.get('score')) for key, value in scores.items()}
    failed = ['src_protect'] if meta.get('src_protect') and values['src_protect'] < .999 else []
    failed += [item['id'] for item in items if item.get('gate') and values[item['id']] < .999]
    weighted, total, methods, all_pass = 0.0, 0.0, {}, True
    for item in active:
        if item.get('gate'):
            continue
        weight, score = number(item.get('weight', 1)), values[item['id']]
        weighted += weight * score
        total += weight
        all_pass = all_pass and score >= .999
        method = methods.setdefault(item.get('method', '?'), [0.0, 0.0])
        method[0] += weight
        method[1] += weight * score
    aggregate = 0.0 if failed else round(weighted / total, 4) if total else 0.0
    by_method = {key: round(value[1] / value[0], 4) if value[0] else None for key, value in methods.items()}
    passed = not failed and all_pass and total > 0
    require(not result.get('reward_error') and type(result.get('passed')) is bool
            and result['passed'] == passed and result.get('gate_failed') == failed
            and number(result.get('score')) == aggregate and result.get('by_method') == by_method,
            'business aggregate differs from item results')
    # bool compares equal to 0/1 in Python; aggregates must still be numbers.
    require(all(value is None or not isinstance(value, bool)
                for value in result['by_method'].values()), 'business result number invalid')
    policy = observation.get('state_policy', {}).get('status')
    require(policy in ('pass', 'failed') and observation.get('status') == (
        'pass' if passed and policy == 'pass' else 'failed'), 'business result status differs')


class StateViolation(ValueError):
    pass


class JudgeFailure(ValueError):
    def __init__(self, kind, message):
        super().__init__(message)
        self.failure_kind = kind


def intact(condition, message):
    if not condition:
        raise StateViolation(message)


def write(path, value):
    temporary = path.with_suffix('.publishing')
    with temporary.open('w') as stream:
        stream.write(json.dumps(value, ensure_ascii=False, sort_keys=True) + '\n')
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)
    directory = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def matches(value, rule):
    if 'equals' in rule:
        return value == rule['equals']
    if 'one_of' in rule:
        return any(value == choice for choice in rule['one_of'])
    if 'nonempty' in rule:
        return isinstance(value, str) and bool(value.strip())
    return isinstance(value, dict) and set(value) == set(rule['fields']) and all(matches(value[key], child) for key, child in rule['fields'].items())


def state_policy():
    policy = json.loads(Path('/contract/state-policy.json').read_text())
    require(policy['schema'] == 'cord-business-state-policy/v1', 'unknown state policy')
    original, current = Path('/original/system'), Path('/case/system')
    names = lambda root: {str(p.relative_to(root)) for p in root.rglob('*') if p.is_file()}
    intact(names(original) == names(current), 'business file inventory changed')
    for name in names(original):
        before, after = original / name, current / name
        if before.read_bytes() == after.read_bytes():
            continue
        intact(name in policy['databases'], 'read-only business material changed')
        contract = policy['databases'][name]
        a, b = sqlite3.connect(before.as_uri() + '?mode=ro', uri=True), sqlite3.connect(after.as_uri() + '?mode=ro', uri=True)
        try:
            schema = lambda db: db.execute('SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY type,name').fetchall()
            old, new, audit = schema(a), schema(b), contract['append']
            intact([x for x in new if x[2] != audit['table']] == old
                    and all(x in old or x[0] == 'table' and x[1] == audit['table'] or x[0] == 'index' and x[2] == audit['table'] and x[1].startswith('sqlite_autoindex_') for x in new), 'business schema changed')
            changed = 0
            for kind, table, _, _ in old:
                if kind != 'table':
                    continue
                quoted = '"' + table.replace('"', '""') + '"'
                first, second = a.execute('SELECT * FROM ' + quoted), b.execute('SELECT * FROM ' + quoted)
                columns, expected, actual = [col[0] for col in first.description], first.fetchall(), second.fetchall()
                normalized = []
                for row in actual:
                    record = dict(zip(columns, row))
                    for change in contract['changes']:
                        if change['table'] == table and all(record[key] == value for key, value in change['key'].items()):
                            for key, (prior, allowed) in change['values'].items():
                                intact(record[key] in (prior, allowed), 'business mutation outside declared values')
                                changed += int(record[key] != prior)
                                record[key] = prior
                    normalized.append(tuple(record[col] for col in columns))
                intact(Counter(expected) == Counter(normalized), 'undeclared business row changed')
            table = '"' + audit['table'].replace('"', '""') + '"'
            intact(any(row[0] == 'table' and row[1] == audit['table'] for row in new), 'required mutation audit missing')
            rows = b.execute('SELECT * FROM ' + table)
            intact([col[0] for col in rows.description] == audit['columns'], 'audit schema differs')
            values = rows.fetchall()
            intact(changed == 1 and len(values) == 1, 'business audit count differs')
            record = dict(zip(audit['columns'], values[0]))
            for key in audit['json_columns']:
                record[key] = json.loads(record[key])
            intact(matches(record, audit['rule']), 'business audit differs')
        finally:
            a.close(); b.close()
    return {'status': 'pass'}


def allowed_prompts(task, answer):
    tree = ast.parse((task / 'verify.py').read_text())
    template = next(ast.literal_eval(node.value) for node in tree.body if isinstance(node, ast.Assign)
                    and any(isinstance(name, ast.Name) and name.id == '_LLM_PROMPT' for name in node.targets))
    meta = json.loads((task / 'verifier_meta.json').read_text())
    require(len(answer) < 19000, 'answer exceeds frozen extraction scope')
    prompts = {}
    for item in meta['items']:
        require(item['method'] in ('rule', 'llm'), 'unsupported rubric method')
        if item['method'] == 'llm':
            checkpoint = '- [' + item['id'] + '] ' + item['question'] + '(满足=1:' + item['pass_anchor'] + ')'
            prompt = template.replace('{evidence}', '===== answer.md =====\n' + answer).replace('{items}', checkpoint)
            require(len(prompt.encode()) <= 16000 and prompt not in prompts, 'invalid frozen prompt')
            prompts[prompt] = item['id']
    return prompts


def validate_usage(raw):
    """Provider usage remains observable even when its judgment is unusable."""
    body = json.loads(raw)
    require(isinstance(body.get('id'), str) and body['id'], 'missing response identity')
    require(body.get('model') in ('deepseek-flash', 'deepseek-v4.1-flash', 'DeepSeek-V4.1-Flash'), 'judge model differs')
    usage = body['usage']
    require(all(type(usage[key]) is int and usage[key] >= 0 for key in ('prompt_tokens', 'completion_tokens', 'total_tokens'))
            and usage['total_tokens'] == usage['prompt_tokens'] + usage['completion_tokens']
            and usage['completion_tokens'] <= 4000, 'judge cost unavailable')
    return body


def validate_response(raw, item, *, strict=False):
    body = validate_usage(raw)
    try:
        require(len(body['choices']) == 1 and body['choices'][0]['finish_reason'] == 'stop', 'incomplete judge response')
        text = body['choices'][0]['message']['content']
        require(isinstance(text, str), 'judge content is not text')
    except (KeyError, TypeError, ValueError) as exc:
        raise JudgeFailure('response_protocol', str(exc)) from exc
    try:
        # Old sealed captures retain their upstream-compatible extraction rule.
        parsed = json.loads(text if strict else text[text.index('{'):text.rindex('}') + 1])
    except (TypeError, ValueError) as exc:
        raise JudgeFailure('verdict_format', 'invalid judge JSON') from exc
    try:
        require(isinstance(parsed, dict) and set(parsed) == {'results'}
                and isinstance(parsed['results'], dict) and set(parsed['results']) == {item}, 'judge rubric identity differs')
        verdict = parsed['results'][item]
        require(isinstance(verdict, dict) and type(verdict.get('score')) in (int, float)
                and verdict['score'] in (0, 1) and isinstance(verdict.get('why'), str)
                and verdict['why'].strip(), 'invalid judge verdict')
    except (KeyError, TypeError, ValueError) as exc:
        raise JudgeFailure('verdict_schema', str(exc)) from exc
    return body


def usage_cost(usage):
    return (usage['prompt_tokens'] * .3 + usage['completion_tokens'] * 1.2) / 1e6


class Bridge:
    def __init__(self, directory, allowed, deadline, cancelled):
        self.directory, self.allowed, self.deadline, self.cancelled = directory, allowed, deadline, cancelled
        self.done, self.seen, self.responses, self.models = threading.Event(), set(), set(), set()
        self.error, self.failure_kind, self.thread = None, None, threading.Thread(target=self.serve, daemon=True)
        self.connection, self.socket, self.connection_lock = None, None, threading.Lock()

    def stop(self, deadline):
        self.done.set()
        with self.connection_lock:
            connection = self.connection
            sock = self.socket or (getattr(connection, 'sock', None) if connection else None)
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        if connection is not None:
            try:
                connection.close()
            except OSError:
                pass
        if self.thread.ident is not None:
            self.thread.join(max(0, min(1, deadline - time.monotonic())))
        return not self.thread.is_alive()

    def provider(self, payload, key, started):
        connection, raw, status = http.client.HTTPSConnection('api.deepseek.com', timeout=30), b'', 599
        try:
            with self.connection_lock:
                require(not self.done.is_set(), 'judge transport stopped')
                self.connection = connection
            connection.connect()
            connection.auto_open = 0  # Cancellation must never silently reconnect.
            with self.connection_lock:
                self.socket = connection.sock
            require(not self.done.is_set() and not self.cancelled() and time.monotonic() < self.deadline,
                    'judge deadline or cancellation before dispatch')
            connection.request('POST', '/chat/completions', json.dumps(payload).encode(),
                               {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'})
            response = connection.getresponse()
            status = response.status
            while True:
                require(time.monotonic() - started <= 90 and time.monotonic() < self.deadline
                        and not self.done.is_set() and not self.cancelled(), 'judge deadline or cancellation')
                chunk = response.read1(65536)
                if not chunk:
                    return response.status, raw
                raw += chunk
                if len(raw) > 1048576:
                    raise JudgeFailure('response_protocol', 'judge response too large')
        except Exception as exc:
            exc.partial_body, exc.http_status = raw, status
            exc.failure_kind = getattr(exc, 'failure_kind', None) or ('cancelled' if self.done.is_set() or self.cancelled() else
                                'budget_exhausted' if time.monotonic() >= self.deadline or time.monotonic() - started > 90 else 'transport')
            raise
        finally:
            connection.close()
            with self.connection_lock:
                if self.connection is connection:
                    self.connection = self.socket = None

    def forward(self, request, capture):
        started, raw, status, sent = time.monotonic(), b'', 599, False
        failure_kind = 'request_contract'
        key = os.environ.get('CORD_JUDGE_API_KEY', '')
        record = {'request': request, 'cost_upper_usd': None, 'forwarded': False, 'dispatch_intent': False}
        try:
            payload = request['body']
            require(request['url'] == 'https://api.deepseek.com/chat/completions'
                    and set(payload) == {'model', 'max_tokens', 'temperature', 'messages'}
                    and payload['model'] == 'deepseek-flash' and payload['max_tokens'] == 4000
                    and payload['temperature'] == 0 and len(payload['messages']) == 1
                    and set(payload['messages'][0]) == {'role', 'content'}
                    and payload['messages'][0]['role'] == 'user', 'judge request differs')
            item = self.allowed[payload['messages'][0]['content']]
            require(item not in self.seen and not self.error and key, 'judge retry or missing credential')
            if self.done.is_set() or self.cancelled():
                raise JudgeFailure('cancelled', 'judge cancelled before dispatch')
            if self.deadline - time.monotonic() < 125:
                raise JudgeFailure('budget_exhausted', 'judge budget exhausted')
            self.seen.add(item)
            payload = {**payload, 'thinking': {'type': 'disabled'}, 'stream': False,
                       'response_format': {'type': 'json_object'}}
            # Persist uncertainty before dispatch: a crash cannot imply that no request was sent.
            record.update(item=item, payload=payload, status='dispatching', dispatch_intent=True, forwarded=None)
            write(capture, record)
            sent = True
            failure_kind = 'transport'
            status, raw = self.provider(payload, key, started)
            failure_kind = 'http' if status != 200 else 'response_protocol'
            raw = raw.replace(key.encode(), b'[REDACTED]')
            record.update(raw_body=raw.decode(), http_status=status, forwarded=sent, status='captured')
            write(capture, record)
            if status != 200:
                raise JudgeFailure('http', 'judge HTTP failed')
            body = validate_usage(raw)
            require(body['id'] not in self.responses, 'judge response reused')
            self.responses.add(body['id'])
            record.update(usage=body['usage'], response_model=body['model'],
                          cost_upper_usd=usage_cost(body['usage']))
            write(capture, record)
            self.models.add(body['model'])
            require(len(self.models) == 1, 'judge model changed')
            validate_response(raw, item, strict=True)
            record['status'] = 'pass'
        except Exception as exc:
            self.error = type(exc).__name__
            self.failure_kind = getattr(exc, 'failure_kind', failure_kind)
            raw, status = getattr(exc, 'partial_body', raw), getattr(exc, 'http_status', status)
            record.update(status='inconclusive', error=self.error, failure_kind=self.failure_kind, forwarded=sent, http_status=status,
                          raw_body=raw.replace((key or '\x00').encode(), b'[REDACTED]').decode(errors='replace'))
            status, raw = 599, b'{}'
        record['wall_s'] = time.monotonic() - started
        write(capture, record)
        return {'id': request['id'], 'status': status, 'body': raw.decode(),
                'http_status': record.get('http_status'), 'failure_kind': record.get('failure_kind'),
                'usage': record.get('usage'), 'cost_upper_usd': record['cost_upper_usd'], 'forwarded': sent}

    def serve(self):
        try:
            while not self.done.wait(.05):
                for path in sorted(self.directory.glob('request-*.json')):
                    if self.done.is_set() or self.cancelled() or time.monotonic() >= self.deadline:
                        return
                    target = path.with_name(path.name.replace('request-', 'response-'))
                    if not target.exists():
                        require(path.is_file() and not path.is_symlink() and path.stat().st_size < 131072, 'invalid judge inbox')
                        write(target, self.forward(json.loads(path.read_text()), path.with_name(path.name.replace('request-', 'capture-'))))
        except Exception as exc:
            self.error = type(exc).__name__
            self.failure_kind = 'request_contract'


def worker():
    bridge, counter = Path('/bridge'), [0]
    scope = Path('/contract/scope.json')
    contract = json.loads(scope.read_bytes())['contract'] if scope.exists() else 'cord-business/v1'
    costs = {'judge_requests': 0, 'judge_known_tokens': 0, 'judge_known_cost_usd': 0.0,
             'judge_tokens': 0, 'judge_cost_upper_usd': 0.0, 'judge_cost_unknown': False}
    def abort(kind, http_status=None):
        # Escape the unchanged upstream scorer's Exception-based retry handlers.
        failure = SystemExit('judge response rejected; no retry')
        failure.failure_kind, failure.http_status = kind, http_status
        raise failure
    def post(url, *, json, **kwargs):
        require(contract != MAINTENANCE, 'maintenance never dispatches a semantic judge')
        counter[0] += 1
        ident = f'{counter[0]:03}'
        write(bridge / f'request-{ident}.json', {'id': ident, 'url': url, 'body': json})
        response, until = bridge / f'response-{ident}.json', time.monotonic() + 125
        while not response.exists():
            if time.monotonic() >= until:
                costs['judge_cost_unknown'] = True
                abort('budget_exhausted')
            time.sleep(.05)
        value = __import__('json').loads(response.read_text())
        if value.get('forwarded'):
            costs['judge_requests'] += 1
            if value.get('usage') is None or value.get('cost_upper_usd') is None:
                costs['judge_cost_unknown'] = True
            else:
                costs['judge_known_tokens'] += value['usage']['total_tokens']
                costs['judge_known_cost_usd'] += value['cost_upper_usd']
        if value['id'] != ident or value['status'] != 200:
            kind = value.get('failure_kind') if value['id'] == ident else 'response_protocol'
            abort(kind or 'response_protocol', value.get('http_status'))
        return types.SimpleNamespace(raise_for_status=lambda: None, json=lambda: __import__('json').loads(value['body']))
    shim = types.ModuleType('requests')
    shim.post = post
    sys.modules['requests'] = shim
    os.environ.update(GA_JUDGE_KEY='isolated-placeholder', GA_JUDGE_MODEL='deepseek-flash', GA_JUDGE_API='chat',
                      GA_JUDGE_URL='https://api.deepseek.com', GA_JUDGE_ROTATE='0', GRADE_VOTES='1', GA_JUDGE_PHASE_BUDGET='600')
    try:
        spec = importlib.util.spec_from_file_location('upstream', '/input/verify.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        try:
            policy = state_policy()
        except StateViolation as exc:
            policy = {'status': 'failed', 'error': type(exc).__name__ + ': ' + str(exc)}
        with (bridge / 'upstream.log').open('w') as log, contextlib.redirect_stdout(log), contextlib.redirect_stderr(log):
            if contract == MAINTENANCE:
                # Keep original metadata and rule code intact. Only this separately
                # registered action contract selects the deterministic subset.
                full_meta = module._meta()
                selected = contract_meta(full_meta, contract)
                module._meta = lambda: selected
            result = module._grade_sc(Path('/case/workspace'))
        valid = not result.get('reward_error') and not any(any(word in item.get('detail', '') for word in
                    ('超时', '无输出', '输出非法')) for item in result.get('items', {}).values())
        status = ('pass' if result.get('passed') and policy['status'] == 'pass' else 'failed') if valid else 'inconclusive'
        observation = {'status': status, 'upstream': result, 'state_policy': policy, 'attempts': counter[0]}
        if contract == MAINTENANCE:
            observation.update(contract=contract, not_run=[i['id'] for i in full_meta['items'] if i['method'] == 'llm'])
    except BaseException as exc:
        observation = {'status': 'inconclusive', 'error': type(exc).__name__, 'attempts': counter[0],
                       'failure_kind': getattr(exc, 'failure_kind', 'worker'),
                       'http_status': getattr(exc, 'http_status', None)}
    costs['judge_tokens'] = None if costs['judge_cost_unknown'] else costs['judge_known_tokens']
    costs['judge_cost_upper_usd'] = None if costs['judge_cost_unknown'] else costs['judge_known_cost_usd']
    observation.update(costs)
    write(bridge / 'observation.json', observation)
    public = Path('/contract/public-feedback.json')
    extra = {'public_feedback': json.loads(public.read_bytes())} if public.exists() else {}
    print(json.dumps({'status': observation['status'], 'contract': contract, **costs, **extra,
                      'observation_sha256': 'sha256:' + hashlib.sha256((bridge / 'observation.json').read_bytes()).hexdigest()}, sort_keys=True))
    return 0 if observation['status'] == 'pass' else 1 if observation['status'] == 'failed' else 3


if __name__ == '__main__':
    sys.exit(worker())
