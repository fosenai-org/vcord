#!/usr/bin/env python3
"""Public CLI/MCP refusal observations; optional native pair, no global writes."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class Refusal(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="save-refusal-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.prefix = self.root / "prefix"
        self.prefix.mkdir(mode=0o700)
        (self.prefix / "home").mkdir()
        shutil.copytree(ROOT / "bin", self.prefix / "bin")
        (self.prefix / "owner").write_text("kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=refusal\n")
        if os.environ.get("PLG_TEST_NATIVE_DIR"):
            for name in ("cord-plg-native", "cord-plg-bootstrap"):
                dest = self.prefix / "bin" / name
                shutil.copy2(Path(os.environ["PLG_TEST_NATIVE_DIR"]) / name, dest)
                dest.with_name(name + ".sha256").write_text(hashlib.sha256(dest.read_bytes()).hexdigest() + "\n")
            subprocess.run([sys.executable, str(ROOT / "tests/acceptance/fixtures/native-prefix-manifest.py"), str(self.prefix)], check=True)
        self.work = self.root / "work"
        self.work.mkdir()
        for args in (["init", "-q"], ["config", "user.name", "fixture"],
                     ["config", "user.email", "fixture@example.invalid"],
                     ["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "base"]):
            subprocess.run(["git", "-C", str(self.work), *args], check=True)
        self.env = {**os.environ, "CORD_PLG_PREFIX": str(self.prefix), "TMPDIR": str(self.root)}
        self.env.pop("CORD_PLG_LEDGER_ORIGIN", None)
        self.env.pop("CORD_PLG_NATIVE_COMPAT", None)
        self.cli = str(self.prefix / "bin/cord-plg")
        self.ledger = self.prefix / "ledger/projections.jsonl"

    def call(self, args, payload="", extra=None):
        return subprocess.run([self.cli, *args], input=payload, text=True,
                              capture_output=True, cwd=self.work,
                              env={**self.env, **(extra or {})}, timeout=30)

    def rows(self):
        return [json.loads(l) for l in self.ledger.read_text().splitlines()] if self.ledger.exists() else []

    def stats(self, *args):
        r = self.call(["--json", "memory", "stats", *args])
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)["saves"]

    def reject(self, payload, *args):
        before = len(self.rows())
        r = self.call(["--json", "memory", "save", *args], payload)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(json.loads(r.stdout)["result"], "failed")
        rows = self.rows()[before:]
        self.assertEqual(len(rows), 1, rows)
        self.assertEqual(rows[0]["kind"], "refusal")
        return rows[0]

    def test_full_merge_nested_and_privacy(self):
        self.assertEqual(self.reject('{"SECRET_KEY_ABC":1}', "--merge")["reason"], "fields_unknown_key")
        self.assertEqual(self.reject('{"objective":[]}', "--merge")["reason"], "field_invalid")
        self.assertEqual(self.reject('{"objective":[] }')["reason"], "field_invalid")
        self.assertEqual(self.reject('{"unresolved_done":[{"text":"secret"}]}', "--merge")["reason"], "evidence_required")
        r = self.call(["memory", "save", "--merge"], "[]")
        self.assertEqual(r.returncode, 1)
        self.assertEqual(len(self.rows()), 5)
        out = self.root / "export.json"
        r = self.call(["--json", "memory", "export", str(out)])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("SECRET_KEY_ABC", out.read_text())
        self.assertEqual(self.stats()["refusal_rate"], 1.0)

    def test_success_legacy_auto_and_time_window(self):
        r = self.call(["--json", "memory", "save"], '{"objective":"goal"}')
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.reject("[]", "--merge")
        r = self.call(["--json", "memory", "save", "--auto"])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        with self.ledger.open("a") as f:
            for row in ({"kind":"checkpoint", "origin":"memory_save"},
                        {"kind":"refusal", "origin":"auto_save", "save_outcome_version":1, "reason":"other"},
                        {"kind":"refusal", "origin":"memory_save", "save_outcome_version":1, "reason":"other", "ts":"2000-01-01T00:00:00Z"}):
                f.write(json.dumps(row) + "\n")
        s = self.stats()
        self.assertEqual(s["refusal_rate"], round(2/3, 4))
        self.assertEqual(s["refusal_observation"]["legacy_successes_excluded"], 1)
        self.assertEqual(self.stats("1")["refusal_rate"], .5)

    def test_empty_and_legacy_only_unknown(self):
        self.assertIsNone(self.stats()["refusal_rate"])
        self.ledger.parent.mkdir(exist_ok=True)
        self.ledger.write_text('{"kind":"checkpoint","origin":"memory_save"}\n')
        self.assertIsNone(self.stats()["refusal_rate"])

    def test_native_unknown_error_and_unowned_alias_do_not_claim_refusal(self):
        # Exercise the real save route, not the retired Python recorder.
        # No Git basis is available here: this is an indeterminate save error,
        # not evidence of a known policy refusal.
        outside = self.root / "outside"
        outside.mkdir()
        r = subprocess.run([self.cli, "--json", "memory", "save"],
                           input='{"objective":"goal"}', text=True,
                           capture_output=True, cwd=outside, env=self.env, timeout=30)
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        reply = json.loads(r.stdout)
        self.assertEqual(reply["result"], "failed")
        self.assertTrue(reply.get("reason"), reply)
        self.assertEqual(len(self.rows()), 1, self.rows())
        self.assertEqual(self.rows()[0]["kind"], "save_error")
        self.assertIsNone(self.stats()["refusal_rate"])
        self.assertEqual(self.stats()["refusal_observation"]["indeterminate_errors_excluded"], 1)

        # Unknown origins are privacy-reduced by the same native recorder.
        r = self.call(["--json", "memory", "save", "--merge"],
                      '{"SECRET_KEY_ABC":1}', {"CORD_PLG_LEDGER_ORIGIN":"SECRET"})
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(self.rows()[-1]["origin"], "other")
        self.assertNotIn("SECRET", self.ledger.read_text())

        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        before = self.ledger.read_bytes()
        r = self.call(["--json", "memory", "save", "--merge"], "[]",
                      {"CORD_PLG_PREFIX":str(alias / "prefix")})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(before, self.ledger.read_bytes())
        unowned = self.root / "unowned"
        unowned.mkdir()
        retained = unowned / "retained"
        retained.write_bytes(b"existing unowned data")
        r = self.call(["--json", "memory", "save", "--merge"], "[]",
                      {"CORD_PLG_PREFIX":str(unowned)})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        # The public CLI already initializes its Git cache before save admission.
        # The recorder contract forbids ledger writes or changing existing data;
        # it does not promise that the whole CLI leaves an empty directory.
        self.assertFalse((unowned / "ledger").exists())
        self.assertEqual(retained.read_bytes(), b"existing unowned data")
        owner = b"kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n\xff"
        (unowned / "owner").write_bytes(owner)
        r = self.call(["--json", "memory", "save", "--merge"], "[]",
                      {"CORD_PLG_PREFIX":str(unowned)})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertFalse((unowned / "ledger").exists())
        self.assertEqual((unowned / "owner").read_bytes(), owner)
        self.assertEqual(retained.read_bytes(), b"existing unowned data")

    def test_phase_refused_but_saved_and_legacy_delegation(self):
        payload = {"objective":"goal", "constraints":[], "stage":"draft", "unresolved":[], "evidenceRefs":[], "next":"work"}
        for phase in ("frame", "execute"):
            r = self.call(["--json", "memory", "save"], json.dumps({**payload, "phase":phase}))
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(json.loads(r.stdout)["workflow"]["refused"])
        self.assertEqual(self.stats()["refusals"], 0)
        self.assertEqual(self.stats()["phase_refusals"], 1)
        self.assertEqual(self.stats()["refusal_observation"]["successes"], 2)
        row = self.reject("plain summary", "--phase", "frame")
        self.assertEqual(row["reason"], "workflow_phase_needs_fields")

    def test_unwritable_or_symlink_ledger_preserves_refusal(self):
        self.ledger.parent.mkdir()
        self.ledger.mkdir()
        r = self.call(["--json", "memory", "save", "--merge"], "[]")
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["reason"], "fields_json_invalid")
        self.ledger.rmdir()
        sentinel = self.root / "sentinel"
        sentinel.write_text("unchanged")
        self.ledger.symlink_to(sentinel)
        r = self.call(["--json", "memory", "save", "--merge"], "[]")
        self.assertEqual(r.returncode, 1)
        self.assertEqual(sentinel.read_text(), "unchanged")
        self.ledger.unlink()
        os.mkfifo(self.ledger)
        r = self.call(["--json", "memory", "save", "--merge"], "[]")
        self.assertEqual(r.returncode, 1)
        self.ledger.unlink()
        self.ledger.parent.chmod(0o500)
        try:
            r = self.call(["--json", "memory", "save", "--merge"], "[]")
            self.assertEqual(r.returncode, 1)
            self.assertEqual(json.loads(r.stdout)["reason"], "fields_json_invalid")
            if os.geteuid() != 0:
                self.assertFalse(self.ledger.exists())
        finally:
            self.ledger.parent.chmod(0o700)

    def test_mcp_validation_and_cli_refusal_once(self):
        requests = [{"jsonrpc":"2.0", "id":i, "method":"tools/call",
                     "params":{"name":"memory_save", "arguments":{"workspace":str(self.work), **args}}}
                    for i,args in enumerate(({"fields":{"SECRET_KEY_ABC":1}}, {"stage_note":3}), 1)]
        r = self.call(["mcp"], "\n".join(json.dumps(x) for x in requests)+"\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        replies = [json.loads(l) for l in r.stdout.splitlines()]
        self.assertTrue(all(x["result"]["isError"] for x in replies), replies)
        self.assertEqual(len(self.rows()), 2, self.rows())
        self.assertEqual({r["reason"] for r in self.rows()}, {"fields_unknown_key", "field_invalid"})
        self.assertNotIn("SECRET_KEY_ABC", self.ledger.read_text())

    def mcp_saves(self, *arguments):
        requests = [{"jsonrpc":"2.0", "id":i, "method":"tools/call",
                     "params":{"name":"memory_save", "arguments":{"workspace":str(self.work), **args}}}
                    for i, args in enumerate(arguments, 1)]
        r = self.call(["mcp"], "\n".join(json.dumps(x) for x in requests)+"\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        return [json.loads(l)["result"] for l in r.stdout.splitlines()]

    def test_closing_names_the_list_before_the_save_and_refusals_list_open_items(self):
        # Seen in the continuity benchmark: about one save in five was refused
        # while closing items (a shifted second index, a paraphrased text), and
        # the refusal did not say what was open.
        r = self.call(["--json", "memory", "save"], json.dumps({
            "objective": "goal", "constraints": [], "stage": "s", "next": "n", "evidenceRefs": [],
            "unresolved": ["Add CRC checksums to SSTable blocks", "b", "Write the WAL rotation tests", "d"]}))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        replies = self.mcp_saves(
            {"unresolved_done": [{"index": 1, "evidence": {"locator": "x"}},
                                 {"index": 3, "text": "d", "evidence": {"locator": "y"}}]},
            {"unresolved_done": [{"text": "add crc checksums to sstable", "evidence": {"locator": "z"}}]},
            {"unresolved_done": [{"text": "nothing like it", "evidence": {"locator": "z"}}]})
        self.assertFalse(replies[0].get("isError"), replies[0])
        self.assertFalse(replies[1].get("isError"), replies[1])
        self.assertTrue(replies[2]["isError"])
        text = replies[2]["content"][0]["text"]
        self.assertIn("unresolved_item_not_found", text)
        self.assertIn("open items: [0] Write the WAL rotation tests", text)

    def test_inherited_evidence_past_the_limit_keeps_the_newest(self):
        r = self.call(["--json", "memory", "save"], json.dumps({
            "objective": "goal", "constraints": [], "stage": "s", "next": "n", "unresolved": ["u"],
            "evidenceRefs": [{"locator": "e%d" % i} for i in range(32)]}))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        reply = self.mcp_saves({"unresolved_done": [{"index": 0, "evidence": {"locator": "new"}}]})[0]
        self.assertFalse(reply.get("isError"), reply)
        if os.environ.get("PLG_TEST_NATIVE_DIR"):
            self.assertIn("kept the newest 32 evidence refs; 1 older", reply["content"][0]["text"])
        r = self.call(["--json", "memory", "show"])
        refs = json.loads(r.stdout)["capsule"]["fields"]["evidenceRefs"]["value"]
        self.assertEqual([x["locator"] for x in refs][:1] + [refs[-1]["locator"]], ["e1", "new"])
        self.assertEqual(len(refs), 32)

    def test_mcp_binds_evidence_instead_of_refusing(self):
        # Agents name evidence; Cord binds it. The d11 benchmark lost three saves
        # to bare-string refs and mistyped hashes.
        (self.work / "result.txt").write_text("ok\n")
        digest = "sha256:" + hashlib.sha256(b"ok\n").hexdigest()
        hexonly = "ab" * 32
        replies = self.mcp_saves(
            {"fields": {"evidenceRefs": ["result.txt"]}, "stage_note": "a"},
            {"fields": {"evidenceRefs": [{"locator": "result.txt", "sha256": "not-a-hash"}]}, "stage_note": "b"},
            {"fields": {"evidenceRefs": [{"locator": "make test", "sha256": hexonly.upper()}]}, "stage_note": "c"},
            {"fields": {"evidenceRefs": [{"locator": "make test", "sha256": "bad"}]}, "stage_note": "d"},
            {"fields": {"evidenceRefs": [{"note": "no locator"}]}, "stage_note": "e"},
            {"fields": {"evidenceRefs": [{"locator": str(self.root / "prefix" / "owner"), "sha256": "bad"}]}, "stage_note": "f"})
        self.assertEqual([bool(r.get("isError")) for r in replies], [False] * 4 + [True, False], replies)
        texts = [r["content"][0]["text"] for r in replies]
        self.assertIn("ignored sha256 for 'make test'", texts[3])
        self.assertTrue(texts[4].startswith("not saved — field_invalid:evidenceRefs:"), texts[4])
        self.assertIn('"locator"', texts[4])
        self.assertIn("ignored sha256", texts[5])  # outside the workspace: never hashed
        self.assertEqual([r["reason"] for r in self.rows() if r["kind"] == "refusal"], ["field_invalid"])
        caps = [json.loads(Path(r["structuredContent"]["capsule_locator"][len("file://"):]).read_text())
                for i, r in enumerate(replies) if i in (0, 1, 2)]
        refs = [c["fields"]["evidenceRefs"]["value"][0] for c in caps]
        self.assertEqual(refs[0], {"locator": "result.txt", "sha256": digest})
        self.assertEqual(refs[1], {"locator": "result.txt", "sha256": digest})
        self.assertEqual(refs[2], {"locator": "make test", "sha256": "sha256:" + hexonly})

    def merge(self, payload):
        r = self.call(["--json", "memory", "save", "--merge"], json.dumps(payload))
        return r.returncode, json.loads(r.stdout)

    def test_small_changes_save_after_the_state_outgrows_the_request_limit(self):
        # The continuity benchmark (d6, Cord arm): auto-saves grew the
        # continuation past 8 KB, and every later agent save was refused as
        # too large, however small. Only the request is limited, not the state.
        note = "constraint " + "x" * 380
        for batch in range(4):
            rc, out = self.merge({"constraints_add": [f"{batch}-{i} {note}" for i in range(8)]})
            self.assertEqual(rc, 0, out)
        rc, out = self.merge({"unresolved_add": ["fix the  range tombstone\ncompaction bug", "write docs"]})
        self.assertEqual(rc, 0, out)
        capsule = Path(out["capsule_locator"][len("file://"):]).read_bytes()
        self.assertGreater(len(capsule), 8192)

        # Review four: this is a separate composed route from --merge. The
        # Python shell must retain COMPOSED_SAVE together with the file-store
        # SKIP_MANUAL_COVERAGE marker after integrating the two branches.
        auto = self.call(["--json", "memory", "save", "--auto"])
        self.assertEqual(auto.returncode, 0, auto.stdout + auto.stderr)
        saved = json.loads(auto.stdout)
        self.assertEqual(saved["result"], "pass", saved)
        auto_path = (saved["capsule_locator"][len("file://"):]
                     if "capsule_locator" in saved else saved["capsule_path"])
        auto_capsule = json.loads(Path(auto_path).read_bytes())
        self.assertEqual(len(auto_capsule["fields"]["constraints"]["value"]), 32)

        rc, out = self.merge({"stage_note": "engine done"})
        self.assertEqual((rc, out["result"]), (0, "pass"), out)
        # index and text together, spacing different from what was stored
        rc, out = self.merge({"unresolved_done": [{"index": 0, "text": "fix the range tombstone compaction bug",
                                                   "evidence": {"locator": "engine_test.go"}}]})
        self.assertEqual((rc, out["result"]), (0, "pass"), out)
        # index and text naming different items: refused, nothing closed
        rc, out = self.merge({"unresolved_done": [{"index": 0, "text": "something else",
                                                   "evidence": {"locator": "x"}}]})
        self.assertEqual((rc, out["reason"]), (1, "unresolved_item_not_found"), out)
        # the request itself is still limited
        rc, out = self.merge({"stage_note": "y" * 9000})
        self.assertEqual((rc, out["reason"]), (1, "summary_too_large"), out)

    def test_legacy_cli_argument_remains_parse_only(self):
        native = self.prefix / "bin/cord-plg-native"
        if not native.exists():
            self.skipTest("requires native pair")
        retired = self.root / "retired-cli"
        marker = self.root / "retired-cli-called"
        retired.write_text('#!/bin/sh\ntouch "' + str(marker) + '"\nexit 99\n')
        retired.chmod(0o700)
        r = subprocess.run([str(native), "--prefix", str(self.prefix),
                            "--legacy-cli", str(retired), "--mode", "json", "merge"],
                           input="[]", text=True, capture_output=True,
                           cwd=self.work, env=self.env, timeout=30)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(json.loads(r.stdout)["reason"], "fields_json_invalid")
        self.assertFalse(marker.exists())
        self.assertEqual(len(self.rows()), 1, self.rows())

    def test_native_refusal_does_not_start_python(self):
        if not os.environ.get("PLG_TEST_NATIVE_DIR"):
            self.skipTest("native pair not selected")
        blocked = self.root / "blocked-python"
        blocked.mkdir()
        marker = self.root / "python-was-called"
        for name in ("python", "python3"):
            path = blocked / name
            path.write_text('#!/bin/sh\nprintf called >> "$PLG_PYTHON_MARKER"\nexit 99\n')
            path.chmod(0o700)
        r = self.call(["--json", "memory", "save", "--merge"], "[]",
                      {"PATH":str(blocked)+os.pathsep+self.env["PATH"], "PLG_PYTHON_MARKER":str(marker)})
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(json.loads(r.stdout)["reason"], "fields_json_invalid")
        self.assertFalse(marker.exists())
        self.assertEqual(len(self.rows()), 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
