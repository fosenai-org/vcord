"""Measurement-only stdio client: raw bytes retained, clocks not conflated."""
import json
import os
import queue
import signal
import subprocess
import threading
import time


def environment(prefix, timing=True):
    env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
    env.update(CORD_PLG_PREFIX=str(prefix), CORD_PLG_VERIFY_TIERS='0', HOME=str(prefix / 'home'),
               GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
    if timing:
        env['CORD_PLG_TIMING'] = '1'
    return env


def stop(p):
    # Only the process group created for this measurement, including children.
    if p.poll() is None:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    p.wait()


def cli(prefix, work, args, stdin, evidence, timeout=300):
    evidence.mkdir(parents=True, exist_ok=False)
    (evidence / 'request.json').write_text(json.dumps({'args': args, 'stdin': stdin}))
    with (evidence / 'stdout').open('wb') as out, (evidence / 'stderr').open('wb') as err:
        t0 = time.perf_counter_ns()
        p = subprocess.Popen([str(prefix / 'bin/cord-plg'), *args], cwd=work, env=environment(prefix),
                             stdin=subprocess.PIPE, stdout=out, stderr=err, start_new_session=True)
        error = None
        try:
            p.communicate((stdin or '').encode(), timeout=timeout)
        except subprocess.TimeoutExpired:
            error = 'timeout'
            stop(p)
    return {'returncode': p.returncode, 'outer_us': (time.perf_counter_ns() - t0) / 1000,
            'transport_error': error, 'boundary': 'process_spawn_to_exit_and_output_close'}


class MCP:
    """Drain stderr to disk; stdout reader retains every byte and queues frames.

The target timer starts only after initialize (and any separately recorded
setup calls) completed. The server stays alive for these calls. Shutdown is
outside the target timer; startup and full lifecycle have separate clocks.
"""
    def __init__(self, prefix, work, evidence, timeout=300):
        evidence.mkdir(parents=True, exist_ok=False)
        self.evidence, self.timeout, self.calls = evidence, timeout, []
        self.q, self.ident = queue.Queue(), 0
        self.err = (evidence / 'stderr').open('wb')
        self.raw = (evidence / 'stdout').open('wb')
        self.requests = (evidence / 'requests.jsonl').open('w')
        self.started = time.perf_counter_ns()
        self.p = subprocess.Popen([str(prefix / 'bin/cord-plg'), 'mcp'], cwd=work, env=environment(prefix),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.err,
                                  start_new_session=True)
        def read():
            try:
                for line in iter(self.p.stdout.readline, b''):
                    at = time.perf_counter_ns()
                    self.raw.write(line); self.raw.flush()
                    self.q.put((line, at))
            finally:
                self.q.put((None, time.perf_counter_ns()))
        self.reader = threading.Thread(target=read, daemon=True)
        self.reader.start()

    def send(self, value):
        raw = json.dumps(value) + '\n'
        self.requests.write(raw); self.requests.flush()
        self.p.stdin.write(raw.encode()); self.p.stdin.flush()

    def request(self, method, params):
        self.ident += 1
        ident = self.ident
        t0 = time.perf_counter_ns()
        self.send(dict(jsonrpc='2.0', id=ident, method=method, params=params))
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                line, at = self.q.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise TimeoutError('MCP response timeout')
            if line is None:
                raise ValueError('MCP EOF before response')
            response = json.loads(line)
            if response.get('id') == ident:
                call = {'method': method, 'params': params, 'response': response,
                        'request_id': ident, 'outer_us': (at - t0) / 1000}
                self.calls.append(call)
                (self.evidence / 'calls.json').write_text(json.dumps(self.calls, indent=1))
                return call
            if 'id' in response:
                raise ValueError('unexpected MCP response identity')

    def initialize(self):
        r = self.request('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                                       'clientInfo': {'name': 'timing-measure', 'version': '2'}})
        if 'error' in r['response'] or 'result' not in r['response']:
            raise ValueError('initialize failed')
        self.send(dict(jsonrpc='2.0', method='notifications/initialized'))
        return (time.perf_counter_ns() - self.started) / 1000

    def tool(self, tool, args):
        return self.request('tools/call', {'name': tool, 'arguments': args})

    def close(self):
        error = None
        try:
            self.p.stdin.close()
            self.p.wait(timeout=min(10, self.timeout))
        except (subprocess.TimeoutExpired, BrokenPipeError):
            error = 'shutdown_timeout_or_broken_pipe'
            stop(self.p)
        self.reader.join(timeout=5)
        if self.reader.is_alive():
            # A descendant may have retained stdout; kill our own group only.
            try:
                os.killpg(self.p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.reader.join(timeout=5)
            error = 'stdout_not_closed'
        self.p.stdout.close()
        self.err.close(); self.raw.close(); self.requests.close()
        return {'returncode': self.p.returncode, 'lifecycle_us': (time.perf_counter_ns() - self.started) / 1000,
                'shutdown_error': error}
