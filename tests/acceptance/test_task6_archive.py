#!/usr/bin/env python3
"""Archive read/recovery contract through the real CLI in owned temp prefixes.

Run once from source and once with PLG_PRODUCT_ROOT pointing at a built pack.
All relocation/prune operations here affect only disposable test objects.
"""
import copy
import hashlib
import importlib.util
import json
import subprocess
from pathlib import Path
from urllib.parse import unquote, urlsplit
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("h5_archive_fixture", ROOT / "tests/acceptance/h5-declared-conservation.py")
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class ArchiveReads(unittest.TestCase):
    def setUp(self):
        self.fx = fixture.OwnedPrefixFixture()
        self.addCleanup(self.fx.close)
        self.fields = copy.deepcopy(fixture.CASES[0])
        self.fields.pop("target")
        self.store = self.fx.prefix / "workspace-checkpoints"

    def save(self, stage):
        self.fields["stage"] = stage
        return self.fx.save_declared(self.fields)["capsule_sha256"]

    def path(self, digest, archive=False):
        return self.store / ("archive/" if archive else "") / digest[7:] / "capsule.json"

    def relocate(self, digest):
        archive = self.store / "archive"
        archive.mkdir(mode=0o700, exist_ok=True)
        self.path(digest).parent.rename(self.path(digest, True).parent)
        return self.path(digest, True)

    def exported(self, name):
        path = self.fx.box / name
        self.fx.run("--json", "memory", "export", str(path))
        doc = json.loads(path.read_text())
        doc.pop("exported")
        return doc

    def json(self, *args):
        return json.loads(self.fx.run("--json", *args).stdout)

    def assert_resume(self):
        result = self.json("start")
        self.assertEqual(result["result"], "ready")
        self.assertEqual(result["mode"], "resume")
        return result

    def assert_readable_reference(self, reference, original):
        path = Path(unquote(urlsplit(reference["capsule_locator"]).path))
        self.assertEqual(path.read_bytes(), original)
        self.assertEqual("sha256:" + hashlib.sha256(original).hexdigest(), reference["capsule_sha256"])

    def assert_refusal_without_checkpoint_write(self):
        before = self.fx.store_snapshot()
        for args, payload in ((("--json", "start"), None),
                              (("--json", "memory", "save"), self.fields)):
            proc = self.fx.run(*args, payload=payload, check=False)
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            self.assertNotEqual(json.loads(proc.stdout).get("result"), "pass")
            self.assertEqual(self.fx.store_snapshot(), before)

    def test_legacy_prune_chain_resumes_saves_rolls_back_and_preserves_observations(self):
        chain = [self.save("node-%s" % i) for i in range(3)]
        original = {sha: self.path(sha).read_bytes() for sha in chain}
        stats_before = self.json("memory", "stats")
        export_before = self.exported("before.json")
        self.fx.run("--json", "memory", "prune", "--keep", "0")
        self.assertTrue(self.path(chain[-1]).exists())
        self.assertEqual(self.path(chain[-2], True).read_bytes(), original[chain[-2]])
        self.assertEqual(self.json("memory", "stats"), stats_before)
        self.assertEqual(self.exported("after.json"), export_before)
        inventory = self.json("memory", "gc", "--dry-run")
        self.assertEqual(inventory["active_reachable"], sorted(chain))
        pointers = {str(p): p.read_bytes() for p in self.store.rglob("active.json")}
        for sha in chain:
            self.assertEqual(self.json("memory", "show", sha)["capsule"], json.loads(original[sha]))
        result = self.assert_resume()
        self.assert_readable_reference(result["continuation"], original[chain[-1]])
        for path, raw in pointers.items():
            self.assertEqual(Path(path).read_bytes(), raw)
        self.save("after archive")
        self.assertEqual(self.fx.show()["lineage"]["parent_capsule_sha256"], chain[-1])
        self.fx.run("memory", "rollback", chain[0])
        self.assertEqual(self.fx.show()["fields"]["stage"]["value"], "node-0")
        for sha in chain:
            path = self.path(sha) if self.path(sha).exists() else self.path(sha, True)
            self.assertEqual(path.read_bytes(), original[sha])

    def test_archived_tip_keeps_pointer_identity_and_public_views(self):
        digest = self.save("archived tip")
        rows = self.json("memory", "ls")["workspaces"]
        export = self.exported("tip-before.json")
        before = self.fx.store_snapshot()
        archived = self.relocate(digest)
        original = archived.read_bytes()
        self.assertEqual(self.json("memory", "ls")["workspaces"], rows)
        self.assertEqual(self.exported("tip-after.json"), export)
        self.assertEqual(self.fx.show()["fields"]["stage"]["value"], "archived tip")
        self.assertEqual(self.json("memory", "gc", "--dry-run")["active_reachable"], [digest])
        result = self.assert_resume()
        self.assert_readable_reference(result["continuation"], original)
        projection = self.fx.run("start", "--agent").stdout
        self.assertIn("archived tip", projection)
        self.assertIn(str(archived), projection)
        for name, raw in before.items():
            if name.endswith("active.json"):
                self.assertEqual((self.store / name).read_bytes(), raw)
        self.fx.run("memory", "revoke", "--objective", "explicitly changed")
        self.assertEqual(self.fx.show()["fields"]["objective"]["value"], "explicitly changed")
        self.assertEqual("sha256:" + hashlib.sha256(archived.read_bytes()).hexdigest(), digest)

    def test_fresh_selection_retains_archived_history(self):
        chain = [self.save("first"), self.save("second")]
        self.fx.run("--json", "start", "--fresh")
        before = self.fx.store_snapshot()
        for sha in chain:
            self.relocate(sha)
        result = self.json("start")
        self.assertEqual(result["result"], "ready")
        self.assertEqual(result["mode"], "fresh")
        # --fresh closed the open work (C8): the retained checkpoint is that
        # closed capsule, whose parent is the archived tip of the chain.
        retained = result["retained_checkpoint"]
        closed_path = Path(unquote(urlsplit(retained["capsule_locator"]).path))
        closed = json.loads(closed_path.read_bytes())
        self.assertEqual("sha256:" + hashlib.sha256(closed_path.read_bytes()).hexdigest(), retained["capsule_sha256"])
        self.assertIn("closed", closed)
        self.assertEqual(closed["lineage"]["parent_capsule_sha256"], chain[-1])
        for name, raw in before.items():
            if name.endswith(("active.json", "selection.json")):
                self.assertEqual((self.store / name).read_bytes(), raw)
        self.save("independent new work")
        self.assertEqual(self.fx.show()["lineage"]["kind"], "independent")
        for sha in chain:
            self.assertEqual("sha256:" + hashlib.sha256(self.path(sha, True).read_bytes()).hexdigest(), sha)

    def test_projection_preserves_archived_evidence_and_declared_content(self):
        parent = self.save("original reason")
        locator = self.path(parent).as_uri()
        self.fields["evidenceRefs"] = [{"locator": locator, "sha256": parent, "note": "original reason"}]
        self.save("why this work exists")
        before = self.fx.run("start", "--agent").stdout
        self.assertIn("- fresh: " + locator, before)
        self.relocate(parent)
        after = self.fx.run("start", "--agent").stdout
        self.assertIn("- fresh: " + locator, after)
        self.assertIn("why this work exists", after)
        self.assertIn(self.fields["objective"], after)

    def test_fixed_hot_work_ignores_unrelated_cold_content(self):
        """CLI noninterference, NOT a syscall-level proof of zero archive IO."""
        digest = self.save("fixed current work")
        original = self.path(digest).read_bytes()
        self.fx.start("fixed-hot-session")
        self.fx.post("fixed-hot-session", "Read", {"file_path": "tracked.txt"}, {})
        current = self.fx.show()
        archive = self.store / "archive"
        archive.mkdir(mode=0o700, exist_ok=True)
        previous = 0
        for count in (0, 16, 256):
            for i in range(previous, count):
                # Valid, independent cold objects: no active pointer, lineage,
                # evidence or retention link from the fixed current work.
                cold = copy.deepcopy(json.loads(original))
                cold["summary"] = "unreferenced cold record %s" % i
                cold["fields"]["stage"]["value"] = "cold %s" % i
                raw = (json.dumps(cold, ensure_ascii=False) + "\n").encode()
                sha = hashlib.sha256(raw).hexdigest()
                directory = archive / sha
                directory.mkdir(mode=0o700)
                leaf = directory / "capsule.json"
                leaf.write_bytes(raw)
                leaf.chmod(0o600)
            previous = count
            self.assertEqual(self.assert_resume()["mode"], "resume")
            self.fx.run("start", "--hook")
            self.fx.post("fixed-hot-session", "Read", {"file_path": "tracked.txt"}, {})
            self.assertEqual(self.fx.show(), current)
            self.assertEqual(self.path(digest).read_bytes(), original)
        # Even unusable unrelated cold bytes must not change normal behavior.
        for leaf in archive.glob("*/capsule.json"):
            leaf.write_bytes(b"corrupt cold sentinel")
        self.assert_resume()
        self.fx.post("fixed-hot-session", "Read", {"file_path": "tracked.txt"}, {})
        self.assertEqual(self.fx.show(), current)

    def test_fold_and_legacy_restore_preserve_declared_why_and_recorded_bytes(self):
        reason = "Owner: keep raw history because summaries alone lost our reasons."
        self.fields["constraints"].append(reason)
        self.fields["unresolved"].append("prove incremental folding before real archive")
        parent = self.save("original explicit decision")
        original = self.path(parent).read_bytes()
        self.fields["evidenceRefs"].append({
            "locator": self.path(parent).as_uri(), "sha256": parent, "note": reason,
        })
        self.save("current declared decision")
        self.fx.start("raw-before-fold")
        self.fx.verification("raw-before-fold", 1, 3)
        events = self.fx.prefix / "sessions/raw-before-fold/events.jsonl"
        recorded = events.read_bytes()
        self.assertTrue(recorded)
        before_fold = self.fx.show()
        # A fresh process folds the previous unended session through real hooks.
        self.fx.start("after-fold")
        folded = self.fx.show()
        fixture.assert_auto_conservation(self, self.fields, folded)
        old_meta = json.loads((events.parent / "meta.json").read_text())
        self.assertEqual(old_meta["end_kind"], "killed")
        self.assertNotEqual(folded, before_fold, "starting a new session must publish the fold")
        self.assertIn("session raw-before-fold was killed", folded["fields"]["stage"]["value"])
        self.assertTrue(any(
            ref["locator"].startswith("session:raw-before-fold#")
            for ref in folded["fields"]["evidenceRefs"]["value"]
        ), "fold must retain evidence bound to the prior session")
        after_fold = events.read_bytes()
        self.assertTrue(after_fold.startswith(recorded))
        # Legacy archive recovery is intentionally separate from normal GC.
        archived = self.relocate(parent)
        self.assert_resume()
        fixture.assert_auto_conservation(self, self.fields, self.fx.show())
        projection = self.fx.run("start", "--agent").stdout
        self.assertIn(reason, projection)
        self.assertEqual(archived.read_bytes(), original)
        self.assertEqual(events.read_bytes(), after_fold)
        # Negative control: loss of the required WHY is detected by the same
        # assertion, rather than merely checking that a new capsule was saved.
        damaged = copy.deepcopy(self.fx.show())
        damaged["fields"]["constraints"]["value"].remove(reason)
        with self.assertRaises(AssertionError):
            fixture.assert_auto_conservation(self, self.fields, damaged)

    def test_closed_checkpoint_returns_readable_retained_and_previous(self):
        self.save("work before close")
        receipt = self.json("memory", "close", "--carry-over")
        sha = receipt["capsule_sha256"]
        before = self.fx.store_snapshot()
        original = self.relocate(sha).read_bytes()
        result = self.json("start")
        self.assertEqual(result["mode"], "fresh")
        self.assert_readable_reference(result["previous"], original)
        self.assert_readable_reference(result["retained_checkpoint"], original)
        for name, raw in before.items():
            if name.endswith("active.json"):
                self.assertEqual((self.store / name).read_bytes(), raw)

    def test_mcp_capsule_resource_reads_archived_tip_bytes(self):
        sha = self.save("MCP archived resource")
        original = self.path(sha).read_bytes()
        self.relocate(sha)
        request = {"jsonrpc": "2.0", "id": 1, "method": "resources/read",
                   "params": {"uri": "cord-memory://workspace" + str(self.fx.workspace) + "/capsule"}}
        response = json.loads(self.fx.run("mcp", payload=json.dumps(request) + "\n").stdout)
        self.assertNotIn("error", response)
        self.assertEqual(response["result"]["contents"][0]["text"].encode("utf-8"), original)

    def test_non_lineage_internal_evidence_rejects_bad_mode_and_hash(self):
        sha = self.save("independent evidence")
        locator = self.path(sha).as_uri()
        self.fx.run("--json", "start", "--fresh")
        self.fields["evidenceRefs"] = [{"locator": locator, "sha256": sha}]
        self.save("consumer of independent evidence")
        self.assertIsNone(self.fx.show()["lineage"]["parent_capsule_sha256"])
        path = self.relocate(sha)
        original = path.read_bytes()
        self.assertIn("- fresh: " + locator, self.fx.run("start", "--agent").stdout)
        path.chmod(0o644)
        self.assertIn("- unknown: " + locator, self.fx.run("start", "--agent").stdout)
        path.chmod(0o600)
        path.write_bytes(original + b" ")
        self.assertIn("- invalid: " + locator, self.fx.run("start", "--agent").stdout)
        self.assertEqual(self.json("start")["mode"], "resume")

    def test_container_hook_lists_archived_work_without_loading_it(self):
        sha = self.save("container listing")
        self.relocate(sha)
        proc = subprocess.run([str(self.fx.cli), "start", "--hook"], cwd=self.fx.box,
                              env=self.fx.env, capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn(str(self.fx.workspace), proc.stdout)
        self.assertIn(self.fields["objective"], proc.stdout)
        self.assertIn("Nothing was loaded", proc.stdout)

    def test_read_commands_do_not_create_python_cache_without_environment_guard(self):
        self.save("read only")
        self.fx.env.pop("PYTHONDONTWRITEBYTECODE", None)
        directory = self.fx.prefix / "bin"
        self.assertEqual(list(directory.rglob("__pycache__")), [])
        for args in (("memory", "show"), ("memory", "ls"), ("memory", "stats"),
                     ("memory", "prune", "--dry-run"), ("memory", "gc", "--dry-run")):
            self.json(*args)
        self.exported("no-cache-export.json")
        self.assertEqual(list(directory.rglob("__pycache__")), [])

    def archived_parent(self):
        parent = self.save("parent")
        self.save("child")
        return parent, self.relocate(parent)

    def test_corrupt_archive_refuses_without_writing(self):
        _, path = self.archived_parent()
        path.write_bytes(path.read_bytes() + b" ")
        self.assert_refusal_without_checkpoint_write()

    def test_bad_live_copy_cannot_be_masked_by_good_archive(self):
        sha, _ = self.archived_parent()
        path = self.path(sha)
        path.parent.mkdir(mode=0o700)
        path.write_bytes(b"tampered")
        path.chmod(0o600)
        self.assert_refusal_without_checkpoint_write()

    def test_dangling_live_directory_alias_refuses(self):
        sha, _ = self.archived_parent()
        self.path(sha).parent.symlink_to(self.fx.box / "missing", target_is_directory=True)
        self.assert_refusal_without_checkpoint_write()

    def test_archive_directory_alias_refuses(self):
        self.archived_parent()
        archive = self.store / "archive"
        moved = self.fx.box / "elsewhere"
        archive.rename(moved)
        archive.symlink_to(moved, target_is_directory=True)
        self.assert_refusal_without_checkpoint_write()

    def test_archive_permissions_refuse(self):
        self.archived_parent()
        (self.store / "archive").chmod(0o755)
        self.assert_refusal_without_checkpoint_write()

    def test_missing_arbitrary_pointer_is_not_healed_by_digest(self):
        sha = self.save("original")
        self.relocate(sha)
        for pointer in self.store.rglob("active.json"):
            obj = json.loads(pointer.read_text())
            obj["capsule_path"] = str(self.store / "unrelated-missing.json")
            pointer.write_text(json.dumps(obj))
        self.assert_refusal_without_checkpoint_write()


if __name__ == "__main__":
    unittest.main()
