#!/usr/bin/env python3
"""cord-plg gate: the merge gate, black box. No install, no prefix: CI runs it
from a checkout. Each case builds a repository with a base branch and a
change on top, then judges the change."""
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
CLI = ROOT / "bin" / "cord-plg"


class Gate(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="gate-")
        self.addCleanup(self.tmp.cleanup)
        self.repo = Path(self.tmp.name) / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "gate@example.invalid")
        self.git("config", "user.name", "gate")
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith("CORD_PLG_")
                    and k not in ("GITHUB_BASE_REF", "CORD_GATE_APPROVED", "GITHUB_STEP_SUMMARY")}
        self.home = Path(self.tmp.name) / "home"
        self.home.mkdir()
        native_dir = Path(os.environ.get("PLG_TEST_NATIVE_DIR", ROOT / "bin"))
        self.native = (native_dir / "cord-plg-native").resolve()
        self.env.update(HOME=str(self.home), CORD_PLG_PREFIX=str(self.home / ".cord-plg"),
                        CORD_PLG_GATE_NATIVE=str(self.native), PYTHONDONTWRITEBYTECODE="1")

    def require_native(self):
        self.assertTrue(self.native.is_file() and os.access(self.native, os.X_OK),
                        "gate acceptance needs the current native binary; set PLG_TEST_NATIVE_DIR "
                        f"to its directory (looked for {self.native}); no PATH fallback or auto-build")

    def git(self, *args):
        subprocess.run(["git", "-C", str(self.repo), "-c", "commit.gpgsign=false", *args],
                       check=True, capture_output=True)

    def commit(self, checks=None, raw=None, message="change"):
        if checks is not None or raw is not None:
            (self.repo / ".cord").mkdir(exist_ok=True)
            (self.repo / ".cord/verify.json").write_text(raw if raw is not None else json.dumps({"commands": checks}))
        (self.repo / "work.txt").write_text(message)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def base(self, checks):
        self.commit(checks, message="base")
        self.git("checkout", "-q", "-b", "change")

    def gate(self, *args, env=None):
        if not env or "CORD_PLG_GATE_NATIVE" not in env:
            self.require_native()
        r = subprocess.run([str(CLI), "gate", "--json", *args], cwd=self.repo, capture_output=True, text=True,
                           env={**self.env, **(env or {})}, timeout=120)
        self.assertIn(r.returncode, (0, 1), r.stdout + r.stderr)
        out = json.loads(r.stdout)
        self.assertEqual(r.returncode == 0, out["result"] == "pass", out)
        return out

    def test_unchanged_checks_that_pass(self):
        self.base({"unit": "true", "lint": "test -f work.txt"})
        self.commit(message="feature")
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "pass", out)
        self.assertEqual([c["id"] for c in out["checks"]], ["lint", "unit"])
        self.assertTrue(all(c["output_sha256"].startswith("sha256:") for c in out["checks"]))

    def test_failing_check_fails(self):
        self.base({"unit": "grep -q ok work.txt"})
        self.commit(message="nothing here")
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "failed")
        self.assertIn("check 'unit' failed: exit 1", out["reasons"])

    def test_a_pipe_cannot_hide_a_failure(self):
        self.base({"unit": "false | cat"})
        self.commit()
        self.assertEqual(self.gate("--base", "main")["checks"][0]["exit_code"], 1)

    def test_removing_a_check_needs_approval(self):
        self.base({"unit": "true", "slow": "true"})
        self.commit({"unit": "true"}, message="drop slow")
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "failed")
        self.assertEqual(out["widenings"], [{"id": "slow", "change": "removed", "was": "true"}])
        self.assertEqual(self.gate("--base", "main", "--approved")["result"], "pass")

    def test_changing_a_check_needs_approval(self):
        self.base({"unit": "grep -q ok work.txt"})
        self.commit({"unit": "true"}, message="weaken")  # would pass only because the check was weakened
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "failed")
        self.assertEqual(out["widenings"][0]["change"], "changed")
        approved = self.gate("--base", "main", env={"CORD_GATE_APPROVED": "true"})
        self.assertEqual(approved["result"], "pass", approved)
        self.assertTrue(approved["approved"])

    def test_deleting_the_file_is_a_widening(self):
        self.base({"unit": "true"})
        (self.repo / ".cord/verify.json").unlink()
        self.commit(message="no checks")
        out = self.gate("--base", "main", "--approved")
        self.assertEqual(out["result"], "failed")  # approved, but nothing left to judge
        self.assertEqual(out["widenings"][0]["change"], "removed")
        self.assertTrue(any("no checks declared" in r for r in out["reasons"]))

    def test_adding_a_check_is_not_a_widening(self):
        self.base({"unit": "true"})
        self.commit({"unit": "true", "extra": "true"})
        out = self.gate("--base", "main")
        self.assertEqual((out["result"], out["widenings"]), ("pass", []))

    def test_first_declaration_passes_without_approval(self):
        self.base(None)
        self.commit({"unit": "true"})
        self.assertEqual(self.gate("--base", "main")["result"], "pass")

    def test_objects_scopes_mixed_and_representation_equivalence(self):
        self.base({"a": "true", "b": {"run": "true"},
                   "c": {"run": "true", "scope": "focused"},
                   "d": {"run": "true", "scope": "full"}})
        self.commit({"a": {"run": "true"}, "b": {"run": "true", "scope": "focused"},
                     "c": "true", "d": {"scope": "full", "run": "true"}})
        out = self.gate("--base", "main")
        self.assertEqual((out["result"], out["widenings"]), ("pass", []), out)
        self.assertEqual([c["scope"] for c in out["checks"]], ["focused"] * 3 + ["full"])
        self.assertEqual(list(self.home.iterdir()), [], "declaration reads wrote task state")

    def test_scope_changes_require_approval_but_adding_object_does_not(self):
        self.base({"unit": {"run": "true", "scope": "full"}})
        self.commit({"unit": "true", "extra": {"run": "true"}})
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "failed", out)
        self.assertEqual(out["widenings"], [{"id": "unit", "change": "changed",
            "was": {"run": "true", "scope": "full"}, "now": "true"}])
        self.assertEqual([c["id"] for c in out["checks"]], ["extra", "unit"])
        self.assertEqual(self.gate("--base", "main", "--approved")["result"], "pass")

    def test_invalid_entries_cannot_disappear_from_the_gate(self):
        self.base({"valid": "true"})
        for bad in ({"run": " "}, {"run": "true", "scope": "nightly"},
                    {"run": "true", "extra": 1}, 42, None):
            with self.subTest(bad=bad):
                self.commit({"valid": "true", "bad": bad})
                out = self.gate("--base", "main")
                self.assertEqual((out["result"], out["checks"]), ("failed", []), out)
        # A file containing JSON null is malformed, not an absent base file.
        self.git("checkout", "-q", "main")
        self.commit(raw="null", message="invalid base")
        self.git("checkout", "-q", "-b", "null-base")
        self.commit({"valid": "true"})
        self.assertEqual(self.gate("--base", "main")["result"], "failed")

    def test_fails_closed(self):
        self.base({"unit": "true"})
        self.commit(raw="{not json")
        self.assertTrue(any("not valid JSON" in r for r in self.gate("--base", "main")["reasons"]))
        self.commit(raw=json.dumps({"commands": {"unit": ""}}))
        self.assertTrue(any("must be" in r for r in self.gate("--base", "main")["reasons"]))

    def test_nothing_declared_fails(self):
        self.base(None)
        self.commit()
        out = self.gate("--base", "main")
        self.assertEqual(out["result"], "failed")
        self.assertTrue(any("no checks declared" in r for r in out["reasons"]))

    def test_uncommitted_changes_fail(self):
        self.base({"unit": "true"})
        self.commit()
        (self.repo / "work.txt").write_text("edited, not committed")
        self.assertTrue(any("committed code only" in r for r in self.gate("--base", "main")["reasons"]))

    def test_unresolvable_base_fails(self):
        self.base({"unit": "true"})
        self.commit()
        out = self.gate()  # no remote, no --base, no GITHUB_BASE_REF
        self.assertEqual(out["result"], "failed")
        self.assertTrue(any("merge base" in r for r in out["reasons"]))
        self.assertEqual(self.gate(env={"GITHUB_BASE_REF": "main"})["result"], "pass")

    def test_timeout_fails(self):
        self.base({"slow": "sleep 5"})
        self.commit()
        check = self.gate("--base", "main", "--timeout", "1")["checks"][0]
        self.assertEqual((check["exit_code"], check["timed_out"]), (124, True))

    def test_step_summary_and_text_output(self):
        self.require_native()
        self.base({"unit": "true"})
        self.commit()
        summary = Path(self.tmp.name) / "summary.md"
        r = subprocess.run([str(CLI), "gate", "--base", "main"], cwd=self.repo, capture_output=True, text=True,
                           env={**self.env, "GITHUB_STEP_SUMMARY": str(summary)}, timeout=60)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("cord gate: pass"))
        self.assertIn("### Cord gate: pass", summary.read_text())

    def test_unchanged_source_runs_fresh_without_personal_state(self):
        calls = Path(self.tmp.name) / "executions.txt"
        self.base({"unit": f"printf 'executed\\n' >> {shlex.quote(str(calls))}"})
        self.commit()
        misleading = {"CORD_PLG_WORK_ID": "not-a-registered-task"}
        first = self.gate("--base", "main", env=misleading)
        second = self.gate("--base", "main", env=misleading)
        self.assertEqual((first["result"], second["result"]), ("pass", "pass"))
        self.assertEqual(first["head"], second["head"])
        self.assertEqual(calls.read_text().splitlines(), ["executed", "executed"])
        self.assertEqual(list(self.home.iterdir()), [], "stateless gate wrote personal state")

    def test_missing_native_fails_closed_without_path_fallback(self):
        executed = Path(self.tmp.name) / "executed"
        self.base({"unit": f"touch {shlex.quote(str(executed))}"})
        self.commit()
        fake_bin = Path(self.tmp.name) / "path-bin"
        fake_bin.mkdir()
        fallback = fake_bin / "cord-plg-native"
        fallback.write_text(f"#!/bin/sh\ntouch {shlex.quote(str(executed))}\nexit 0\n")
        fallback.chmod(0o755)
        out = self.gate("--base", "main", env={
            "CORD_PLG_GATE_NATIVE": str(Path(self.tmp.name) / "missing-native"),
            "PATH": str(fake_bin) + os.pathsep + self.env.get("PATH", "")})
        self.assertEqual(out["result"], "failed")
        self.assertEqual(out["checks"], [])
        self.assertTrue(any("native verifier unavailable" in r for r in out["reasons"]), out)
        self.assertFalse(executed.exists(), "a check or PATH fallback ran without the selected native")

    def test_incomplete_or_contradictory_native_receipts_fail_closed(self):
        self.base({"unit": "true"})
        self.commit()
        coherent = {"id": "unit", "command": "true", "result": "pass", "kind": "cord-plg-verify",
                    "exit_code": 0, "duration_ms": 0, "output_sha256": "sha256:" + "0" * 64,
                    "output_tail": "", "timed_out": False, "pipefail": True,
                    "cancelled": False, "signal": None,
                    "recording": {"status": "not_applicable", "reason": "stateless"}}
        invalid = {}
        for field in ("result", "kind", "cancelled", "signal", "recording"):
            invalid["missing " + field] = {k: v for k, v in coherent.items() if k != field}
        for field, value in (("duration_ms", True), ("output_sha256", ""), ("result", "fail"),
                             ("cancelled", True), ("timed_out", True), ("signal", 15),
                             ("recording", {"status": "recorded"})):
            invalid["invalid " + field] = {**coherent, field: value}
        fake = Path(self.tmp.name) / "invalid-native"
        for name, receipt in invalid.items():
            with self.subTest(name=name):
                # Deliberately exit zero with an invalid receipt. This is only a
                # rejection control; every successful execution test uses native.
                fake.write_text("#!/bin/sh\nif [ \"${3:-}\" = verification-plan ]; then exec "
                                + shlex.quote(str(self.native)) + " \"$@\"; fi\n"
                                + "cat >/dev/null\nprintf '%s\\n' "
                                + shlex.quote(json.dumps(receipt)) + "\nexit 0\n")
                fake.chmod(0o755)
                out = self.gate("--base", "main", env={"CORD_PLG_GATE_NATIVE": str(fake)})
                self.assertEqual(out["result"], "failed", out)
                self.assertEqual(out["checks"], [], out)
                self.assertTrue(any("no usable receipt" in r for r in out["reasons"]), out)

    def test_native_sigterm_interrupts_partial_input_without_execution(self):
        self.require_native()
        executed = Path(self.tmp.name) / "partial-input-executed"
        command = f"touch {shlex.quote(str(executed))}"
        self.base({"unit": command})
        self.commit()
        proc = subprocess.Popen([str(self.native), "--mode", "json", "verify", "--stateless"],
                                cwd=self.repo, env=self.env, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            partial = json.dumps({"id": "unit", "command": command, "timeout_s": 60, "fresh": True})[:-1]
            proc.stdin.write(partial)
            proc.stdin.flush()
            time.sleep(0.1)
            self.assertIsNone(proc.poll(), "native did not wait for the remaining JSON input")
            proc.send_signal(signal.SIGTERM)
            # Keep stdin open: closing it here would hide an uninterruptible read.
            proc.wait(timeout=5)
            self.assertGreaterEqual(proc.returncode, 0, "native bypassed its installed signal handler")
            self.assertNotEqual(proc.returncode, 0, "incomplete input must not produce success")
            self.assertFalse(executed.exists(), "native executed an incomplete request")
            self.assertEqual(list(self.home.iterdir()), [])
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                stream.close()

    def test_sigterm_cancels_native_and_descendants_without_next_check(self):
        self.require_native()
        box = Path(self.tmp.name)
        ready, child_ready = box / "ready.json", box / "child.pid"
        native_pid, next_check = box / "native.pid", box / "next-check"
        fixture = box / "command.py"
        child_code = ("import os, signal, sys, time; from pathlib import Path; "
                      "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
                      "Path(sys.argv[1]).write_text(str(os.getpid())); time.sleep(90)")
        fixture.write_text(
            "import json, os, subprocess, sys, time\nfrom pathlib import Path\n"
            f"child = subprocess.Popen([sys.executable, '-c', {child_code!r}, {str(child_ready)!r}])\n"
            f"while not Path({str(child_ready)!r}).exists(): time.sleep(0.02)\n"
            f"Path({str(ready)!r}).write_text(json.dumps({{'command': os.getpid(), "
            "'grandchild': child.pid, 'group': os.getpgrp()}))\n"
            "time.sleep(90)\n")
        # exec keeps this PID as the real native verifier; no receipt is mocked.
        wrapper = box / "native-wrapper"
        wrapper.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$$\" > {shlex.quote(str(native_pid))}\n"
                           f"exec {shlex.quote(str(self.native))} \"$@\"\n")
        wrapper.chmod(0o755)
        self.base({"a-blocked": f"{shlex.quote(sys.executable)} {shlex.quote(str(fixture))}",
                   "z-next": f"touch {shlex.quote(str(next_check))}"})
        self.commit()
        unrelated = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(90)"],
                                     start_new_session=True)
        proc = subprocess.Popen([str(CLI), "gate", "--json", "--base", "main", "--timeout", "60"],
                                cwd=self.repo, env={**self.env, "CORD_PLG_GATE_NATIVE": str(wrapper)},
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                start_new_session=True)
        owned = None
        try:
            deadline = time.monotonic() + 15
            while not ready.exists() and proc.poll() is None and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertTrue(ready.exists(), "native command and grandchild did not reach readiness")
            owned = json.loads(ready.read_text())
            pid = int(native_pid.read_text())
            self.assertTrue(self.running(pid), "the real native was not running before cancellation")
            self.assertTrue(all(self.running(owned[k]) for k in ("command", "grandchild")))
            # Only the gate receives SIGTERM. It must forward to native, which owns cleanup.
            proc.send_signal(signal.SIGTERM)
            stdout, stderr = proc.communicate(timeout=20)
            self.assertEqual(proc.returncode, 1, stdout + stderr)
            out = json.loads(stdout)
            self.assertEqual(out["result"], "failed", out)
            self.assertEqual([c["id"] for c in out["checks"]], ["a-blocked"], out)
            self.assertEqual((out["checks"][0]["exit_code"], out["checks"][0]["cancelled"]), (143, True))
            self.assertFalse(out["checks"][0]["timed_out"], out)
            self.assertTrue(any("gate cancelled" in r for r in out["reasons"]), out)
            self.assertFalse(next_check.exists(), "gate continued to the next check after SIGTERM")
            self.assertFalse(self.running(pid), "native verifier survived the gate")
            self.assertFalse(self.running(owned["command"]), "command survived cancellation")
            self.assertFalse(self.running(owned["grandchild"]), "TERM-ignoring grandchild survived")
            self.assertIsNone(unrelated.poll(), "cancellation killed an unrelated process")
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGTERM)
                try:
                    proc.communicate(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
            # Cleanup owns only the two process groups created by this test and the
            # command group reported by its fixture; it never scans/kills by name.
            if owned is None and ready.exists():
                owned = json.loads(ready.read_text())
            if owned and any(self.running(owned[k]) for k in ("command", "grandchild")):
                try:
                    os.killpg(owned["group"], signal.SIGKILL)
                except ProcessLookupError:
                    pass
            for process in (proc, unrelated):
                if process.poll() is None:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                process.wait(timeout=5)
            for stream in (proc.stdout, proc.stderr):
                stream.close()

    @staticmethod
    def running(pid):
        # A dead descendant can briefly remain a zombie until the platform reaps it.
        state = subprocess.run(["ps", "-p", str(pid), "-o", "stat="],
                               capture_output=True, text=True, check=False)
        if state.returncode not in (0, 1) or state.stderr.strip():
            raise RuntimeError(f"cannot establish process state for {pid}: {state.stderr}")
        return bool(state.stdout.strip()) and not state.stdout.lstrip().startswith("Z")


if __name__ == "__main__":
    unittest.main(verbosity=2)
