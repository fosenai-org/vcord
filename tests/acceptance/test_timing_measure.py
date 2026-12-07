"""Qualification of the workshop runner, including production CLI/MCP routes."""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tests/bench'))
import timing_measure as m
import timing_snapshot as snap
import timing_transport as transport


def trace(name='work', dur=10):
    return dict(schema='cord-plg-timing/v1', context='fixture', complete=True, total_us=dur,
                truncated=False, open_spans=0, dropped_spans=0, children_dropped=0, children=[],
                spans=[dict(id=0, parent=None, name=name, start_us=0, dur_us=dur, exclusive_us=dur)])


class Qualification(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='timing-measure-')
        self.box = Path(self.tmp.name).resolve()

    def tearDown(self):
        # Only files created by this test; readonly snapshot dirs need restoring.
        for root, dirs, files in os.walk(self.box):
            Path(root).chmod(0o700)
        self.tmp.cleanup()

    def test_full_entry_replaces_old_cli_without_importing_state(self):
        copy = self.box/'copy'; copy.mkdir()
        entry = self.box/'entry'; entry.mkdir()
        for root in (copy, entry):
            (root/'bin').mkdir(); (root/'bin/policies').mkdir()
            (root/'bin/cord-plg').write_text('old' if root == copy else 'new --report-id')
            (root/'bin/policies/p').write_text('old' if root == copy else 'new policy')
        (copy/'sessions').mkdir(); (copy/'sessions/keep').write_text('history')
        (entry/'sessions').mkdir(); (entry/'sessions/not-imported').write_text('foreign')
        snap.install_entry(copy, entry)
        self.assertEqual((copy/'bin/cord-plg').read_text(), 'new --report-id')
        self.assertEqual((copy/'bin/policies/p').read_text(), 'new policy')
        self.assertEqual(list((copy/'sessions').iterdir()), [copy/'sessions/keep'])
        self.assertEqual((copy/'sessions/keep').read_text(), 'history')
        (entry/'bin/bad').symlink_to(entry/'sessions/not-imported')
        with self.assertRaises(ValueError): snap.install_entry(copy, entry)

    def test_snapshot_tracks_events_capsules_and_empty_dirs(self):
        source = self.box / 'src'; source.mkdir()
        for name in ('sessions/s/events.jsonl', 'sessions/s/meta.json', 'workspace-checkpoints/d/capsule.json'):
            p = source / name; p.parent.mkdir(parents=True, exist_ok=True); p.write_text('{}')
            before = snap.inventory(source)
            p.write_text('{"changed":true}')
            self.assertNotEqual(before, snap.inventory(source))
        before = snap.inventory(source); (source / 'empty').mkdir()
        self.assertNotEqual(before, snap.inventory(source))
        dst = self.box / 'dst'
        self.assertEqual(snap.clone(source, dst), snap.inventory(dst))

    def test_copy_corruption_is_not_a_snapshot(self):
        src = self.box / 'src'; src.mkdir(); (src / 'x').write_text('original')
        original = snap.shutil.copytree
        def corrupt(*args, **kwargs):
            result = original(*args, **kwargs)
            (Path(args[1]) / 'x').write_text('corrupted')
            return result
        with mock.patch.object(snap.os, 'uname', return_value=type('U', (), {'sysname':'Linux'})()), mock.patch.object(snap.shutil, 'copytree', side_effect=corrupt):
            with self.assertRaisesRegex(ValueError, 'does not match'):
                snap.clone(src, self.box / 'dst')

    def test_source_mutation_during_copy_is_rejected(self):
        src = self.box / 'src'; src.mkdir(); (src / 'x').write_text('original')
        original = snap.shutil.copytree
        def mutate(*args, **kwargs):
            result = original(*args, **kwargs)
            (src / 'x').write_text('changed')
            return result
        with mock.patch.object(snap.os, 'uname', return_value=type('U', (), {'sysname':'Linux'})()), mock.patch.object(snap.shutil, 'copytree', side_effect=mutate):
            with self.assertRaises(ValueError):
                snap.clone(src, self.box / 'dst')

    def test_symlink_rejected_before_chmod_or_rewrite(self):
        outside = self.box / 'outside'; outside.write_text('original'); outside.chmod(0o400)
        src = self.box / 'src'; src.mkdir(); (src / 'escape').symlink_to(outside)
        for op in (lambda: snap.clone(src, self.box / 'copy'), lambda: snap.modes(src, True),
                   lambda: snap.relocate(src, self.box / 'old')):
            with self.assertRaises(ValueError):
                op()
        self.assertEqual(outside.read_text(), 'original')
        self.assertEqual(outside.stat().st_mode & 0o777, 0o400)

    def test_overlap_rejected(self):
        with self.assertRaises(ValueError):
            snap.separate(self.box, self.box / 'nested')
        with self.assertRaises(ValueError):
            snap.separate(self.box / 'nested', self.box)

    def test_relocation_preserves_capsule_bytes_and_source(self):
        src = self.box / 'src'; src.mkdir()
        for rel in ('workspace-checkpoints/selections/a.json', 'workspace-checkpoints/active.json', 'workspace-checkpoints/d/capsule.json'):
            p = src / rel; p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(json.dumps({'capsule_path': str(src / 'workspace-checkpoints/d/capsule.json')}))
        before = snap.inventory(src); dst = self.box / 'copy'
        snap.clone(src, dst); rewrites = snap.relocate(dst, src)
        self.assertEqual(len(rewrites), 2)
        self.assertEqual(before, snap.inventory(src))
        self.assertEqual((src/'workspace-checkpoints/d/capsule.json').read_bytes(), (dst/'workspace-checkpoints/d/capsule.json').read_bytes())

    def test_business_failure_even_when_process_exits_zero(self):
        for value in ({'error': {'code': -1}}, {'result': {'isError': True}},
                      {'result': {'structuredContent': {'result': 'failed'}}}, {'result': {}}):
            self.assertFalse(m.business(value, True)[0])
        self.assertTrue(m.business({'result': {'structuredContent': {'result': 'ready'}}}, True)[0])

    def test_trace_loss_truncation_and_open_spans_are_not_pass(self):
        self.assertTrue(m.trace_issues({}))
        for key, value in [('complete', False), ('open_spans', 1), ('truncated', True), ('children_dropped', 1)]:
            t = trace(); t[key] = value
            self.assertIn(key, m.trace_issues(t))
        t = trace(); t['children'] = [{'status': 'missing', 'trace': None}]
        self.assertTrue(m.trace_issues(t))

    def test_success_response_without_trace_is_inconclusive(self):
        prefix = self.fake_server("print('{\"result\":\"ready\"}')\n")
        evidence = self.box/'no-trace'; evidence.mkdir()
        value = m.sample_call(prefix, self.box, 'start_json', evidence, 3)
        self.assertEqual(value['status'], 'inconclusive')
        self.assertEqual(value['trace_issues'], ['missing_or_invalid_trace'])
        self.assertIsNone(m.summarize([value])['successful_outer_us'])

    def test_per_request_sum_and_failed_samples_not_pooled(self):
        a = {'status': 'pass', 'outer_us': 100, 'trace_total_us': 90,
             'rows': [('scan', 10, 10), ('scan', 20, 20)]}
        b = dict(a, outer_us=200, rows=[('scan', 70, 70)])
        bad = dict(a, status='failed', business_reason='pointer_invalid', outer_us=9000)
        summary = m.summarize([a,b,bad])
        self.assertEqual(summary['spans_per_request']['scan']['inclusive_us']['p50'], 50)
        self.assertEqual(summary['spans_per_request']['scan']['invocations']['p50'], 1.5)
        self.assertEqual(summary['successful_outer_us']['p50'], 150)
        self.assertEqual(summary['unsuccessful_outer_us']['p50'], 9000)

    def fake_server(self, body):
        prefix = self.box / 'server'; (prefix/'bin').mkdir(parents=True)
        p = prefix / 'bin/cord-plg'
        p.write_text('#!' + sys.executable + '\n' + body); p.chmod(0o700)
        return prefix

    def test_initialized_timer_excludes_startup_and_keeps_raw(self):
        prefix = self.fake_server('''import sys,json,time
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 if r['method']=='initialize':
  time.sleep(.12); value={'protocolVersion':'2025-06-18'}
 else: value={'structuredContent':{'result':'failed','reason_class':'fixture'}}
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':value}),flush=True)
''')
        host = transport.MCP(prefix, self.box, self.box/'raw', 2)
        startup = host.initialize()
        call = host.tool('memory_start', {})
        closed = host.close()
        self.assertGreater(startup, 100000)
        self.assertLess(call['outer_us'], startup)
        self.assertGreater(closed['lifecycle_us'], startup)
        self.assertFalse(m.business(call['response'], True)[0])
        self.assertIn('fixture', (self.box/'raw/stdout').read_text())
        self.assertEqual(len(json.loads((self.box/'raw/calls.json').read_text())), 2)

    def test_timeout_keeps_partial_stderr_and_does_not_pass(self):
        prefix = self.fake_server("import sys,time\nprint('partial',file=sys.stderr,flush=True)\ntime.sleep(10)\n")
        (prefix/'bin/cord-plg').write_text('#!/bin/sh\necho partial >&2\nexec sleep 10\n')
        evidence = self.box/'timeout'
        meta = transport.cli(prefix, self.box, [], None, evidence, 1)
        self.assertEqual(meta['transport_error'], 'timeout')
        self.assertFalse(m.cli_result(meta,evidence,True)[0])
        self.assertIn('partial', (evidence/'stderr').read_text())


@unittest.skipUnless(os.environ.get('PLG_TEST_NATIVE_DIR'), 'native pair required for production-route checks')
class Production(unittest.TestCase):
    setUp = Qualification.setUp
    tearDown = Qualification.tearDown
    def test_runner_real_cli_mcp_and_refusal_preserve_sources(self):
        source = self.box/'prefix'; source.mkdir(); (source/'home').mkdir()
        shutil.copytree(ROOT/'bin',source/'bin')
        (source/'manifest.json').write_text('{}')
        (source/'owner').write_text('kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=timing-measure\n')
        native = Path(os.environ['PLG_TEST_NATIVE_DIR']).resolve()
        snap.install_pair(source,native)
        work = self.box/'work'; work.mkdir()
        env = transport.environment(source)
        for args in (['init','-q'], ['config','user.email','fixture@example.invalid'], ['config','user.name','fixture']):
            subprocess.run(['git',*args],cwd=work,env=env,check=True,capture_output=True)
        (work/'README.md').write_text('fixture\n')
        for args in (['add','.'], ['commit','-qm','fixture']):
            subprocess.run(['git',*args],cwd=work,env=env,check=True,capture_output=True)
        prepared = self.box/'source-preparation'
        meta = transport.cli(source, work, ['--json','memory','save','--merge'],
                             json.dumps({'objective':'Measured task','stage_note':'fixture seed','next':'measure'}), prepared)
        self.assertTrue(m.cli_result(meta,prepared,True)[0], (prepared/'stdout').read_text())
        before = snap.inventory(source)
        out = self.box/'measured'
        command = [sys.executable,'-B',str(ROOT/'tests/bench/timing_measure.py'), '--entry-root',str(ROOT),'--source-prefix',str(source),
                   '--workspace',str(work),'--native-dir',str(native),'--out',str(out),'--runs','1',
                   '--only',','.join(list(m.COMMANDS) + list(m.MCP_TOOLS))]
        result = subprocess.run(command,capture_output=True,text=True,timeout=120)
        self.assertEqual(result.returncode,0,result.stdout+'\n'+result.stderr +
                         ((out/'error.json').read_text() if (out/'error.json').exists() else ''))
        summary = json.loads((out/'summary.json').read_text())
        self.assertEqual(summary['result'],'pass')
        self.assertEqual(before,snap.inventory(source))
        for name in ('save_success_seeded','mcp_save_success_seeded'):
            evidence=out/'evidence'/('00-A-'+name)
            r=json.loads((evidence/'result.json').read_text())
            self.assertEqual(r['scenario'],'new_explicit_task_on_copied_history')
            self.assertTrue(r['business_success'])
            self.assertTrue((evidence/'target/stdout').read_bytes())
            self.assertTrue((evidence/'target/stderr').read_bytes())
        # A bad selection on the same public route must not yield a green run.
        refused=self.box/'refused'
        command[command.index(str(out))]=str(refused)
        command[command.index('--only')+1]='mcp_memory_start'
        command += ['--work-id','does-not-exist']
        result=subprocess.run(command,capture_output=True,text=True,timeout=30)
        self.assertNotEqual(result.returncode,0)
        r=json.loads((refused/'summary.json').read_text())
        self.assertEqual(r['result'],'failed')
        self.assertIsNone(r['groups']['A:mcp_memory_start']['successful_outer_us'])
        self.assertTrue((refused/'evidence/00-A-mcp_memory_start/target/stdout').read_bytes())
        self.assertEqual(before,snap.inventory(source))


if __name__ == '__main__':
    unittest.main()
