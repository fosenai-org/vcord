#!/usr/bin/env python3
"""Actual stats adapter under injected native transport failures, not classifier parity.

No installed prefix, compiler or Python session oracle is used. The two stalled
children exercise the production 10-second exchange deadline without changing it.
The empty store reply only isolates this adapter test; real store semantics are
covered by management/archive/GC acceptance against the native executable.
"""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
RULE_SHA = "sha256:" + "a" * 64
FAKE = r'''
import json, os, sys, time
with open(LOG, "a", encoding="utf-8") as stream:
    stream.write(json.dumps({"argv": sys.argv[1:], "pid": os.getpid()}) + "\n")
def emit(value):
    sys.stdout.buffer.write(json.dumps(value).encode() + b"\n")
    sys.stdout.buffer.flush()
if sys.argv[-1:] == ["store-query"]:
    request = json.load(sys.stdin)
    assert request == ({"operation": "inventory"} if MODE == "capsules-for-full"
                       else {"operation": "inventory", "scope": "capsules"})
    value = {"result": "pass", "operation": "inventory", "read_only": True,
             "scope": "full" if MODE == "full-for-capsules" else "capsules", "nodes": {}}
    if MODE == "missing-store-scope": value.pop("scope")
    emit(value)
    sys.exit(0)
if MODE == "half-header":
    sys.stdout.buffer.write(b'{"rules_available":')
    sys.stdout.buffer.flush()
    time.sleep(60)
header = {"rules_available": True, "rules_sha256": RULE_SHA}
if MODE == "bad-sha": header["rules_sha256"] = "sha256:not-a-digest"
if MODE == "missing-sha": header.pop("rules_sha256")
if MODE == "bad-availability": header["rules_available"] = 1
emit(header)
if MODE == "no-read": time.sleep(60)
for index, line in enumerate(sys.stdin.buffer):
    event = json.loads(line)
    if MODE == "truncated" and index == 1:
        sys.stdout.buffer.write(b'{"recognized":')
        sys.stdout.buffer.flush()
        sys.exit(0)
    if MODE == "bad-recognized":
        emit({"recognized": "true"})
    elif MODE == "contradictory-error":
        emit({"recognized": True, "error": "invalid event"})
    elif MODE == "event-error" and index == 1:
        emit({"recognized": False, "error": "invalid event"})
    else:
        emit({"recognized": event["command"].startswith("recognized")})
if MODE == "extra-tail": emit({"recognized": True})
sys.exit(7 if MODE == "nonzero" else 0)
'''


def snapshot(root):
    return {str(p.relative_to(root)): (stat.S_IMODE(p.stat().st_mode),
            hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else None)
            for p in root.rglob("*")}


class StatsTransport(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="cord-stats-transport-")
        self.addCleanup(self.temp.cleanup)
        # Session metadata records physical workspace paths, as the product
        # does; macOS /var and /private/var must not become different scopes.
        self.base = Path(self.temp.name).resolve()
        self.prefix = self.base / "prefix"
        self.workspace = self.base / "workspace"
        self.workspace.mkdir()
        library = self.prefix / "bin/lib"
        library.mkdir(parents=True)
        shutil.copyfile(ROOT / "bin/lib/plg-store-query.py", library / "plg-store-query.py")
        self.oracle_marker = self.base / "forbidden-oracle-import"
        (library / "plg-session.py").write_text(
            "from pathlib import Path\nPath(" + repr(str(self.oracle_marker))
            + ").write_text('unexpected fallback')\nraise RuntimeError('oracle forbidden')\n")
        self.calls = self.base / "native-calls.jsonl"

    def events(self, *, large=False):
        rows = [{"kind": "tool", "name": "Bash", "command": command,
                 "exit_code": code, "output_tail": "x" * (1024 * 1024 if large else 1)}
                for command, code in (("recognized-pass", 0), ("recognized-fail", 1), ("plain", 0))]
        folder = self.prefix / "sessions/observed"
        folder.mkdir(parents=True)
        (folder / "meta.json").write_text(json.dumps({"workspace": str(self.workspace)}))
        (folder / "events.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))

    def bootstrap(self, mode):
        path = self.prefix / "bin/cord-plg-bootstrap"
        source = ("#!" + sys.executable + "\nMODE = " + repr(mode)
                  + "\nLOG = " + repr(str(self.calls)) + "\nRULE_SHA = " + repr(RULE_SHA) + "\n" + FAKE)
        path.write_text(source)
        path.chmod(0o700)
        Path(str(path) + ".sha256").write_text(hashlib.sha256(path.read_bytes()).hexdigest() + "\n")

    def invoke(self, mode="normal", *, large=False):
        self.events(large=large)
        if mode != "absent":
            self.bootstrap(mode)
        before = snapshot(self.prefix)
        env = dict(os.environ, CORD_PLG_STATS_CWD=str(self.workspace), PYTHONDONTWRITEBYTECODE="1")
        process = subprocess.Popen(
            ["sh", "-c", '. "$1"; plg_ledger_stats "$2" json 0', "stats-test",
             str(ROOT / "bin/lib/plg-ledger.sh"), str(self.prefix)],
            cwd=self.workspace, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            start_new_session=True)
        try:
            stdout, stderr = process.communicate(timeout=18)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            self.fail("stats exceeded its production exchange/cleanup deadlines")
        result = json.loads(stdout)
        self.assertEqual(snapshot(self.prefix), before, "stats wrote to its prefix")
        self.assertFalse(self.oracle_marker.exists(), "native failure fell back to the Python oracle")
        calls = [json.loads(line) for line in self.calls.read_text().splitlines()] if self.calls.exists() else []
        if mode in ("absent", "full-for-capsules", "missing-store-scope"):
            self.assertNotEqual(process.returncode, 0, stdout)
            self.assertEqual((result["command"], result["result"]), ("memory_stats", "failed"))
            self.assertTrue(result["reason"])
            self.assertEqual(len(calls), 0 if mode == "absent" else 1)
            if mode != "absent":
                self.assertEqual(result["reason"], "native_store_scope_mismatch")
            self.assertNotIn("diagnostics", result)
            return result
        self.assertEqual(process.returncode, 0, stderr.decode(errors="replace"))
        self.assertEqual((result["command"], result["result"]), ("memory_stats", "pass"))
        self.assertEqual(len(calls), 2)
        for call, (origin, operation) in zip(calls, (("memory_store", "store-query"),
                                                    ("memory_stats", "classify-reports"))):
            self.assertEqual(call["argv"], [origin, "1", "0", str(self.prefix), "--",
                "--prefix", str(self.prefix), "--mode", "json", operation])
            with self.assertRaises(ProcessLookupError):
                os.kill(call["pid"], 0)
        self.assertEqual(result["diagnostics"], {k: v for k, v in result["diagnostics_here"].items()
                                               if k != "workspace"})
        self.assertEqual(result["diagnostics"]["bash_calls"], 3)
        return result["diagnostics"]

    def unknown(self, mode, *, large=False):
        result = self.invoke(mode, large=large)
        self.assertIsNone(result["report_recognized_bash_calls"])
        self.assertIsNone(result["report_recognition_rate"])
        self.assertIsNone(result["report_rules_sha256"])
        self.assertTrue(result["report_classification_error"])

    def test_normal_batch_once_and_read_only(self):
        result = self.invoke()
        self.assertEqual(result["report_recognized_bash_calls"], 2)
        self.assertEqual(result["report_recognition_rate"], round(2 / 3, 4))
        self.assertEqual(result["report_rules_sha256"], RULE_SHA)
        self.assertIsNone(result["report_classification_error"])

    def test_missing_native_does_not_import_oracle(self):
        self.invoke("absent")

    def test_stats_requires_exact_capsule_scope(self):
        for mode in ("full-for-capsules", "missing-store-scope"):
            with self.subTest(mode=mode):
                self.calls.unlink(missing_ok=True)
                if (self.prefix / "sessions").exists():
                    shutil.rmtree(self.prefix / "sessions")
                self.invoke(mode)

    def test_gc_rejects_capsule_scope_as_full_inventory(self):
        self.bootstrap("capsules-for-full")
        spec = importlib.util.spec_from_file_location("gc_scope_test", ROOT / "bin/lib/plg-memory-gc.py")
        gc = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(gc)
        before = snapshot(self.prefix)
        with self.assertRaisesRegex(gc.Incomplete, "native_store_scope_mismatch"):
            gc.Scan(str(self.prefix)).inventory()
        self.assertEqual(snapshot(self.prefix), before)

    def test_partial_header_has_real_deadline(self):
        self.unknown("half-header")

    def test_child_not_reading_large_request_has_real_deadline(self):
        self.unknown("no-read", large=True)

    def test_truncated_reply_discards_earlier_recognition(self):
        self.unknown("truncated")

    def test_extra_tail_discards_earlier_recognition(self):
        self.unknown("extra-tail")

    def test_invalid_grammar_digest_is_unknown(self):
        self.unknown("bad-sha")

    def test_missing_grammar_digest_is_unknown(self):
        self.unknown("missing-sha")

    def test_wrong_header_type_is_unknown(self):
        self.unknown("bad-availability")

    def test_nonzero_exit_discards_earlier_recognition(self):
        self.unknown("nonzero")

    def test_non_boolean_recognition_is_unknown(self):
        self.unknown("bad-recognized")

    def test_contradictory_error_is_unknown(self):
        self.unknown("contradictory-error")

    def test_event_error_preserves_observed_counts_but_suppresses_rate(self):
        result = self.invoke("event-error")
        self.assertEqual(result["report_recognized_bash_calls"], 1)
        self.assertEqual(result["session_read_errors"], 1)
        self.assertIsNone(result["report_recognition_rate"])
        self.assertIsNone(result["report_classification_error"])


if __name__ == "__main__":
    unittest.main()
