#!/usr/bin/env python3
"""Public read-only GC inventory, isolated owned prefixes only."""
import copy
import hashlib
import importlib.util
import json
import os
import sys
from pathlib import Path
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    obj = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(obj)
    return obj


fixture = module("h5_fixture", ROOT / "tests/acceptance/h5-declared-conservation.py")
gc = module("gc_inventory", ROOT / "bin/lib/plg-memory-gc.py")


def snapshot(root):
    result = {}
    for path in sorted(root.rglob("*")):
        rel = str(path.relative_to(root))
        st = path.lstat()
        # Exclude atime (reading itself may legitimately update it).
        item = [st.st_mode, st.st_mtime_ns]
        if path.is_symlink():
            item.append(os.readlink(path))
        elif path.is_file():
            item.append(hashlib.sha256(path.read_bytes()).hexdigest())
        result[rel] = item
    return result


class GCInventory(unittest.TestCase):
    def setUp(self):
        # Exercise the actual /tmp -> /private/tmp alias on Darwin rather than
        # accidentally skipping it because the desktop TMPDIR is under /var.
        self.fx = fixture.OwnedPrefixFixture(tmpdir="/private/tmp" if sys.platform == "darwin" else None)
        self.addCleanup(self.fx.close)
        self.fields = copy.deepcopy(fixture.CASES[0])
        self.fields.pop("target")
        self.store = self.fx.prefix / "workspace-checkpoints"

    def save(self, stage):
        self.fields["stage"] = stage
        return self.fx.save_declared(self.fields)["capsule_sha256"]

    def scan(self, *, pass_expected=True):
        before = snapshot(self.fx.prefix)
        proc = self.fx.run("--json", "memory", "gc", "--dry-run", check=False)
        self.assertEqual(snapshot(self.fx.prefix), before)
        result = json.loads(proc.stdout)
        self.assertFalse(result["apply_supported"])
        self.assertEqual(result["reclaimed_bytes"], 0)
        self.assertEqual(proc.returncode, 0 if pass_expected else 1, proc.stdout)
        self.assertEqual(result["result"], "pass" if pass_expected else "inconclusive")
        if not pass_expected:
            self.assertNotIn("unreferenced_observed", result)
        return result

    def orphan(self, stage="disconnected but retained bytes"):
        obj = copy.deepcopy(self.fx.show())
        obj["lineage"] = {"kind": "independent", "parent_capsule_sha256": None, "parent_head": None}
        obj["fields"]["stage"]["value"] = stage
        raw = (json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n").encode()
        sha = gc.digest(raw)
        path = self.store / sha[7:] / "capsule.json"
        path.parent.mkdir(mode=0o700)
        path.write_bytes(raw)
        path.chmod(0o600)
        return sha, path

    def test_empty_prefix_does_not_create_store_and_apply_rejected(self):
        result = self.scan()
        self.assertEqual(result["active_reachable"], [])
        before = snapshot(self.fx.prefix)
        for args in (("--apply",), (), ("--dry-run", "--apply")):
            proc = self.fx.run("--json", "memory", "gc", *args, check=False)
            self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(snapshot(self.fx.prefix), before)

    def test_transitive_ancestors_and_disconnected_capsule(self):
        chain = [self.save(str(i)) for i in range(3)]
        orphan, _ = self.orphan()
        result = self.scan()
        self.assertEqual(result["active_reachable"], sorted(chain))
        self.assertEqual(result["unreferenced_observed"], [orphan])
        self.assertIn("unreferenced_does_not_mean_reclaimable", result["limitations"])

    def test_fresh_selection_retains_full_previous_chain(self):
        chain = [self.save(str(i)) for i in range(3)]
        self.fx.run("--json", "start", "--fresh")
        result = self.scan()
        self.assertTrue(set(chain).issubset(result["active_reachable"]))
        self.assertEqual(result["unreferenced_observed"], [])

    def test_session_and_local_evidence_protect_disconnected_capsule(self):
        self.save("base")
        orphan, path = self.orphan()
        self.fields["evidenceRefs"].append({"locator": path.as_uri(), "note": "retained evidence"})
        self.save("referenced")
        self.assertIn(orphan, self.scan()["retained_reachable"])
        # Independent session reference, including an ended session.
        session_orphan, _ = self.orphan("session only")
        self.assertIn(session_orphan, self.scan()["unreferenced_observed"])
        self.fields["evidenceRefs"] = []
        self.fx.start("gc-session")
        directory = self.fx.prefix / "sessions/gc-session"
        with (directory / "events.jsonl").open("a") as handle:
            handle.write(json.dumps({"kind": "save", "capsule_sha256": session_orphan,
                                     "output_tail": "keep the recorded WHY"}) + "\n")
        meta = json.loads((directory / "meta.json").read_text())
        meta["ended"] = "2026-09-21T00:00:00Z"
        (directory / "meta.json").write_text(json.dumps(meta))
        result = self.scan()
        self.assertEqual(result["sessions"]["ended"], 1)
        self.assertIn(session_orphan, result["retained_reachable"])

    def test_native_session_lock_is_known_but_symlink_is_not(self):
        self.save("base")
        self.fx.start("native-layout")
        lock = self.fx.prefix / "sessions/native-layout/.session-v1.lock"
        lock.write_bytes(b"")
        self.scan()
        lock.unlink()
        lock.symlink_to(self.fx.prefix / "owner")
        self.assertEqual(self.scan(pass_expected=False)["reason"], "symlink_in_inventory")

    def new_session_layout(self):
        self.save("base")
        self.fx.start("new-layout")
        root = self.fx.prefix / "sessions"
        directory = root / "new-layout"
        (directory / ".source-origin-v1").write_bytes(b"origin-v1\n")
        (directory / ".validated-v1.json").write_bytes(b"{bad cache}")
        fold = directory / ".file-fold-v1"
        fold.mkdir()
        (fold / "snapshot.json").write_bytes(b"{bad cache}")
        epoch = fold / "generation-1" / "epoch-0000000000000001"
        epoch.mkdir(parents=True)
        (epoch / ("a" * 64)).write_bytes(b"{bad cache}")
        index = root / ".active-index"
        (index / "dirty").mkdir(parents=True, exist_ok=True)
        (index / ".lock").write_bytes(b"")
        (index / "candidates.json").write_bytes(b"{bad cache}")
        (index / "dirty" / "new-layout").write_bytes(b"dirty\n")
        (root / ".index-invalidated").write_bytes(b"x" * 16)
        return directory, epoch, index

    def test_new_layout_derived_cache_never_protects_without_raw_event(self):
        directory, _, _ = self.new_session_layout()
        orphan, _ = self.orphan("only cache mentions this")
        (directory / ".validated-v1.json").write_text(orphan)
        (directory / ".file-fold-v1/snapshot.json").write_text(orphan)
        result = self.scan()
        self.assertIn(orphan, result["unreferenced_observed"])
        self.assertNotIn(orphan, result["retained_reachable"])
        with (directory / "events.jsonl").open("a") as handle:
            handle.write(json.dumps({"kind": "save", "capsule_sha256": orphan}) + "\n")
        self.assertIn(orphan, self.scan()["retained_reachable"])
        (directory / "events.jsonl").unlink()
        self.assertEqual(self.scan(pass_expected=False)["reason"], "unknown_session_layout")

    def test_new_layout_symlinks_and_unknown_entries_refuse(self):
        directory, epoch, index = self.new_session_layout()
        targets = [directory / ".source-origin-v1", directory / ".validated-v1.json",
                   directory / ".file-fold-v1/snapshot.json", epoch / ("a" * 64),
                   index / "candidates.json", index / "dirty/new-layout",
                   self.fx.prefix / "sessions/.index-invalidated"]
        outside = self.fx.prefix / "owner"
        for path in targets:
            with self.subTest(path=path):
                original = path.read_bytes()
                path.unlink()
                path.symlink_to(outside)
                self.assertEqual(self.scan(pass_expected=False)["reason"], "symlink_in_inventory")
                path.unlink()
                path.write_bytes(original)
        for path in (directory / ".file-fold-v1", epoch.parent, epoch, index):
            with self.subTest(directory=path):
                extra = path / "unknown.entry"
                extra.write_bytes(b"unknown")
                self.assertEqual(self.scan(pass_expected=False)["reason"], "unknown_session_layout")
                extra.unlink()
        fold = directory / ".file-fold-v1"
        moved = self.fx.box / "held-fold"
        fold.rename(moved)
        fold.symlink_to(moved, target_is_directory=True)
        self.assertEqual(self.scan(pass_expected=False)["reason"], "symlink_in_inventory")
        fold.unlink()
        moved.rename(fold)
        self.scan()

    def test_legacy_session_layout_remains_known(self):
        self.save("base")
        orphan, _ = self.orphan("legacy session reference")
        directory = self.fx.prefix / "sessions/legacy-layout"
        directory.mkdir(parents=True)
        (directory / "meta.json").write_text(json.dumps({"schema": "cord-plg-session/v1", "ended": None}))
        (directory / "events.jsonl").write_text(json.dumps({"capsule_sha256": orphan}) + "\n")
        result = self.scan()
        self.assertEqual(result["sessions"], {"open": 1, "ended": 0})
        self.assertIn(orphan, result["retained_reachable"])

    def check_evidence_alias(self, kind):
        self.save("base")
        _, path = self.orphan()
        alias = self.fx.box / "store-alias"
        alias.symlink_to(self.store, target_is_directory=True)
        if kind == "dotdot":
            locator = str(path.parent / ".." / path.parent.name / path.name)
        elif kind == "symlink":
            locator = (alias / path.parent.name / path.name).as_uri()
        else:
            if not str(path).startswith("/private/tmp/") or Path("/tmp").resolve() != Path("/private/tmp"):
                self.skipTest("Darwin /private/tmp alias not available in this fixture")
            locator = "file://" + str(path)[len("/private"):]
        self.fields["evidenceRefs"] = [{"locator": locator}]
        self.save("alias reference")
        self.assertEqual(self.scan(pass_expected=False)["reason"], "noncanonical_local_evidence")

    def test_local_evidence_dotdot_alias(self):
        self.check_evidence_alias("dotdot")

    def test_local_evidence_symlink_alias(self):
        self.check_evidence_alias("symlink")

    def test_local_evidence_darwin_alias(self):
        self.check_evidence_alias("darwin")

    def test_multiple_workspace_scopes_keep_both_chains(self):
        first = [self.save("first-one"), self.save("first-two")]
        self.fx.workspace = self.fx.box / "second-work"
        self.fx.workspace.mkdir()
        self.fx._git("init", "-q")
        self.fx._git("config", "user.email", "gc@example.invalid")
        self.fx._git("config", "user.name", "GC Fixture")
        self.fx._git("commit", "--allow-empty", "-qm", "second base")
        second = [self.save("second-one"), self.save("second-two")]
        self.assertEqual(self.scan()["active_reachable"], sorted(first + second))

    def test_archive_inventory_preserves_bytes_without_claiming_resume(self):
        self.save("base")
        sha, path = self.orphan()
        archive = self.store / "archive"
        archive.mkdir()
        path.parent.rename(archive / path.parent.name)
        result = self.scan()
        self.assertEqual(result["unreferenced_observed"], [sha])
        self.assertIn("not_runtime_validation", result["limitations"])

    def test_corruption_missing_parent_and_pointer_fail_without_candidates(self):
        first = self.save("one")
        self.save("two")
        path = self.store / first[7:] / "capsule.json"
        original = path.read_bytes()
        path.write_bytes(original + b" ")
        self.assertEqual(self.scan(pass_expected=False)["reason"], "capsule_digest_mismatch")
        path.write_bytes(original)
        # Move only the fixture ancestor away; never touch user storage.
        moved = self.fx.box / "held-parent"
        path.parent.rename(moved)
        self.assertEqual(self.scan(pass_expected=False)["reason"], "missing_lineage_parent")
        moved.rename(path.parent)
        (self.store / "active.json").write_text("{broken")
        self.scan(pass_expected=False)

    def test_symlink_unknown_entry_and_unknown_schema_withhold_candidates(self):
        self.save("base")
        target = self.fx.box / "outside"
        target.mkdir()
        link = self.store / ("f" * 64)
        link.symlink_to(target, target_is_directory=True)
        self.assertEqual(self.scan(pass_expected=False)["reason"], "symlink_in_inventory")
        link.unlink()
        extra = self.store / "unknown"
        extra.mkdir()
        self.assertEqual(self.scan(pass_expected=False)["reason"], "unknown_store_entry")
        extra.rmdir()
        raw = b'{"schema_version":"future"}'
        directory = self.store / hashlib.sha256(raw).hexdigest()
        directory.mkdir()
        (directory / "capsule.json").write_bytes(raw)
        self.assertEqual(self.scan(pass_expected=False)["reason"], "unknown_capsule_schema")

    def test_native_changed_inventory_is_not_presented_as_candidates(self):
        # Native Scan's object/directory race tests own change detection.
        # This adapter control only proves that such a refusal propagates.
        scanner = gc.Scan(str(self.fx.prefix))
        with patch.object(gc.store, "query", side_effect=gc.Incomplete("inventory_changed")):
            with self.assertRaisesRegex(gc.Incomplete, "inventory_changed"):
                scanner.inventory()
        self.assertFalse(hasattr(scanner, "edges"))


if __name__ == "__main__":
    unittest.main()
