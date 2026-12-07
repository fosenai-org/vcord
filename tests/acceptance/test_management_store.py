#!/usr/bin/env python3
"""Management selection and refusal through the real CLI in owned prefixes.

Archive resolution and GC graph/race controls remain in their existing suites.
This file checks only the consumer seam, not a second store implementation.
"""
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "management_fixture", ROOT / "tests/acceptance/h5-declared-conservation.py")
fixture = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fixture)


class ManagementStore(unittest.TestCase):
    def setUp(self):
        self.fx = fixture.OwnedPrefixFixture()
        self.addCleanup(self.fx.close)
        self.fx.env.pop("CORD_PLG_WORK_ID", None)
        self.fields = copy.deepcopy(fixture.CASES[0])
        self.fields.pop("target")

    def save(self, label):
        fields = {**self.fields, "objective": label, "stage": label,
                  "constraints": ["preserve " + label]}
        return self.fx.save_declared(fields)

    def native_start(self):
        process = subprocess.run(
            [str(self.fx.prefix / "bin/cord-plg-native"), "--prefix",
             str(self.fx.prefix), "--mode", "json", "start"],
            cwd=self.fx.workspace, env=self.fx.env, input="", text=True,
            capture_output=True, timeout=30)
        self.assertEqual(process.returncode, 0, process.stdout + process.stderr)
        result = json.loads(process.stdout)
        self.assertEqual(result["mode"], "resume", result)
        return result["continuation"]["capsule_sha256"]

    def test_show_and_compose_follow_bound_task_selection(self):
        # Native scope is stable across branch/HEAD changes. Distinct tasks in
        # one workspace use runtime-created IDs and the existing process
        # binding; management must not choose the first pointer for this cwd.
        first, second = (
            json.loads(self.fx.run("--json", "start", "--new-task").stdout)["work_id"]
            for _ in range(2))
        self.assertNotEqual(first, second)
        tasks = ((first, "first task"), (second, "second task"))
        for work_id, label in tasks:
            self.fx.env["CORD_PLG_WORK_ID"] = work_id
            self.save(label)
        for work_id, label in tasks:
            with self.subTest(work_id=work_id):
                self.fx.env["CORD_PLG_WORK_ID"] = work_id
                expected = self.native_start()
                shown = json.loads(self.fx.run("--json", "memory", "show").stdout)
                raw = Path(shown["capsule_path"]).read_bytes()
                self.assertEqual("sha256:" + hashlib.sha256(raw).hexdigest(), expected)
                self.assertEqual(shown["capsule"]["work_id"], work_id)
                self.assertEqual(shown["capsule"]["fields"]["objective"]["value"], label)
                self.assertIn(label, self.fx.run("memory", "show").stdout)
                self.fx.run("--json", "memory", "revoke", "--objective", "edited " + label)
                current = self.fx.show()
                self.assertEqual(current["fields"]["objective"]["value"], "edited " + label)
                self.assertEqual(current["fields"]["constraints"]["value"], ["preserve " + label])
                self.assertEqual(current["lineage"]["parent_capsule_sha256"], expected)

    def assert_management_refuses_without_store_changes(self):
        before = self.fx.store_snapshot()
        commands = (("ls",), ("show",), ("stats",),
                    ("export", str(self.fx.box / "refused-export.json")),
                    ("gc", "--dry-run"), ("prune", "--dry-run"))
        for command in commands:
            with self.subTest(command=command):
                result = self.fx.run("--json", "memory", *command, check=False)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                # A failure must remain visible, even if presentation uses
                # stderr instead of emitting a JSON object.
                self.assertTrue((result.stdout + result.stderr).strip())
                self.assertEqual(self.fx.store_snapshot(), before)

    def test_missing_native_has_no_python_store_fallback(self):
        self.save("native required")
        native = self.fx.prefix / "bin/cord-plg-native"
        retained = self.fx.box / "retained-native"
        native.rename(retained)
        self.assert_management_refuses_without_store_changes()

    def test_native_digest_mismatch_has_no_python_store_fallback(self):
        self.save("verified native required")
        digest = self.fx.prefix / "bin/cord-plg-native.sha256"
        digest.write_text("0" * 64 + "\n")
        self.assert_management_refuses_without_store_changes()


if __name__ == "__main__":
    unittest.main()
