#!/usr/bin/env python3
"""Frozen Python archive reference; current behavior has native/CLI controls.

Passing this historical oracle does not verify the shipped store reader.
"""

import hashlib
import errno
import importlib.util
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "task6_selection_store",
    ROOT / "tests/oracle/lib/plg-workspace-selection-store.py",
)
STORE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(STORE)
# (The MCP capsule resource reads through the native resolver; its test is
# rust/src/mcp.rs a_capsule_resource_reads_through_the_archive_and_checks_the_digest.)


class CapsuleArchiveResolver(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(
            prefix="cord-task6-resolver-", dir=os.environ.get("TMPDIR")
        )
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve() / "workspace-checkpoints"
        self.root.mkdir(mode=0o700)
        self.raw = b'{"kind":"workspace_continuation"}\n'
        self.digest = "sha256:" + hashlib.sha256(self.raw).hexdigest()
        self.loose = self.root / self.digest[7:] / "capsule.json"
        self.archived = self.root / "archive" / self.digest[7:] / "capsule.json"

    @staticmethod
    def write_private(path, raw):
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        parent = path.parent
        while parent.name != "workspace-checkpoints":
            parent.chmod(0o700)
            parent = parent.parent
        path.write_bytes(raw)
        path.chmod(0o600)

    def resolve(self, authority=None):
        return Path(
            STORE.resolve_capsule_read_path(
                str(self.root), str(authority or self.loose), self.digest
            )
        )

    def assert_reason(self, reason, authority=None):
        with self.assertRaises(STORE.CapsuleReadError) as caught:
            self.resolve(authority)
        self.assertEqual(caught.exception.reason, reason)

    def test_existing_contained_locator_preserves_legacy_compatibility(self):
        alternate = self.root / "legacy-layout" / "capsule.json"
        self.write_private(alternate, self.raw)
        self.assertEqual(self.resolve(alternate), alternate)

    def test_missing_exact_loose_locator_resolves_private_archive(self):
        self.write_private(self.archived, self.raw)
        before = self.archived.read_bytes()
        self.assertEqual(self.resolve(), self.archived)
        self.assertEqual(self.archived.read_bytes(), before)
        self.assertFalse(self.loose.exists())

    def test_missing_loose_and_archive_preserves_file_unavailable(self):
        self.assert_reason("file_unavailable")

    def test_arbitrary_missing_locator_cannot_redirect_by_digest(self):
        self.write_private(self.archived, self.raw)
        self.assert_reason(
            "capsule_locator_invalid", self.root / "missing" / "capsule.json"
        )

    def test_residual_loose_entry_blocks_archive_fallback(self):
        self.write_private(self.archived, self.raw)
        self.loose.parent.mkdir(mode=0o700)
        self.assert_reason("file_unavailable")

    def test_probe_errors_are_not_absence(self):
        self.write_private(self.archived, self.raw)
        original = os.lstat
        for target in (self.loose, self.loose.parent):
            for code in (errno.EACCES, errno.EIO):
                with self.subTest(target=str(target), errno=code):
                    def denied(path, *args, **kwargs):
                        if os.fspath(path) == str(target):
                            raise OSError(code, "injected read error", str(target))
                        return original(path, *args, **kwargs)
                    with patch.object(STORE.os, "lstat", side_effect=denied):
                        self.assert_reason("checkpoint_storage_unavailable")

    def test_existing_unsafe_loose_file_is_not_masked(self):
        self.write_private(self.archived, self.raw)
        cases = ("mode", "symlink")
        for case in cases:
            with self.subTest(case=case):
                if self.loose.parent.exists():
                    for child in self.loose.parent.iterdir():
                        child.unlink()
                else:
                    self.loose.parent.mkdir(mode=0o700)
                if case == "mode":
                    self.write_private(self.loose, self.raw)
                    self.loose.chmod(0o644)
                    self.assert_reason("file_mode")
                else:
                    self.loose.symlink_to(self.archived)
                    self.assert_reason("file_untrusted")

    def test_archive_ancestors_and_file_must_be_private(self):
        for target, reason in (("archive", "directory_mode"), ("file", "file_mode")):
            with self.subTest(target=target):
                if self.archived.exists():
                    self.archived.unlink()
                self.write_private(self.archived, self.raw)
                if target == "archive":
                    self.archived.parents[1].chmod(0o755)
                else:
                    self.archived.chmod(0o644)
                self.assert_reason(reason)
                self.archived.parents[1].chmod(0o700)

    def test_existing_explicit_archive_path_checks_parent_modes(self):
        self.write_private(self.archived, self.raw)
        self.archived.parents[1].chmod(0o755)
        self.assert_reason("directory_mode", self.archived)


if __name__ == "__main__":
    unittest.main()
