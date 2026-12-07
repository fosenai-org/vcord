"""Managed scratch cleanup must preserve evidence and active/foreign fixtures."""
import importlib.util
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

TOOL = Path(__file__).parent / 'lib/run_resources.py'
spec = importlib.util.spec_from_file_location('run_resources', TOOL)
r = importlib.util.module_from_spec(spec)
spec.loader.exec_module(r)


class Resources(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name).resolve()
        self.base.chmod(0o700)
        self.processes = []

    def tearDown(self):
        for p in self.processes:
            if p.poll() is None:
                p.kill()
                p.wait()
        self.tmp.cleanup()

    def run_command(self, code, keep=False):
        args = [sys.executable, '-B', str(TOOL), 'run', '--base', str(self.base)]
        if keep:
            args.append('--keep')
        p = subprocess.Popen(args + ['--', sys.executable, '-c', code],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.processes.append(p)
        line = p.stdout.readline().decode().strip()
        self.assertTrue(line.startswith('acceptance run: '), line)
        return p, Path(line.split(': ', 1)[1])

    def finish(self, p):
        out, err = p.communicate(timeout=20)
        return p.returncode, out.decode(), err.decode()

    def wait_file(self, path):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if path.exists():
                return
            time.sleep(.01)
        self.fail('handshake not reached: ' + str(path))

    def completed(self, exit_code=0):
        p, run = self.run_command("import os,pathlib; pathlib.Path(os.environ['TMPDIR'],'data').write_text('fixture'); print('original output'); raise SystemExit(%d)" % exit_code, keep=True)
        self.assertEqual(self.finish(p)[0], exit_code)
        return run

    def test_success_removes_scratch_and_keeps_console(self):
        p, run = self.run_command("import os,pathlib; pathlib.Path(os.environ['TMPDIR'],'data').write_text('fixture'); print('evidence')")
        code, _, err = self.finish(p)
        self.assertEqual((code, err), (0, ''))
        self.assertFalse((run/'scratch').exists())
        self.assertEqual((run/'evidence/console.log').read_text(), 'evidence\n')
        self.assertEqual(json.loads((run/'record.json').read_text())['exit_code'], 0)

    def test_failed_fixture_retained_until_explicit_release(self):
        run = self.completed(7)
        self.assertEqual(r.collect_one(run, apply=True), 'retained')
        self.assertTrue((run/'scratch/data').exists())
        self.assertEqual(r.collect_one(run, release=True), 'eligible_scratch')
        self.assertTrue((run/'scratch/data').exists())
        self.assertEqual(r.collect_one(run, apply=True, release=True), 'cleaned_scratch')
        self.assertIn('original output', (run/'evidence/console.log').read_text())
        self.assertEqual(r.collect_one(run, apply=True, release=True), 'already_clean')

    def test_pin_blocks_even_explicit_release(self):
        run = self.completed()
        (run/'.keep').touch()
        self.assertEqual(r.collect_one(run, True, True), 'pinned')
        self.assertTrue((run/'scratch/data').exists())

    def test_symlink_scratch_cannot_delete_other_directory(self):
        run = self.completed()
        other = self.base/'other'; (run/'scratch').rename(other)
        (run/'scratch').symlink_to(other, target_is_directory=True)
        self.assertTrue(r.collect_one(run, True, True).startswith('unknown:'))
        self.assertTrue((other/'data').exists())

    def test_symlink_run_is_not_followed(self):
        run = self.completed()
        link = self.base/'run-20260101-link'; link.symlink_to(run, target_is_directory=True)
        self.assertTrue(r.collect_one(link, True, True).startswith('unknown:'))
        self.assertTrue((run/'scratch/data').exists())

    def test_symlink_lock_is_refused(self):
        run = self.completed()
        (run/'active.lock').unlink(); (run/'active.lock').symlink_to(run/'record.json')
        self.assertTrue(r.collect_one(run, True, True).startswith('unknown:'))
        self.assertTrue((run/'scratch/data').exists())

    def test_foreign_and_malformed_records_are_retained(self):
        for raw in ('{', '[]', json.dumps({'schema':'other'})):
            run = self.completed()
            (run/'record.json').write_text(raw)
            self.assertTrue(r.collect_one(run, True, True).startswith('unknown:'))
            self.assertTrue((run/'scratch/data').exists())

    def test_unregistered_legacy_directory_is_never_removed(self):
        legacy = self.base/'tmp.legacy'; legacy.mkdir(mode=0o700)
        (legacy/'data').write_text('original')
        self.assertTrue(r.collect_one(legacy, True, True).startswith('unknown:'))
        self.assertEqual((legacy/'data').read_text(), 'original')

    def test_unknown_process_group_is_not_dead(self):
        run = self.completed()
        record = json.loads((run/'record.json').read_text()); record['pgid'] = None
        (run/'record.json').write_text(json.dumps(record))
        self.assertEqual(r.collect_one(run, True, True), 'active_or_unknown')

    def test_two_active_runs_cannot_be_collected(self):
        jobs = []
        for _ in range(2):
            p, run = self.run_command("import os,pathlib,time; pathlib.Path(os.environ['TMPDIR'],'ready').touch(); time.sleep(30)")
            jobs.append((p, run)); self.wait_file(run/'scratch/ready')
        self.assertNotEqual(jobs[0][1], jobs[1][1])
        for p, run in jobs:
            self.assertEqual(r.collect_one(run, True, True), 'active')
            p.terminate()
            self.assertEqual(self.finish(p)[0], 143)
            self.assertEqual(r.collect_one(run), 'retained')

    def test_killed_supervisor_does_not_release_live_child_scratch(self):
        p, run = self.run_command("import os,pathlib,time; pathlib.Path(os.environ['TMPDIR'],'ready').touch(); time.sleep(30)")
        self.wait_file(run/'scratch/ready')
        pgid = json.loads((run/'record.json').read_text())['pgid']
        p.kill(); p.wait(timeout=10)
        try:
            self.assertIn(r.collect_one(run, True, True), ('active', 'active_or_unknown'))
            self.assertTrue((run/'scratch/ready').exists())
        finally:
            os.killpg(pgid, signal.SIGKILL)
            p.communicate(timeout=10)
        # Never silently clear a crash based only on an old date/status.
        self.assertIn(r.collect_one(run), ('retained', 'active_or_unknown', 'active'))

    def test_external_keep_does_not_change_test_exit(self):
        run = self.completed(12)
        self.assertEqual(json.loads((run/'record.json').read_text())['exit_code'], 12)

    def test_evidence_write_failure_drains_output_and_is_visible(self):
        stream = io.BytesIO(b'test output')
        console = io.BytesIO()
        errors = []
        with patch.object(Path, 'open', side_effect=OSError('disk full')):
            r.copy_output(stream, self.base/'console.log', console, errors)
        self.assertEqual(console.getvalue(), b'test output')
        self.assertEqual(stream.read(), b'')
        self.assertEqual(errors, ['disk full'])

    def test_symlink_inside_scratch_does_not_follow_external_files(self):
        run = self.completed()
        outside = self.base/'original'; outside.mkdir()
        (outside/'file').write_text('keep')
        (run/'scratch/link').symlink_to(outside, target_is_directory=True)
        self.assertEqual(r.collect_one(run, True, True), 'cleaned_scratch')
        self.assertEqual((outside/'file').read_text(), 'keep')

    def test_copy_keeps_independent_regular_bytes_and_mode(self):
        src = self.base/'source'; dst = self.base/'copy'
        src.write_bytes(b'unchanged native'); src.chmod(0o755)
        mode = r.isolated_copy(src, dst)
        self.assertIn(mode, ('clone','copy'))
        self.assertFalse(dst.is_symlink())
        self.assertNotEqual(src.stat().st_ino, dst.stat().st_ino)
        self.assertEqual(dst.read_bytes(), src.read_bytes())
        dst.write_bytes(b'tampered'); dst.chmod(0o600)
        self.assertEqual(src.read_bytes(), b'unchanged native')
        self.assertEqual(src.stat().st_mode & 0o777, 0o755)

    def test_copy_fallback_preserves_isolation(self):
        src = self.base/'source'; dst = self.base/'copy'; src.write_bytes(b'original')
        with patch.object(r.sys, 'platform', 'linux'):
            self.assertEqual(r.isolated_copy(src, dst), 'copy')
        dst.write_bytes(b'changed')
        self.assertEqual(src.read_bytes(), b'original')

    def test_copy_refuses_symlink_source_and_existing_destination(self):
        src = self.base/'source'; src.write_bytes(b'original')
        link = self.base/'link'; link.symlink_to(src)
        with self.assertRaises(ValueError): r.isolated_copy(link, self.base/'new')
        with self.assertRaises(ValueError): r.isolated_copy(src, link)
        self.assertEqual(src.read_bytes(), b'original')


if __name__ == '__main__':
    unittest.main()
