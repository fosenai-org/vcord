#!/usr/bin/env python3
"""Real installed MCP transport deadlines; no models or real user state."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import importlib.util
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import time
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('workflow_base', Path(__file__).with_name('workflow-required-verifications.py'))
base = importlib.util.module_from_spec(spec); spec.loader.exec_module(base)


def absent(pgid):
    try: os.killpg(pgid, 0)
    except ProcessLookupError: return True
    return False


def run(args):
    a = base.Acceptance(args)
    result = 'failed'
    try:
        assert a.run([a.pack / 'install', '--json', '--prefix', a.prefix], cwd=a.pack, timeout=120).returncode == 0
        a.git('init', '-q'); a.git('config', 'user.name', 'Acceptance')
        a.git('config', 'user.email', 'acceptance@example.invalid')
        a.git('config', 'commit.gpgsign', 'false')
        (a.work / 'file').write_text('base\n'); a.git('add', '.'); a.git('commit', '-qm', 'base')
        wid = a.mcp('memory_start', new_task=True)[0]['work_id']
        value, error, _ = a.mcp('memory_save', work_id=wid, fields={
            'objective': 'Test transport bounds', 'constraints': [], 'stage': 'ready',
            'unresolved': [], 'evidenceRefs': [], 'next': 'verify'})
        assert not error and value['result'] == 'pass'

        # The override belongs to the client, never to the native tool schema.
        captured = []
        def fake_run(argv, payload, **kwargs):
            captured.append((json.loads(payload.splitlines()[1]), kwargs))
            return subprocess.CompletedProcess(argv, 0, '{"id":1,"result":{"structuredContent":{}}}\n', '')
        with patch.object(a, 'run', fake_run):
            a.mcp('verify', timeout_s=300, process_timeout=375)
            a.mcp('memory_start')
        a.check('override stays outside tool arguments and defaults stay unchanged',
                captured[0][1] == {'timeout': 375, 'cancel_on_timeout': True}
                and 'process_timeout' not in captured[0][0]['params']['arguments']
                and captured[1][1] == {})

        marker, release = a.box / 'slow.ready', a.box / 'slow.release'
        command = 'echo $$ > ' + shlex.quote(str(marker)) + '; while test ! -f ' + shlex.quote(str(release)) + '; do sleep .05; done'
        began = time.monotonic()
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(a.mcp, 'verify', work_id=wid, command=command,
                                  fresh=True, timeout_s=75, process_timeout=100)
            try:
                deadline = time.monotonic() + 25
                while not marker.exists() and time.monotonic() < deadline: time.sleep(.02)
                assert marker.exists(), 'native verifier did not start'
                value, error, _ = a.mcp('memory_save', work_id=wid, stage_note='concurrent progress')
                assert not error and value['result'] == 'pass'
                # Actual wall time, not a fake clock: old transport kills at 45 s.
                while time.monotonic() - began < 46: time.sleep(.05)
            finally: release.write_text('continue')
            value, error, _ = pending.result(timeout=115)
        a.check('real MCP window beyond 45 seconds returns native success',
                not error and value['exit_code'] == 0 and value['recording']['status'] == 'recorded'
                and time.monotonic() - began >= 46, value)
        a.check('successful window leaves no verifier group', absent(int(marker.read_text())))

        # Never release: the product command watchdog must still run and reap.
        marker = a.box / 'timeout.ready'
        command = 'echo $$ > ' + shlex.quote(str(marker)) + '; while :; do sleep .05; done'
        value, error, _ = a.mcp('verify', work_id=wid, command=command, fresh=True,
                              timeout_s=1, process_timeout=30)
        a.check('unreleased command is timed out and reaped by native',
                not error and value['timed_out'] is True and value['exit_code'] == 124
                and marker.exists() and absent(int(marker.read_text())), value)

        # Transport cancellation, rather than the command watchdog, wins here.
        marker = a.box / 'cancel.ready'
        command = 'echo $$ > ' + shlex.quote(str(marker)) + '; while :; do sleep .05; done'
        began = time.monotonic()
        try:
            a.mcp('verify', work_id=wid, command=command, fresh=True, timeout_s=60, process_timeout=12)
            raise AssertionError('transport did not time out')
        except subprocess.TimeoutExpired:
            pass
        row = json.loads((a.box / 'calls.jsonl').read_text().splitlines()[-1])
        a.check('transport timeout retains cancellation output and reaps verifier',
                marker.exists() and absent(int(marker.read_text())) and row['cleanup'] == 'term'
                and row['timeout_s'] == 12 and 'stdout' in row
                and time.monotonic() - began < 30, row)

        # A stuck transport ignores TERM: only our isolated group is killed.
        marker = a.box / 'stuck.ready'
        script = 'import os,signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); open(' + repr(str(marker)) + ',"w").write(str(os.getpid())); time.sleep(60)'
        try:
            a.run([sys.executable, '-c', script], timeout=2, cancel_on_timeout=True)
            raise AssertionError('stuck transport did not time out')
        except subprocess.TimeoutExpired:
            pass
        row = json.loads((a.box / 'calls.jsonl').read_text().splitlines()[-1])
        a.check('stuck transport has bounded forced cleanup', marker.exists()
                and absent(int(marker.read_text())) and row['cleanup'] == 'kill', row)

        # The unchanged total suite budget caps even an explicit long override.
        a.deadline = time.monotonic() - 1
        with patch.object(base.subprocess, 'Popen', side_effect=AssertionError('spawn after budget')):
            try: a.mcp('memory_start', process_timeout=375)
            except subprocess.TimeoutExpired: pass
            else: raise AssertionError('expired suite budget accepted')
        a.check('expired suite budget prevents another process', True)
        result = 'pass'
    finally:
        (a.box / 'report.json').write_text(json.dumps({'result': result, 'checks': a.checks}, indent=2) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--pack', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    run(parser.parse_args())
