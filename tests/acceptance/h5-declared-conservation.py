#!/usr/bin/env python3
"""H5 black-box conservation checks for declared continuation content."""

import copy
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
PRODUCT_ROOT = Path(os.environ.get("PLG_PRODUCT_ROOT", ROOT)).resolve()
MANIFEST = ROOT / "tests/acceptance/fixtures/native-prefix-manifest.py"


CASES = (
    {
        "objective": "ship the parser without losing the user's reason",
        "constraints": ["stdlib only", "preserve public names"],
        "stage": "declared stage: parser half complete",
        "unresolved": ["prove malformed input", "close target alpha", "check CLI output"],
        "evidenceRefs": [
            {"locator": "notes/baseline-a.txt", "note": "owner baseline"},
        ],
        "next": {"kind": "instruction", "text": "run the narrow parser checks"},
        "target": "close target alpha",
    },
    {
        "objective": "large ordered declaration 🧭 " + "目的" * 24,
        "constraints": [f"约束-{i:02d}-" + ("字节🧪" * (i + 1)) for i in range(9)],
        "stage": "声明阶段 " + "progress-进度-" * 12,
        "unresolved": [f"义务-{i:02d}-" + ("待" * (i + 1)) for i in range(11)],
        "evidenceRefs": [
            {"locator": f"evidence/item-{i:02d}.txt", "note": f"ordered-{i:02d}"}
            for i in range(5)
        ],
        "next": {"kind": "instruction", "text": "continue from the ordered tail"},
        "target": "义务-10-" + "待" * 11,
    },
)


class OwnedPrefixFixture:
    def __init__(self, tmpdir=None):
        self.tmp = tempfile.TemporaryDirectory(prefix="h5-conservation-", dir=tmpdir)
        # Product paths are identity-bearing and must be canonical. macOS may
        # expose the temp root through /var while its real path is /private/var.
        self.box = Path(os.path.realpath(self.tmp.name))
        self.prefix = self.box / "prefix"
        self.workspace = self.box / "work"
        self.prefix.mkdir()
        (self.prefix / "home").mkdir()
        self.workspace.mkdir()
        shutil.copytree(PRODUCT_ROOT / "bin", self.prefix / "bin")
        (self.prefix / "owner").write_text(
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=h5-conservation\n",
            encoding="utf-8",
        )
        # The hot path is native only: a source bin gets the tested native pair.
        native_dir = os.environ.get("PLG_TEST_NATIVE_DIR")
        if native_dir and not (self.prefix / "bin/cord-plg-native").exists():
            for name in ("cord-plg-native", "cord-plg-bootstrap"):
                for suffix in ("", ".sha256"):
                    shutil.copy2(Path(native_dir) / (name + suffix), self.prefix / "bin")
        self.env = os.environ.copy()
        self.env["CORD_PLG_PREFIX"] = str(self.prefix)
        self.env["HOME"] = str(self.prefix / "home")
        self.env["GIT_CONFIG_NOSYSTEM"] = "1"
        self.env["PYTHONDONTWRITEBYTECODE"] = "1"
        gitconfig = self.box / "isolated.gitconfig"
        gitconfig.write_text("", encoding="utf-8")
        self.env["GIT_CONFIG_GLOBAL"] = str(gitconfig)
        subprocess.run(
            [sys.executable, str(MANIFEST), str(self.prefix)], check=True,
            env=self.env, timeout=15, input="", text=True,
        )
        self.cli = self.prefix / "bin/cord-plg"
        self._git("init", "-q")
        self._git("config", "user.email", "h5@example.invalid")
        self._git("config", "user.name", "H5 Fixture")
        (self.workspace / "tracked.txt").write_text("fixture\n", encoding="utf-8")
        self._git("add", "tracked.txt")
        self._git("commit", "-qm", "fixture base")

    def close(self):
        self.tmp.cleanup()

    def _git(self, *args):
        return subprocess.run(
            ["git", *args], cwd=self.workspace, check=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            env=self.env, timeout=15, input="",
        )

    def run(self, *args, payload=None, check=True):
        if payload is None:
            stdin = ""
        elif isinstance(payload, str):
            stdin = payload
        else:
            stdin = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
        proc = subprocess.run(
            [str(self.cli), *args], cwd=self.workspace, env=self.env,
            input=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=30,
        )
        if check and proc.returncode != 0:
            raise AssertionError(
                f"cord-plg {' '.join(args)} exited {proc.returncode}\n"
                f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
            )
        return proc

    def save_declared(self, fields):
        proc = self.run("--json", "memory", "save", payload=fields)
        result = json.loads(proc.stdout)
        if result.get("result") != "pass":
            raise AssertionError(result)
        return result

    def show(self):
        result = json.loads(self.run("--json", "memory", "show").stdout)
        if result.get("result") != "pass":
            raise AssertionError(result)
        return result["capsule"]

    def start(self, session_id):
        payload = {
            "session_id": session_id,
            "cwd": str(self.workspace.resolve()),
            "hook_event_name": "SessionStart",
            "source": "startup",
        }
        self.run("start", "--hook", payload=payload)

    def post(self, session_id, tool_name, tool_input, tool_response):
        payload = {
            "session_id": session_id,
            "cwd": str(self.workspace.resolve()),
            "tool_name": tool_name,
            "tool_input": tool_input,
            "tool_response": tool_response,
        }
        return self.run("hook", "post-tool", payload=payload)

    def verification(self, session_id, ordinal, test_count):
        return self.post(
            session_id,
            "Bash",
            {"command": f"python3 -m unittest discover -v # h5-{ordinal}"},
            {"stdout": "", "stderr": f"Ran {test_count} tests in 0.01s\n\nOK\n"},
        )

    def store_snapshot(self):
        root = self.prefix / "workspace-checkpoints"
        return {
            str(path.relative_to(root)): path.read_bytes()
            for path in sorted(root.rglob("*"))
            if path.is_file()
        }

    def capsule_path(self, receipt):
        locator = receipt.get("capsule_locator")
        if not isinstance(locator, str) or not locator.startswith("file://"):
            raise AssertionError(f"missing file capsule locator: {receipt!r}")
        path = Path(locator[7:])
        if not path.is_absolute():
            raise AssertionError(f"non-absolute capsule locator: {locator!r}")
        return path


def known_fields(capsule):
    result = {}
    for name in ("objective", "constraints", "stage", "unresolved", "evidenceRefs", "next"):
        field = capsule["fields"][name]
        if field.get("state") != "known":
            raise AssertionError(f"{name} became unknown: {field!r}")
        result[name] = field["value"]
    return result


def assert_ordered_subsequence(testcase, expected, actual, label):
    cursor = 0
    for item in expected:
        while cursor < len(actual) and actual[cursor] != item:
            cursor += 1
        testcase.assertLess(cursor, len(actual), f"{label} lost or reordered {item!r}")
        cursor += 1


def assert_auto_conservation(testcase, declared, capsule):
    """Assert the contract's declared/derived boundary, not derived byte identity."""
    current = known_fields(capsule)
    for name in ("objective", "constraints", "unresolved", "next"):
        testcase.assertEqual(current[name], declared[name], f"declared {name} changed")
    assert_ordered_subsequence(
        testcase, declared["evidenceRefs"], current["evidenceRefs"], "declared evidenceRefs"
    )
    testcase.assertIsInstance(current["stage"], str)
    testcase.assertTrue(current["stage"].strip(), "derived stage disappeared")
    provenance = capsule.get("provenance")
    testcase.assertEqual(provenance.get("stage"), "derived")
    testcase.assertEqual(provenance.get("evidenceRefs"), "derived")
    for name in ("objective", "constraints", "unresolved", "next"):
        testcase.assertEqual(provenance.get(name), "inherited")
    return current


class DeclaredConservation(unittest.TestCase):
    maxDiff = None

    def test_declared_content_survives_boundaries_and_evidence_closure(self):
        for case_number, source in enumerate(CASES, 1):
            with self.subTest(case=case_number):
                fixture = OwnedPrefixFixture()
                self.addCleanup(fixture.close)
                declared = copy.deepcopy(source)
                target = declared.pop("target")
                initial_receipt = fixture.save_declared(declared)
                initial_capsule_path = fixture.capsule_path(initial_receipt)
                initial_capsule_bytes = initial_capsule_path.read_bytes()
                initial_capsule = json.loads(initial_capsule_bytes)
                self.assertEqual(
                    initial_capsule["fields"]["stage"]["value"], declared["stage"]
                )

                def assert_initial_capsule_unchanged():
                    self.assertTrue(initial_capsule_path.is_file())
                    self.assertEqual(initial_capsule_path.read_bytes(), initial_capsule_bytes)

                initial = known_fields(fixture.show())
                self.assertEqual(initial, declared)

                session = f"h5-{case_number}-original"
                fixture.start(session)

                # Repeated non-boundary hooks retain the selected pointer and bytes.
                before_reads = fixture.store_snapshot()
                for ordinal in range(2):
                    fixture.post(
                        session,
                        "Read",
                        {"file_path": str(fixture.workspace / f"read-{ordinal}.txt")},
                        {},
                    )
                self.assertEqual(fixture.store_snapshot(), before_reads)

                # Verification boundaries may replace stage and add evidence, but
                # cannot rewrite the declared knowledge half.
                for ordinal in range(1, 3):
                    fixture.verification(session, ordinal, len(declared["constraints"]) + ordinal)
                    assert_auto_conservation(self, declared, fixture.show())
                    assert_initial_capsule_unchanged()

                # A new session folds the unended prior session. The derived half
                # may change again; the declared half must still survive in order.
                fixture.start(f"h5-{case_number}-continued")
                resumed_capsule = fixture.show()
                resumed = assert_auto_conservation(self, declared, resumed_capsule)
                assert_initial_capsule_unchanged()

                # Refusing an evidence-free closure must not publish a capsule or
                # move any selection pointer.
                before_refusal_store = fixture.store_snapshot()
                refused = fixture.run(
                    "--json", "memory", "save", "--merge",
                    payload={"unresolved_done": [{"text": target}]}, check=False,
                )
                self.assertNotEqual(refused.returncode, 0)
                refusal = json.loads(refused.stdout)
                self.assertEqual(refusal.get("result"), "failed")
                self.assertEqual(refusal.get("reason"), "evidence_required")
                self.assertEqual(fixture.store_snapshot(), before_refusal_store)
                self.assertEqual(fixture.show(), resumed_capsule)
                assert_initial_capsule_unchanged()

                # A legal closure removes only its target. All previously selected
                # values and evidence remain in order; the closure evidence appends.
                # The external file proves locator byte identity only. This test
                # does not adjudicate that those bytes complete the business task.
                evidence_dir = fixture.box / "external-evidence"
                evidence_dir.mkdir()
                evidence_path = evidence_dir / f"closed-{case_number}-证据.txt"
                evidence_bytes = (
                    f"schema-qualified closure fixture {case_number}\n{target}\n"
                ).encode("utf-8")
                evidence_path.write_bytes(evidence_bytes)
                closure_evidence = {
                    "locator": str(evidence_path),
                    "sha256": "sha256:" + hashlib.sha256(evidence_bytes).hexdigest(),
                    "note": f"schema-qualified byte evidence {case_number}; semantics not adjudicated",
                }
                closed = fixture.run(
                    "--json", "memory", "save", "--merge",
                    payload={"unresolved_done": [{"text": target, "evidence": closure_evidence}]},
                )
                self.assertEqual(json.loads(closed.stdout).get("result"), "pass")
                after = known_fields(fixture.show())
                expected_unresolved = list(resumed["unresolved"])
                expected_unresolved.remove(target)
                self.assertEqual(after["unresolved"], expected_unresolved)
                for name in ("objective", "constraints", "stage", "next"):
                    self.assertEqual(after[name], resumed[name], f"closure changed {name}")
                self.assertEqual(after["evidenceRefs"], resumed["evidenceRefs"] + [closure_evidence])
                assert_initial_capsule_unchanged()

    def test_negative_controls_detect_replacement_and_loss(self):
        declared = copy.deepcopy(CASES[-1])
        declared.pop("target")
        derived = copy.deepcopy(declared)
        derived["stage"] = "tool saw: verification passed"
        derived["evidenceRefs"].append({"locator": "session:test#00:00:00 check"})
        capsule = {
            "fields": {name: {"state": "known", "value": value} for name, value in derived.items()},
            "provenance": {
                "objective": "inherited", "constraints": "inherited", "stage": "derived",
                "unresolved": "inherited", "evidenceRefs": "derived", "next": "inherited",
            },
        }
        assert_auto_conservation(self, declared, capsule)

        same_count_replacement = copy.deepcopy(capsule)
        same_count_replacement["fields"]["constraints"]["value"][1] = "替换但数量相同"
        with self.assertRaises(AssertionError):
            assert_auto_conservation(self, declared, same_count_replacement)

        dropped_obligation = copy.deepcopy(capsule)
        dropped_obligation["fields"]["unresolved"]["value"].pop()
        with self.assertRaises(AssertionError):
            assert_auto_conservation(self, declared, dropped_obligation)


if __name__ == "__main__":
    unittest.main(verbosity=2)
