#!/usr/bin/env python3
"""Black-box contract for the Core-free standalone Cord PLG pack.

The harness uses the real packer, installer, native pair, installed CLI, and
MCP stdio server.  It never reads a developer installation and preserves its
temporary directory as evidence.  The assertions intentionally lead the
implementation: a transition branch may be red until the standalone pack is
complete.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
PACKER = ROOT / "scripts/make-private-pack.sh"
PROTOCOL = "2025-06-18"


def aggregate_result(checks):
    if any(row.get("result") == "failed" for row in checks):
        return "failed"
    if not checks or any(row.get("result") != "pass" for row in checks):
        return "inconclusive"
    return "pass"


def digest(path):
    value = hashlib.sha256()
    with Path(path).open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def tree_snapshot(root):
    root = Path(root)
    if not root.exists():
        return {".": "absent"}
    rows = {}
    for path in sorted(root.rglob("*")):
        rel = str(path.relative_to(root))
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode):
            rows[rel] = "link:" + os.readlink(path)
        elif path.is_file():
            rows[rel] = "file:%04o:%s" % (stat.S_IMODE(info.st_mode), digest(path))
        elif path.is_dir():
            rows[rel] = "dir:%04o" % stat.S_IMODE(info.st_mode)
        else:
            rows[rel] = "other:%o" % info.st_mode
    return rows


def snapshot_seal(rows):
    raw = json.dumps(rows, ensure_ascii=False, sort_keys=True,
                     separators=(",", ":")).encode("utf-8")
    return "sha256:" + hashlib.sha256(raw).hexdigest()


def snapshot_diff(before, after):
    return {
        key: {"before": before.get(key), "after": after.get(key)}
        for key in sorted(set(before) | set(after))
        if before.get(key) != after.get(key)
    }


def parse_last_json(raw):
    for line in reversed(raw.decode("utf-8", "replace").splitlines()):
        try:
            return json.loads(line)
        except json.JSONDecodeError:
            continue
    return None


class Harness:
    def __init__(self, args):
        self.args = args
        self.native = args.native.resolve()
        self.root = (args.evidence_dir.resolve() if args.evidence_dir else
                     Path(tempfile.mkdtemp(prefix="cord-standalone-pack-")).resolve())
        self.root.mkdir(parents=True, exist_ok=not bool(args.evidence_dir))
        self.legacy_native_real = args.legacy_native is not None
        if self.legacy_native_real:
            self.legacy_native = args.legacy_native.resolve()
        else:
            synthetic = self.root / "synthetic-legacy-native/cord-plg-native"
            synthetic.parent.mkdir()
            synthetic.write_text(
                "#!/bin/sh\n"
                "if [ \"${1:-}\" = --version ]; then echo 'cord-plg-native 0.0.legacy-test'; exit 0; fi\n"
                "echo \"unsupported native argument: ${1:-}\" >&2\n"
                "exit 2\n",
                encoding="utf-8",
            )
            synthetic.chmod(0o755)
            self.legacy_native = synthetic
        self.calls_dir = self.root / "calls"
        self.calls_dir.mkdir()
        self.pack = self.root / "pack"
        self.prefix = self.root / ("prefix-" + "long-segment-" * 8)
        self.home = self.root / "test-home"
        self.workspace = self.root / "workspace"
        self.dataset = self.root / "dataset"
        self.poison = self.root / "poison-bin"
        self.poison_log = self.root / "python-poison.log"
        self.calls = []
        self.checks = []
        self.facts = []
        self.seq = 0
        self.home.mkdir()
        user_bin = self.home / ".local/bin"
        user_bin.mkdir(parents=True)
        self.home.chmod(0o700)
        (self.home / ".local").chmod(0o700)
        user_bin.chmod(0o700)
        self.env = dict(os.environ)
        for key in ("CORD_PLG_PREFIX", "CORD_PLG_PACK_ROOT", "CORD_PLG_PIN",
                    "CORD_HOME", "CORD_PLG_NATIVE_COMPAT", "CORD_PLG_MCP_TOOLS",
                    "CORD_PLG_MCP_CLI", "CORD_PLG_MCP_WORKSPACE", "PYTHONPATH"):
            self.env.pop(key, None)
        self.env.update({
            "HOME": str(self.home),
            "GIT_CONFIG_NOSYSTEM": "1",
            "LC_ALL": "C",
            "LANG": "C",
            # Do not inherit a developer's existing cord-plg command: shim
            # preflight must observe this isolated user's command resolution.
            "PATH": os.pathsep.join((str(user_bin), "/usr/bin", "/bin",
                                      "/usr/sbin", "/sbin", "/opt/homebrew/bin")),
        })

    def call(self, label, argv, cwd=None, stdin=b"", env=None):
        self.seq += 1
        merged = dict(self.env)
        if env:
            merged.update({str(k): str(v) for k, v in env.items()})
        argv = [str(v) for v in argv]
        started = time.perf_counter_ns()
        try:
            proc = subprocess.run(
                argv, cwd=str(cwd or ROOT), input=stdin, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, env=merged, timeout=self.args.timeout,
            )
            rc, out, err, timed_out = proc.returncode, proc.stdout, proc.stderr, False
        except subprocess.TimeoutExpired as exc:
            rc, out, err, timed_out = None, exc.stdout or b"", exc.stderr or b"", True
        stem = "%03d-%s" % (self.seq, "".join(c if c.isalnum() or c in "-_" else "-" for c in label))
        out_path = self.calls_dir / (stem + ".stdout")
        err_path = self.calls_dir / (stem + ".stderr")
        out_path.write_bytes(out)
        err_path.write_bytes(err)
        row = {
            "label": label, "argv": argv, "cwd": str(Path(cwd or ROOT).resolve()),
            "returncode": rc, "timed_out": timed_out,
            "duration_ms": round((time.perf_counter_ns() - started) / 1_000_000, 3),
            "stdout": str(out_path), "stderr": str(err_path),
        }
        self.calls.append(row)
        return rc, out, err

    def check(self, name, condition, detail=""):
        self.checks.append({
            "name": name,
            "result": "pass" if condition else "failed",
            "detail": str(detail)[:2000],
        })
        return condition

    def record(self, name, result, detail=""):
        self.checks.append({"name": name, "result": result, "detail": str(detail)[:2000]})

    @property
    def cli(self):
        return self.prefix / "bin/cord-plg"

    def cli_call(self, label, args, cwd=None, stdin=b"", env=None):
        merged = {"CORD_PLG_PREFIX": str(self.prefix)}
        if env:
            merged.update(env)
        return self.call(label, [self.cli, *args], cwd=cwd, stdin=stdin, env=merged)

    def git(self, *args):
        rc, out, err = self.call("git-" + args[0], ["git", *args], cwd=self.workspace)
        self.check("git " + " ".join(args), rc == 0, err.decode("utf-8", "replace"))

    def make_pack(self):
        rc, _, err = self.call(
            "make-standalone-pack",
            [PACKER, "--native", self.native, "--out", self.pack],
        )
        self.check("packer accepts --native/--out without --from", rc == 0,
                   err.decode("utf-8", "replace"))
        if rc != 0:
            return False
        paths = {str(p.relative_to(self.pack)) for p in self.pack.rglob("*")}
        forbidden = {
            "artifact", "pins", "pin.json", "bin/cord", "bin/ui",
            "bin/lib/plg-ui.py", "bin/lib/plg-loop.py", "bin/lib/plg-action.sh",
            "bin/lib/plg-effect.sh", "bin/lib/plg-workspace.sh",
            "bin/lib/plg-receipt.sh", "bin/lib/plg-active-handoff.sh",
        }
        self.check("pack contains no Core artifact or pin", not any(
            p == "artifact" or p.startswith("artifact/") or p == "pins" or
            p.startswith("pins/") or p in {"pin.json", "bin/cord"} for p in paths),
            sorted(paths))
        self.check("pack contains no UI", not any(p == "bin/ui" or p.startswith("bin/ui/")
                                                   or p == "bin/lib/plg-ui.py" for p in paths), sorted(paths))
        self.check("pack contains no Loop", not any("loop" in Path(p).name.lower() for p in paths), sorted(paths))
        workflows = sorted(p for p in paths if p.startswith("bin/workflows/") and not p.endswith("/"))
        self.check("pack contains exactly the six declared workflows",
                   workflows == ["bin/workflows/coding-v0.json", "bin/workflows/current-requirements-v0.json", "bin/workflows/delivery-stage-v0.json",
                                 "bin/workflows/final-task-v0.json", "bin/workflows/reviewed-task-v0.json",
                                 "bin/workflows/verified-task-v0.json"], workflows)
        self.check("pack excludes retired Core helpers", not (forbidden & paths), sorted(forbidden & paths))
        retired = {"bin/lib/" + name for name in (
            "plg-session.py", "plg-workflow.py", "plg_save_outcome.py",
            "plg-workspace-selection-store.py")}
        self.check("pack excludes retired rule helpers and test oracles",
                   not (retired & paths) and not any(
                       p == "tests" or p.startswith("tests/") for p in paths),
                   sorted(retired & paths))
        self.check("pack includes native store query transport",
                   "bin/lib/plg-store-query.py" in paths, sorted(paths))
        self.check("pack contains no shared Skill payload", not any(
            p == "skills" or p.startswith("skills/") or p.endswith("/SKILL.md") for p in paths),
            sorted(p for p in paths if "skill" in p.lower()))
        return True

    def reject_legacy_native(self):
        out = self.root / "legacy-native-pack-must-not-exist"
        source_before = tree_snapshot(self.legacy_native.parent)
        rc, stdout, stderr = self.call(
            "reject-legacy-native",
            [PACKER, "--native", self.legacy_native, "--out", out],
        )
        self.check("packer rejects native without standalone-v1 product protocol",
                   rc not in (0, None), (stdout + stderr).decode("utf-8", "replace"))
        self.check("legacy native rejection creates no pack", not out.exists(),
                   tree_snapshot(out))
        source_after = tree_snapshot(self.legacy_native.parent)
        self.check("legacy native protocol probe is read-only",
                   source_before == source_after,
                   snapshot_diff(source_before, source_after))

    def install_and_doctor(self):
        rc, out, err = self.call(
            "install", [self.pack / "install", "--json", "--verbose", "--prefix", self.prefix]
        )
        obj = parse_last_json(out)
        self.check("standalone install", rc == 0 and isinstance(obj, dict) and
                   obj.get("result") == "pass",
                   obj or (out + err).decode("utf-8", "replace"))
        if rc != 0:
            return False
        rc, out, err = self.cli_call("doctor", ["--json", "doctor"])
        obj = parse_last_json(out)
        self.check("doctor validates standalone installation structure and identity",
                   rc == 0 and isinstance(obj, dict) and
                   obj.get("result") == "pass", obj or (out + err).decode("utf-8", "replace"))
        if isinstance(obj, dict):
            self.facts.append({
                "name": "doctor_checkpoint_storage",
                "status": {
                    key: obj.get(key) for key in (
                        "checkpoint_store_read_ready", "checkpoint_store_write_ready",
                        "checkpoint_store_write_probe", "checkpoint_store_probe_result",
                        "checkpoint_store_probe_reason", "checkpoint_store_scope",
                        "checkpoint_store_cleanup", "host_sandbox_permission_required",
                    )
                },
                "note": "independent storage fact; top-level doctor pass is not storage readiness",
            })
        return rc == 0

    def setup_workspace(self):
        self.workspace.mkdir()
        self.git("init", "-q")
        self.git("config", "user.name", "Standalone Test")
        self.git("config", "user.email", "standalone@example.invalid")
        (self.workspace / "tracked.txt").write_text("basis\n", encoding="utf-8")
        self.git("add", "tracked.txt")
        self.git("commit", "-qm", "basis")

    def start_save_restart(self, poisoned=False):
        suffix = "-poison" if poisoned else ""
        env = None
        if poisoned:
            self.poison.mkdir(exist_ok=True)
            script = "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> \"$CORD_TEST_POISON_LOG\"\nexit 97\n"
            for name in ("python", "python3"):
                path = self.poison / name
                path.write_text(script, encoding="utf-8")
                path.chmod(0o755)
            env = {
                "PATH": str(self.poison) + os.pathsep + self.env.get("PATH", os.environ.get("PATH", "")),
                "CORD_TEST_POISON_LOG": str(self.poison_log),
            }
        rc, out, err = self.cli_call("start" + suffix, ["--json", "start"], self.workspace, env=env)
        obj = parse_last_json(out)
        self.check("ordinary start passes" + suffix, rc == 0 and isinstance(obj, dict) and
                   obj.get("result") == "ready", obj or err.decode("utf-8", "replace"))
        payload = {
            "objective": "standalone continuation",
            "constraints": ["no Core"],
            "stage": "black-box acceptance",
            "unresolved": ["restart proof"],
            "evidenceRefs": [],
            "next": "restart",
        }
        rc, out, err = self.cli_call("save" + suffix, ["--json", "memory", "save"], self.workspace,
                                      stdin=json.dumps(payload).encode(), env=env)
        obj = parse_last_json(out)
        self.check("ordinary save passes" + suffix, rc == 0 and isinstance(obj, dict) and
                   obj.get("result") == "pass", obj or err.decode("utf-8", "replace"))
        rc, out, err = self.cli_call("restart" + suffix, ["--json", "start"], self.workspace, env=env)
        obj = parse_last_json(out)
        self.check("restart resumes saved continuation" + suffix,
                   rc == 0 and isinstance(obj, dict) and obj.get("result") == "ready" and
                   obj.get("mode") == "resume", obj or err.decode("utf-8", "replace"))
        if poisoned:
            lines = self.poison_log.read_text(errors="replace").splitlines() if self.poison_log.exists() else []
            self.check("ordinary native hot path never invokes Python", not lines, lines)

    def retired_surfaces(self):
        commands = [
            ("action", ["--json", "action", "show", "call-retired"]),
            ("effect", ["--json", "effect", "write"]),
            ("workspace", ["--json", "workspace", "setup"]),
            ("owner", ["--json", "owner", "setup"]),
            ("ui", ["ui", "--no-open"]),
            ("loop", ["--json", "loop", "show"]),
        ]
        for name, args in commands:
            before = tree_snapshot(self.prefix / "workspace-checkpoints")
            rc, out, err = self.cli_call("retired-" + name, args, self.workspace)
            after = tree_snapshot(self.prefix / "workspace-checkpoints")
            self.check("retired %s rejects" % name, rc not in (0, None),
                       (out + err).decode("utf-8", "replace"))
            self.check("retired %s writes no checkpoint bytes" % name, before == after,
                       {"before": before, "after": after})

        before = tree_snapshot(self.prefix / "workspace-checkpoints")
        rc, out, err = self.cli_call("retired-full-mcp", ["mcp"], self.workspace,
                                      stdin=b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}\n',
                                      env={"CORD_PLG_MCP_TOOLS": "full"})
        self.check("retired full MCP surface rejects", rc not in (0, None),
                   (out + err).decode("utf-8", "replace"))
        self.check("retired full MCP writes no checkpoint bytes", before == tree_snapshot(
            self.prefix / "workspace-checkpoints"))

    def old_prefix_preserved(self):
        old = self.root / "old-prefix"
        (old / "home").mkdir(parents=True)
        (old / "home/call-ledger.sqlite").write_bytes(b"legacy-ledger\x00")
        (old / "foreign.txt").write_text("preserve exactly\n", encoding="utf-8")
        before = tree_snapshot(old)
        rc, out, err = self.call("old-prefix-install", [self.pack / "install", "--prefix", old])
        self.check("old nonempty prefix refuses migration", rc not in (0, None),
                   (out + err).decode("utf-8", "replace"))
        self.check("old nonempty prefix preserves snapshotted state bytes and nodes",
                   before == tree_snapshot(old),
                   {"before": before, "after": tree_snapshot(old)})

    def doctor_old_markers_preserved(self):
        old = self.root / "old-doctor-prefix"
        old.mkdir()
        # Deliberately copy only the three ambiguous legacy-looking markers.
        # The standalone product profile, CLI, and native pair are absent.
        for name in ("owner", "manifest.json", "ready"):
            shutil.copy2(self.prefix / name, old / name)
        before = tree_snapshot(old)
        before_seal = snapshot_seal(before)
        rc, out, err = self.call(
            "doctor-old-markers",
            [self.cli, "--json", "doctor", "--prefix", old],
            env={"CORD_PLG_PREFIX": str(self.prefix)},
        )
        after = tree_snapshot(old)
        after_seal = snapshot_seal(after)
        self.check("doctor refuses old prefix missing standalone markers",
                   rc not in (0, None), (out + err).decode("utf-8", "replace"))
        self.check("doctor preserves old owner/manifest/ready prefix bytes",
                   before_seal == after_seal,
                   {"before": before_seal, "after": after_seal,
                    "changed": snapshot_diff(before, after)})

    def dataset_basis_ordinary(self):
        self.dataset.mkdir()
        (self.dataset / "cord-basis.json").write_text(json.dumps({
            "kind": "cord-dataset-manifest",
            "dataset_id": "standalone-dataset",
            "version": "1",
            "schema_version": "1",
            "files": [],
        }, separators=(",", ":")) + "\n", encoding="utf-8")
        rc, out, err = self.cli_call("dataset-start", ["--json", "start"], self.dataset)
        obj = parse_last_json(out)
        self.check("dataset basis remains an ordinary provider", rc == 0 and
                   isinstance(obj, dict) and obj.get("result") == "ready",
                   obj or (out + err).decode("utf-8", "replace"))
        payload = {
            "objective": "dataset continuation", "constraints": ["no Core"],
            "stage": "dataset provider", "unresolved": [], "evidenceRefs": [],
            "next": "resume dataset",
        }
        rc, out, err = self.cli_call("dataset-save", ["--json", "memory", "save"], self.dataset,
                                      stdin=json.dumps(payload).encode())
        obj = parse_last_json(out)
        self.check("dataset basis save remains available", rc == 0 and
                   isinstance(obj, dict) and obj.get("result") == "pass",
                   obj or (out + err).decode("utf-8", "replace"))
        rc, out, err = self.cli_call("dataset-restart", ["--json", "start"], self.dataset)
        obj = parse_last_json(out)
        self.check("dataset basis restart resumes", rc == 0 and isinstance(obj, dict) and
                   obj.get("result") == "ready" and obj.get("mode") == "resume",
                   obj or (out + err).decode("utf-8", "replace"))

    def installed_native_start_reports_store_scope(self):
        store = self.prefix / "workspace-checkpoints"
        saved = self.prefix / "workspace-checkpoints.test-saved"
        expected_scope = str(store)
        self.check("installed-native scope fixture uses a long prefix",
                   len(expected_scope.encode("utf-8")) > 120, expected_scope)
        store.rename(saved)
        store.write_text("directory unavailable fixture\n", encoding="utf-8")
        try:
            rc, out, err = self.cli_call(
                "installed-native-start-store-unavailable", ["--json", "start"], self.workspace
            )
            obj = parse_last_json(out)
            self.check("installed native start refuses unavailable checkpoint directory",
                       rc not in (0, None) and isinstance(obj, dict) and
                       obj.get("result") == "failed",
                       obj or (out + err).decode("utf-8", "replace"))
            native_scope = obj.get("checkpoint_store_scope") if isinstance(obj, dict) else None
            self.check(
                "installed native start returns exact checkpoint_store_scope",
                native_scope == expected_scope,
                {"expected": expected_scope, "actual": native_scope, "response": obj,
                 "note": "native and natural dataset cold paths both retain recovery scope"},
            )
        finally:
            store.unlink(missing_ok=True)
            saved.rename(store)

    def installed_dataset_cold_start_reports_store_scope(self):
        # Natural production routing: native sees cord-basis.json before reading
        # the checkpoint store and delegates to the ordinary Python provider path.
        # No compatibility environment switch is used.
        store = self.prefix / "workspace-checkpoints"
        saved = self.prefix / "workspace-checkpoints.dataset-cold-saved"
        expected_scope = str(store)
        store.rename(saved)
        store.write_text("directory unavailable fixture\n", encoding="utf-8")
        before = tree_snapshot(self.prefix)
        try:
            rc, out, err = self.cli_call(
                "installed-dataset-natural-cold-start-store-unavailable",
                ["--json", "start"], self.dataset,
            )
            obj = parse_last_json(out)
            self.check("installed dataset naturally enters cold path and refuses unavailable store",
                       rc not in (0, None) and isinstance(obj, dict) and
                       obj.get("result") == "failed",
                       obj or (out + err).decode("utf-8", "replace"))
            self.check("installed dataset cold path returns exact checkpoint_store_scope",
                       isinstance(obj, dict) and
                       obj.get("checkpoint_store_scope") == expected_scope,
                       {"expected": expected_scope,
                        "actual": obj.get("checkpoint_store_scope") if isinstance(obj, dict) else None,
                        "response": obj})
            after = tree_snapshot(self.prefix)
            self.check("installed dataset cold failure writes no prefix bytes",
                       snapshot_seal(before) == snapshot_seal(after),
                       snapshot_diff(before, after))
        finally:
            store.unlink(missing_ok=True)
            saved.rename(store)

    def protected_refusals(self):
        explicit = self.root / "explicit-core-handoff"
        explicit.mkdir()
        request = explicit / "request.json"
        capsule = explicit / "capsule.json"
        request.write_text("{}\n", encoding="utf-8")
        capsule.write_text("{}\n", encoding="utf-8")
        before = tree_snapshot(self.prefix)
        rc, out, err = self.cli_call(
            "explicit-core-handoff",
            ["--json", "start", "--request", request, "--capsule", capsule,
             "--sha256", "sha256:" + digest(capsule)],
            self.workspace,
        )
        self.check("explicit Core request/capsule operation rejects", rc not in (0, None),
                   (out + err).decode("utf-8", "replace"))
        self.check("explicit Core request/capsule preserves snapshotted prefix state",
                   before == tree_snapshot(self.prefix))

        handoffs = self.prefix / "handoffs"
        handoffs.mkdir(mode=0o700)
        (handoffs / "active.json").write_text('{"schema_version":"plg-active-handoff/v1"}\n', encoding="utf-8")
        (handoffs / "active.json").chmod(0o600)
        before = tree_snapshot(self.prefix)
        before_seal = snapshot_seal(before)
        for label, args, payload in (
            ("handoff-start", ["--json", "start"], b""),
            ("handoff-save", ["--json", "memory", "save"], json.dumps({"stage_note": "must refuse"}).encode()),
        ):
            rc, out, err = self.cli_call(label, args, self.workspace, stdin=payload)
            self.check(label + " refuses", rc not in (0, None), (out + err).decode("utf-8", "replace"))
            after = tree_snapshot(self.prefix)
            self.check(label + " preserves snapshotted prefix state", before == after,
                       snapshot_diff(before, after))
            if label == "handoff-save":
                after_seal = snapshot_seal(after)
                self.check("protected save preserves snapshotted prefix-state seal",
                           before_seal == after_seal,
                           {"before": before_seal, "after": after_seal,
                            "changed": snapshot_diff(before, after)})

    def retired_core_marker_refusals(self):
        fixtures = self.root / "retired-core-marker-fixtures"
        fixtures.mkdir()
        source_before = tree_snapshot(self.prefix)
        markers = (
            ("bin-cord", Path("bin/cord")),
            ("pin-json", Path("pin.json")),
            ("pins-cord-core", Path("pins/cord-core.json")),
            ("handoffs", Path("handoffs")),
        )
        for marker_name, relative in markers:
            for shape in ("dangling-symlink", "corrupt-file"):
                fixture = fixtures / (marker_name + "-" + shape)
                shutil.copytree(self.prefix, fixture, symlinks=True)
                marker = fixture / relative
                if marker.exists() or marker.is_symlink():
                    if marker.is_dir() and not marker.is_symlink():
                        shutil.rmtree(marker)
                    else:
                        marker.unlink()
                marker.parent.mkdir(parents=True, exist_ok=True)
                if shape == "dangling-symlink":
                    marker.symlink_to(fixture / "missing-retired-core-target")
                else:
                    marker.write_bytes(b"corrupt retired Core marker\x00\xff\n")

                before = tree_snapshot(fixture)
                before_seal = snapshot_seal(before)
                copied_cli = fixture / "bin/cord-plg"
                for operation, args, payload in (
                    ("start", ["--json", "start"], b""),
                    ("save", ["--json", "memory", "save"],
                     json.dumps({"stage_note": "must reject retired Core marker"}).encode()),
                ):
                    label = "core-marker-%s-%s-%s" % (marker_name, shape, operation)
                    rc, out, err = self.call(
                        label, [copied_cli, *args], cwd=self.workspace, stdin=payload,
                        env={"CORD_PLG_PREFIX": str(fixture)},
                    )
                    self.check(label + " rejects", rc not in (0, None),
                               (out + err).decode("utf-8", "replace"))
                    after = tree_snapshot(fixture)
                    after_seal = snapshot_seal(after)
                    self.check(label + " preserves snapshotted prefix-state seal",
                               before_seal == after_seal,
                               {"before": before_seal, "after": after_seal,
                                "changed": snapshot_diff(before, after)})

        source_after = tree_snapshot(self.prefix)
        self.check("Core-marker fixtures do not modify the real installed prefix",
                   source_before == source_after,
                   snapshot_diff(source_before, source_after))

    def mcp_core(self):
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": PROTOCOL, "capabilities": {},
                "clientInfo": {"name": "standalone-test", "version": "1"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "memory_start", "arguments": {"workspace": str(self.workspace)}}},
            {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "memory_save", "arguments": {"workspace": str(self.workspace),
                                                         "stage_note": "saved through MCP"}}},
        ]
        stdin = ("\n".join(json.dumps(row, separators=(",", ":")) for row in requests) + "\n").encode()
        rc, out, err = self.cli_call("mcp-core", ["mcp"], self.workspace, stdin=stdin)
        replies = []
        for line in out.decode("utf-8", "replace").splitlines():
            try:
                replies.append(json.loads(line))
            except json.JSONDecodeError:
                pass
        by_id = {row.get("id"): row for row in replies if isinstance(row, dict) and "id" in row}
        tools = ((by_id.get(2, {}).get("result") or {}).get("tools") or [])
        names = [tool.get("name") for tool in tools]
        self.check("MCP server exits cleanly at EOF", rc == 0, err.decode("utf-8", "replace"))
        self.check("MCP tools/list exposes exactly the core three", names == ["memory_start", "memory_save", "verify"], names)
        for ident, name in ((3, "memory_start"), (4, "memory_save")):
            reply = by_id.get(ident, {})
            self.check("MCP %s succeeds" % name,
                       "result" in reply and not (reply.get("result") or {}).get("isError"), reply)

    def finish(self):
        failed = [row for row in self.checks if row["result"] == "failed"]
        unknown = [row for row in self.checks if row["result"] not in ("pass", "failed")]
        native_root = self.native.parent
        native_tree = {
            name: tree_snapshot(native_root).get(name, "absent")
            for name in ("cord-plg-native", "cord-plg-native.sha256",
                         "cord-plg-bootstrap", "cord-plg-bootstrap.sha256")
        }
        installed_cli_tree = tree_snapshot(self.prefix / "bin")
        summary = {
            "schema": "cord-plg-standalone-pack-acceptance/v1",
            "result": aggregate_result(self.checks),
            "evidence_dir": str(self.root),
            "native_source": {
                "path": str(self.native),
                "tree": native_tree,
                "seal": snapshot_seal(native_tree),
            },
            "legacy_native_protocol_probe": {
                "path": str(self.legacy_native),
                "kind": "real_preserved_binary" if self.legacy_native_real else "synthetic_interface_stub",
                "note": ("generation/protocol rejection only; not a signature or authenticity proof"
                         if self.legacy_native_real else
                         "synthetic old-interface stub, not evidence about a historical binary"),
                "sha256": "sha256:" + digest(self.legacy_native),
            },
            "installed_cli": {
                "root": str(self.prefix / "bin"),
                "tree": installed_cli_tree,
                "seal": snapshot_seal(installed_cli_tree),
            },
            "calls": self.calls,
            "checks": self.checks,
            "facts": self.facts,
            "snapshot_scope_note": (
                "tree seals cover node kind, selected modes, symlink targets, and file bytes; "
                "they do not prove unchanged directory metadata timestamps or absence of transient writes"
            ),
            "failed": len(failed),
            "inconclusive": len(unknown),
        }
        (self.root / "summary.json").write_text(
            json.dumps(summary, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        print(json.dumps({"result": summary["result"], "evidence_dir": str(self.root),
                          "checks": len(self.checks), "failed": len(failed)}, sort_keys=True))
        return 0 if summary["result"] == "pass" else 1


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native", type=Path, required=True,
                        help="real cord-plg-native; adjacent bootstrap and sidecars are required")
    parser.add_argument(
        "--legacy-native", type=Path,
        help=("optional real pre-standalone native for the protocol-generation rejection negative; "
              "when omitted, use a clearly labelled synthetic old-interface stub"),
    )
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    native = args.native.resolve()
    required = [native, native.with_name("cord-plg-native.sha256"),
                native.with_name("cord-plg-bootstrap"),
                native.with_name("cord-plg-bootstrap.sha256")]
    missing = [str(path) for path in required if not path.is_file()]
    if missing or not os.access(native, os.X_OK):
        parser.error("--native must name a real executable native pair; missing/invalid: " +
                     ", ".join(missing or [str(native)]))
    if args.legacy_native is not None and (
            not args.legacy_native.is_file() or not os.access(args.legacy_native, os.X_OK)):
        parser.error("--legacy-native must name the preserved pre-standalone executable")

    harness = Harness(args)
    harness.reject_legacy_native()
    if harness.make_pack() and harness.install_and_doctor():
        harness.setup_workspace()
        harness.start_save_restart()
        harness.start_save_restart(poisoned=True)
        harness.retired_surfaces()
        harness.old_prefix_preserved()
        harness.doctor_old_markers_preserved()
        harness.dataset_basis_ordinary()
        harness.installed_native_start_reports_store_scope()
        harness.installed_dataset_cold_start_reports_store_scope()
        harness.protected_refusals()
        # Run MCP last: the protected handoff is intentionally still present,
        # so remove only the test-created marker after proving byte preservation.
        shutil.rmtree(harness.prefix / "handoffs")
        harness.mcp_core()
        harness.retired_core_marker_refusals()
    return harness.finish()


if __name__ == "__main__":
    raise SystemExit(main())
