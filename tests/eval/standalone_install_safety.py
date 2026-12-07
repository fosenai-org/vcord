#!/usr/bin/env python3
"""Standalone installer safety contracts migrated from the retired Core suite.

This is an isolated real-pack black box, not LIVE host evidence.  It reuses the
standalone pack harness for command capture and assertions, while keeping every
installation under the retained evidence directory.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import stat
from types import SimpleNamespace

from standalone_pack import (
    PACKER,
    Harness,
    aggregate_result,
    digest,
    snapshot_diff,
    snapshot_seal,
    tree_snapshot,
)


CONTRACT_MAP = [
    {
        "old": "tests/acceptance/run.sh sections 6, 14, 15 and beta1-start-install-projection bootstrap checks",
        "new": "doctor rejects changed native/bootstrap bytes or hashes and changed profile/manifest/ready identity",
        "disposition": "migrated_without_Core_identity",
    },
    {
        "old": "tests/acceptance/run.sh sections 7, 8, 10",
        "new": "empty-prefix install, nonempty-prefix refusal, foreign-prefix refusal, and exact-prefix uninstall",
        "disposition": "migrated",
    },
    {
        "old": "tests/acceptance/run.sh JSON I/O failures and beta1-start-install-projection publish rollback",
        "new": "PATH-only cp/mv faults yield JSON failure and remove staging without production fault hooks",
        "disposition": "migrated_fresh_install_only",
    },
    {
        "old": "tests/acceptance/beta1-start-install-projection.sh shim and shared-skill ownership",
        "new": "trusted-bin selection, HOME aliases, foreign shim refusal; retired Skill migration in optional_skill.py",
        "disposition": "migrated",
    },
    {
        "old": "tests/acceptance/beta1-install-loading-points.sh and beta1-loading-points-json.sh",
        "new": "one real JSON-hook host preserves user content across install/doctor/uninstall",
        "disposition": "migrated_representative_adapter",
    },
    {
        "old": "tests/acceptance/run.sh JSON argument ordering, early language, and malformed native metadata",
        "new": "exact single-object JSON failures, localized missing-Python refusal, and pre-exec NUL-sidecar rejection",
        "disposition": "migrated_without_retired_Core_options",
    },
]


def parse_exact_json(raw):
    """Accept exactly one JSON object (surrounding JSON whitespace is allowed)."""
    try:
        value = json.loads(raw)
    except (ValueError, UnicodeError):
        return None
    return value if isinstance(value, dict) else None


def path_absent(path):
    """Unlike Path.exists(), dangling symlinks are present and must fail absence."""
    return not os.path.lexists(path)


def path_presence(path):
    return {"lexists": os.path.lexists(path), "is_symlink": Path(path).is_symlink()}


class SafetyHarness:
    def __init__(self, args):
        shared_args = SimpleNamespace(
            native=args.native,
            legacy_native=None,
            evidence_dir=args.evidence_dir,
            timeout=args.timeout,
        )
        self.base = Harness(shared_args)
        self.root = self.base.root
        self.pack = self.base.pack
        self.cases = self.root / "safety-cases"
        self.cases.mkdir()

    @property
    def checks(self):
        return self.base.checks

    def check(self, name, condition, detail=""):
        return self.base.check(name, condition, detail)

    def case(self, name, with_json_host=False, empty_prefix=False):
        root = self.cases / name
        home = root / "home"
        user_bin = home / ".local/bin"
        user_bin.mkdir(parents=True)
        home.chmod(0o700)
        (home / ".local").chmod(0o700)
        user_bin.chmod(0o700)
        prefix = root / "prefix"
        if empty_prefix:
            prefix.mkdir()
        if with_json_host:
            host = home / ".claude"
            host.mkdir()
            (host / "CLAUDE.md").write_text(
                "# user instructions\n\nkeep-user-instruction\n", encoding="utf-8"
            )
            (host / "settings.json").write_text(
                json.dumps({
                    "hooks": {
                        "SessionStart": [{
                            "matcher": "",
                            "hooks": [{"type": "command", "command": "/usr/bin/true"}],
                        }]
                    },
                    "theme": "dark",
                }, indent=2) + "\n",
                encoding="utf-8",
            )
        env = {
            "HOME": str(home),
            "PATH": os.pathsep.join((
                str(user_bin), "/usr/bin", "/bin", "/usr/sbin", "/sbin",
                "/opt/homebrew/bin",
            )),
            "CORD_PLG_PREFIX": str(prefix),
        }
        return root, home, prefix, env

    def call(self, label, argv, env, cwd=None):
        return self.base.call(label, argv, env=env, cwd=cwd)

    def install(self, name, home, prefix, env, extra_env=None):
        merged = dict(env)
        if extra_env:
            merged.update(extra_env)
        rc, out, err = self.call(
            name + "-install",
            [self.pack / "install", "--json", "--prefix", prefix],
            merged,
        )
        return rc, parse_exact_json(out), out, err

    def require_install(self, name, home, prefix, env):
        rc, obj, out, err = self.install(name, home, prefix, env)
        self.check(
            name + " install passes",
            rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass"
            and obj.get("ready_class") == "standalone",
            obj or (out + err).decode("utf-8", "replace"),
        )
        return rc == 0

    def doctor(self, name, prefix, env):
        return self.call(
            name + "-doctor",
            [prefix / "bin/cord-plg", "--json", "doctor", "--prefix", prefix],
            env,
        )

    def uninstall(self, name, prefix, env):
        return self.call(
            name + "-uninstall",
            [prefix / "bin/cord-plg", "--json", "uninstall", "--prefix", prefix],
            env,
        )

    def stage_paths(self, prefix):
        return sorted(prefix.parent.glob(prefix.name + ".staging.*"))

    def doctor_tamper_cases(self):
        def executable_probe(path, marker):
            # Replace the inode: Linux may still hold the installed image open.
            probe = path.with_name(path.name + ".tampered")
            probe.write_text(
                "#!/bin/sh\nprintf executed > \"$CORD_TEST_EXEC_MARKER\"\n"
                "printf 'standalone-v1\\n'\n",
                encoding="utf-8",
            )
            probe.chmod(0o700)
            probe.replace(path)
            return {"CORD_TEST_EXEC_MARKER": str(marker)}

        def replace_hash(path):
            path.write_bytes(b"not-a-sha256\x00trailing-data\n")
            return {}

        def dangling_hash(path):
            path.unlink()
            path.symlink_to("missing-generation.sha256")
            return {}

        def replace_profile(path):
            path.write_text(json.dumps({
                "kind": "cord-plg-product-profile",
                "version": 1,
                "profile": "retired-profile",
            }) + "\n", encoding="utf-8")
            return {}

        def replace_manifest(path):
            obj = json.loads(path.read_text(encoding="utf-8"))
            obj["product_profile"] = "retired-profile"
            path.write_text(json.dumps(obj, sort_keys=True) + "\n", encoding="utf-8")
            return {}

        def replace_ready(path):
            path.write_text("kind=cord-plg-ready\nclass=production\n", encoding="utf-8")
            return {}

        cases = (
            ("native-bytes", "bin/cord-plg-native", executable_probe),
            ("native-hash-malformed", "bin/cord-plg-native.sha256", replace_hash),
            ("bootstrap-bytes", "bin/cord-plg-bootstrap", executable_probe),
            ("bootstrap-hash-dangling", "bin/cord-plg-bootstrap.sha256", dangling_hash),
            ("product-profile", "product-profile.json", replace_profile),
            ("manifest-profile", "manifest.json", replace_manifest),
            ("ready-class", "ready", replace_ready),
        )
        for name, relative, mutate in cases:
            _, home, prefix, env = self.case("doctor-" + name)
            if not self.require_install("doctor-" + name, home, prefix, env):
                continue
            marker = prefix.parent / (name + "-must-not-execute")
            target = prefix / relative
            before_ready = (prefix / "ready").read_bytes()
            extra = mutate(target, marker) if mutate is executable_probe else mutate(target)
            rc, out, err = self.doctor("tampered-" + name, prefix, {**env, **extra})
            obj = parse_exact_json(out)
            self.check(
                "doctor rejects tampered " + name,
                rc not in (0, None) and isinstance(obj, dict)
                and obj.get("command") == "doctor" and obj.get("result") == "failed",
                obj or (out + err).decode("utf-8", "replace"),
            )
            self.check(
                "doctor never executes tampered " + name,
                path_absent(marker), path_presence(marker),
            )
            if name in ("product-profile", "manifest-profile"):
                self.check(
                    "unknown identity preserves ready for " + name,
                    (prefix / "ready").is_file()
                    and (prefix / "ready").read_bytes() == before_ready,
                    tree_snapshot(prefix),
                )
            else:
                self.check(
                    "known standalone identity revokes ready for " + name,
                    path_absent(prefix / "ready"), path_presence(prefix / "ready"),
                )

    def doctor_structural_failures(self):
        _, home, prefix, env = self.case("doctor-owner-manifest-id-mismatch")
        if self.require_install("doctor-owner-manifest-id-mismatch", home, prefix, env):
            manifest = prefix / "manifest.json"
            obj = json.loads(manifest.read_text(encoding="utf-8"))
            obj["install_id"] = "00000000-0000-0000-0000-000000000000"
            manifest.write_text(json.dumps(obj, sort_keys=True) + "\n", encoding="utf-8")
            before = tree_snapshot(prefix)
            rc, out, err = self.doctor("owner-manifest-id-mismatch", prefix, env)
            reply = parse_exact_json(out)
            after = tree_snapshot(prefix)
            self.check(
                "owner-manifest install_id mismatch never passes doctor",
                rc not in (0, None) and isinstance(reply, dict)
                and reply.get("command") == "doctor" and reply.get("result") == "failed",
                reply or (out + err).decode("utf-8", "replace"),
            )
            self.check(
                "unknown owner-manifest identity preserves full prefix including ready",
                before == after and "ready" in after,
                snapshot_diff(before, after),
            )

        _, home, prefix, env = self.case("doctor-missing-ready")
        if self.require_install("doctor-missing-ready", home, prefix, env):
            (prefix / "ready").unlink()
            before = tree_snapshot(prefix)
            rc, out, err = self.doctor("missing-ready", prefix, env)
            reply = parse_exact_json(out)
            after = tree_snapshot(prefix)
            self.check(
                "missing ready marker never passes doctor",
                rc not in (0, None) and isinstance(reply, dict)
                and reply.get("command") == "doctor" and reply.get("result") == "failed",
                reply or (out + err).decode("utf-8", "replace"),
            )
            self.check(
                "missing ready marker doctor makes no further prefix changes",
                before == after,
                snapshot_diff(before, after),
            )

        _, home, prefix, env = self.case("doctor-missing-required-module")
        if self.require_install("doctor-missing-required-module", home, prefix, env):
            module = prefix / "bin/lib/plg-checkpoint-store-probe.py"
            module.unlink()
            before = tree_snapshot(prefix)
            expected = dict(before)
            expected.pop("ready", None)
            rc, out, err = self.doctor("missing-required-module", prefix, env)
            reply = parse_exact_json(out)
            after = tree_snapshot(prefix)
            self.check(
                "missing ordinary required module never passes doctor",
                rc not in (0, None) and isinstance(reply, dict)
                and reply.get("command") == "doctor" and reply.get("result") == "failed"
                and "checkpoint module" in reply.get("reason", ""),
                reply or (out + err).decode("utf-8", "replace"),
            )
            self.check(
                "known standalone missing-module failure revokes only ready",
                after == expected and path_absent(prefix / "ready"),
                snapshot_diff(before, after),
            )

    def prefix_ownership(self):
        _, home, empty, env = self.case("empty-prefix", empty_prefix=True)
        self.require_install("empty-prefix", home, empty, env)

        _, home, busy, env = self.case("nonempty-prefix")
        busy.mkdir()
        (busy / "foreign.txt").write_text("preserve\n", encoding="utf-8")
        before = tree_snapshot(busy)
        rc, obj, out, err = self.install("nonempty-prefix", home, busy, env)
        self.check(
            "existing nonempty prefix is refused with JSON failure",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check(
            "existing nonempty prefix is byte-preserved",
            before == tree_snapshot(busy), snapshot_diff(before, tree_snapshot(busy)),
        )
        self.check("nonempty refusal leaves no staging", not self.stage_paths(busy), self.stage_paths(busy))

        root, home, foreign, env = self.case("foreign-prefix-uninstall")
        foreign.mkdir()
        (foreign / "foreign.txt").write_text("keep foreign\n", encoding="utf-8")
        before = tree_snapshot(foreign)
        rc, out, err = self.call(
            "foreign-prefix-uninstall",
            [self.pack / "bin/cord-plg", "--json", "uninstall", "--prefix", foreign],
            env,
        )
        obj = parse_exact_json(out)
        self.check(
            "foreign prefix uninstall is refused",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check(
            "foreign prefix uninstall preserves bytes",
            before == tree_snapshot(foreign), snapshot_diff(before, tree_snapshot(foreign)),
        )

    def transactional_failures(self):
        for command in ("cp", "mv"):
            root, home, prefix, env = self.case(command + "-failure")
            fault_bin = root / "fault-bin"
            fault_bin.mkdir()
            marker = root / (command + "-fault-hit")
            if command == "cp":
                body = (
                    "case \"${2:-}\" in *.staging.*/bin/cord-plg-bootstrap) "
                    "printf hit > \"$CORD_TEST_FAULT_HIT\"; exit 73;; esac\n"
                    "exec /bin/cp \"$@\"\n"
                )
            else:
                body = (
                    "case \"${1:-}\" in *.staging.*) "
                    "printf hit > \"$CORD_TEST_FAULT_HIT\"; exit 74;; esac\n"
                    "exec /bin/mv \"$@\"\n"
                )
            shim = fault_bin / command
            shim.write_text("#!/bin/sh\n" + body, encoding="utf-8")
            shim.chmod(0o700)
            fault_env = {
                "PATH": str(fault_bin) + os.pathsep + env["PATH"],
                "CORD_TEST_FAULT_HIT": str(marker),
            }
            rc, obj, out, err = self.install(command + "-failure", home, prefix, env, fault_env)
            self.check(command + " fault is reached", marker.is_file(), tree_snapshot(root))
            self.check(
                command + " failure returns one failed JSON outcome",
                rc not in (0, None) and isinstance(obj, dict) and obj.get("command") == "install"
                and obj.get("result") == "failed",
                {"returncode": rc, "json": obj,
                 "raw": (out + err).decode("utf-8", "replace")},
            )
            self.check(command + " failure leaves no prefix", path_absent(prefix), path_presence(prefix))
            self.check(command + " failure cleans staging", not self.stage_paths(prefix), self.stage_paths(prefix))

        root, home, prefix, env = self.case("cleanup-failure")
        fault_bin = root / "fault-bin"
        fault_bin.mkdir()
        primary_hit = root / "primary-fault-hit"
        cleanup_hit = root / "cleanup-fault-hit"
        cp_shim = fault_bin / "cp"
        cp_shim.write_text(
            "#!/bin/sh\n"
            "case \"${2:-}\" in *.staging.*/bin/cord-plg-bootstrap) "
            "printf hit > \"$CORD_TEST_PRIMARY_FAULT_HIT\"; exit 73;; esac\n"
            "exec /bin/cp \"$@\"\n",
            encoding="utf-8",
        )
        rm_shim = fault_bin / "rm"
        rm_shim.write_text(
            "#!/bin/sh\n"
            "last=\nfor arg do last=$arg; done\n"
            "case \"$last\" in *.staging.*) "
            "if [ -e \"$CORD_TEST_PRIMARY_FAULT_HIT\" ] && [ -d \"$last\" ]; then "
            "printf hit > \"$CORD_TEST_CLEANUP_FAULT_HIT\"; exit 75; fi;; esac\n"
            "exec /bin/rm \"$@\"\n",
            encoding="utf-8",
        )
        cp_shim.chmod(0o700)
        rm_shim.chmod(0o700)
        rc, obj, out, err = self.install("cleanup-failure", home, prefix, env, {
            "PATH": str(fault_bin) + os.pathsep + env["PATH"],
            "CORD_TEST_PRIMARY_FAULT_HIT": str(primary_hit),
            "CORD_TEST_CLEANUP_FAULT_HIT": str(cleanup_hit),
        })
        nonempty_lines = [line for line in out.splitlines() if line.strip()]
        self.check(
            "cleanup failure is reached after primary failure",
            primary_hit.is_file() and cleanup_hit.is_file(), tree_snapshot(root),
        )
        self.check(
            "cleanup failure emits one honest failed JSON object",
            rc not in (0, None) and len(nonempty_lines) == 1 and isinstance(obj, dict)
            and obj.get("command") == "install" and obj.get("result") == "failed"
            and "failed to remove installer staging prefix" in obj.get("reason", ""),
            {"returncode": rc, "stdout": out.decode("utf-8", "replace"),
             "stderr": err.decode("utf-8", "replace")},
        )
        self.check("cleanup failure never publishes prefix", path_absent(prefix), path_presence(prefix))
        self.check(
            "cleanup failure evidence retains only the unremoved owned stage",
            len(self.stage_paths(prefix)) == 1,
            [str(path) for path in self.stage_paths(prefix)],
        )

    def cli_identity_and_arguments(self):
        root, home, prefix, env = self.case("cli-presentation", empty_prefix=True)
        cli = self.pack / "bin/cord-plg"
        native = self.pack / "bin/cord-plg-native"
        rc, out, err = self.call("cli-native-version-basis", [native, "--version"], env)
        identity = out.decode("utf-8", "replace").strip()
        if not self.check("native version basis is available", rc == 0
                          and identity.startswith("cord-plg-native "), identity):
            return
        version = identity.removeprefix("cord-plg-native ")
        expected = {"command": "version", "result": "pass", "native_version": version,
                    "native_sha256": "sha256:" + digest(native),
                    "cli_sha256": "sha256:" + digest(cli)}
        before = {"home": tree_snapshot(home), "prefix": tree_snapshot(prefix),
                  "pack": tree_snapshot(self.pack)}
        for name, args, machine in (
            ("human", ["--version"], False),
            ("json-before", ["--json", "--version"], True),
            ("json-after", ["--version", "--verbose", "--json"], True),
        ):
            rc, out, err = self.call("cli-version-" + name,
                                     [cli, *args, "--prefix", prefix], env)
            body = (parse_exact_json(out) == expected if machine else
                    out.decode("utf-8", "replace") ==
                    "cord-plg (native %s; cli %s)\n" % (version, expected["cli_sha256"]))
            self.check("version " + name + " identifies program bytes without an installation",
                       rc == 0 and not err and body, (out + err).decode("utf-8", "replace"))
        absent = root / "absent-prefix"
        rc, out, err = self.call("cli-version-absent-prefix",
                                 [cli, "--json", "--version", "--prefix", absent], env)
        self.check("version does not require or create a prefix", rc == 0 and not err
                   and parse_exact_json(out) == expected and path_absent(absent), out)
        for index, args in enumerate(([], ["help"], ["-h"], ["--help"])):
            rc, out, err = self.call("cli-help-%s" % index, [cli, *args], env)
            self.check("help spelling %s succeeds without an installation" % index,
                       rc == 0 and not err and b"Usage: cord-plg" in out
                       and b"--version" in out, out)
        rc, out, err = self.call("cli-help-json", [cli, "--json", "help"], env)
        obj = parse_exact_json(out)
        self.check("help JSON is one successful object", rc == 0 and not err
                   and isinstance(obj, dict) and obj.get("command") == "help"
                   and obj.get("result") == "pass", obj or out)
        for argument in ("--bogus", "frobnicate", "--native-bogus", "manifest-bogus"):
            for lang in ("en", "zh"):
                rc, out, err = self.call("cli-unknown-human-" + lang + argument,
                                         [cli, "--lang", lang, argument], env)
                text = (out + err).decode("utf-8", "replace")
                self.check("unknown argument stays an argument error " + lang + argument,
                           rc not in (0, None) and argument in text and "cord-plg help" in text
                           and "incomplete" not in text and "Safety checks" not in text
                           and "安装包不完整" not in text and "安全检查" not in text, text)
            rc, out, err = self.call("cli-unknown-json-" + argument,
                                     [cli, argument, "--json"], env)
            obj = parse_exact_json(out)
            self.check("unknown argument JSON remains actionable " + argument,
                       rc not in (0, None) and not err and isinstance(obj, dict)
                       and obj.get("result") == "failed"
                       and obj.get("reason") == "unexpected argument: " + argument
                       and obj.get("next") == "cord-plg help"
                       and obj.get("human_action_required") is False, obj or out)
        mixed = (
            ["doctor", "--version"], ["--version", "doctor"], ["--version", "--help"],
            ["--version", "--version"], ["--version", "--agent"], ["--version", "--hook"],
            ["--version", "--policy", "unused"], ["--version", "--phase", "work"],
            ["--version", "--policy", ""], ["--version", "--phase", ""],
            ["--version", "--carry-over"], ["--version", "--fresh"],
            ["--version", "--new-task"], ["--version", "--work-id", "unused"],
        )
        for index, args in enumerate(mixed):
            rc, out, err = self.call("cli-version-mixed-%s" % index,
                                     [cli, "--json", *args], env)
            obj = parse_exact_json(out)
            self.check("version refuses mixed operation %s" % index,
                       rc not in (0, None) and not err and isinstance(obj, dict)
                       and obj.get("result") == "failed" and "native_version" not in obj
                       and obj.get("next") == "cord-plg help"
                       and obj.get("human_action_required") is False, obj or out)
        after = {"home": tree_snapshot(home), "prefix": tree_snapshot(prefix),
                 "pack": tree_snapshot(self.pack)}
        self.check("CLI presentation and argument errors preserve home, prefix and pack",
                   before == after, snapshot_diff(before, after))

        if self.require_install("cli-presentation", home, prefix, env):
            installed = prefix / "bin/cord-plg"
            # Readiness metadata is deliberately broken; program bytes remain intact.
            (prefix / "manifest.json").write_text("invalid manifest\n", encoding="utf-8")
            before = {"home": tree_snapshot(home), "prefix": tree_snapshot(prefix)}
            rc, out, err = self.call("cli-version-installed-broken-prefix",
                                     [installed, "--json", "--version"], env)
            self.check("installed version does not claim or require prefix readiness",
                       rc == 0 and not err and parse_exact_json(out) == expected, out)
            after = {"home": tree_snapshot(home), "prefix": tree_snapshot(prefix)}
            self.check("installed version preserves even broken prefix bytes",
                       before == after, snapshot_diff(before, after))

        tampered = root / "tampered-pack"
        shutil.copytree(self.pack, tampered)
        marker = root / "tampered-native-executed"
        bad_native = tampered / "bin/cord-plg-native"
        bad_native.write_text("#!/bin/sh\nprintf ran > \"$CORD_TEST_EXEC_MARKER\"\n"
                              "printf 'cord-plg-native 999\\n'\n", encoding="utf-8")
        bad_native.chmod(0o700)
        before = tree_snapshot(tampered)
        rc, out, err = self.call("cli-version-tampered-native",
                                 [tampered / "bin/cord-plg", "--json", "--version"],
                                 {**env, "CORD_TEST_EXEC_MARKER": str(marker)})
        obj = parse_exact_json(out)
        self.check("version refuses corrupt native before executing it",
                   rc not in (0, None) and not err and isinstance(obj, dict)
                   and obj.get("result") == "failed"
                   and "native" in obj.get("reason", "") and path_absent(marker), obj or out)
        self.check("failed version leaves corrupt program bytes unchanged",
                   before == tree_snapshot(tampered), tree_snapshot(tampered))

    def installer_protocol_failures(self):
        root, home, prefix, env = self.case("nul-bootstrap-sidecar")
        tampered_pack = root / "pack"
        shutil.copytree(self.pack, tampered_pack)
        bootstrap = tampered_pack / "bin/cord-plg-bootstrap"
        marker = root / "tampered-bootstrap-executed"
        bootstrap.write_text(
            "#!/bin/sh\nprintf executed > \"$CORD_TEST_EXEC_MARKER\"\n"
            "case \"${1:-}\" in --version) printf 'cord-plg-bootstrap forged\\n';; "
            "*) exit 0;; esac\n",
            encoding="utf-8",
        )
        bootstrap.chmod(0o700)
        (tampered_pack / "bin/cord-plg-bootstrap.sha256").write_bytes(
            digest(bootstrap).encode("ascii") + b"\x00trailing\n"
        )
        rc, out, err = self.call(
            "nul-bootstrap-sidecar-install",
            [tampered_pack / "install", "--json", "--prefix", prefix],
            {**env, "CORD_TEST_EXEC_MARKER": str(marker)},
        )
        obj = parse_exact_json(out)
        self.check(
            "NUL bootstrap sidecar refuses install with exact failed JSON",
            rc not in (0, None) and isinstance(obj, dict)
            and obj.get("command") == "install" and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check("NUL sidecar rejection never executes bootstrap", path_absent(marker), path_presence(marker))
        self.check("NUL sidecar rejection creates no prefix", path_absent(prefix), path_presence(prefix))
        self.check("NUL sidecar rejection leaves no staging", not self.stage_paths(prefix), self.stage_paths(prefix))

        _, _, prefix, env = self.case("json-argument-errors")
        cli = self.pack / "bin/cord-plg"
        argument_cases = (
            ("json-before-command", ["--json", "doctor", "--unexpected"]),
            ("json-after-verbose", ["doctor", "--verbose", "--json", "--unexpected"]),
            ("json-before-verbose", ["doctor", "--json", "--verbose", "--unexpected"]),
        )
        for name, args in argument_cases:
            rc, out, err = self.call(name, [cli, *args, "--prefix", prefix], env)
            obj = parse_exact_json(out)
            self.check(
                name + " emits one exact failed JSON object",
                rc not in (0, None) and isinstance(obj, dict)
                and obj.get("command") == "doctor" and obj.get("result") == "failed"
                and "unexpected argument" in obj.get("reason", "")
                and obj.get("human_action_required") is False,
                {"stdout": out.decode("utf-8", "replace"),
                 "stderr": err.decode("utf-8", "replace")},
            )

        root = self.cases / "missing-python-zh"
        zh_pack = root / "pack"
        root.mkdir()
        rc, out, err = self.base.call(
            "make-zh-pack",
            [PACKER, "--native", self.base.native, "--out", zh_pack, "--lang", "zh"],
        )
        self.check(
            "Chinese standalone pack construction passes",
            rc == 0,
            (out + err).decode("utf-8", "replace"),
        )
        if rc == 0:
            home = root / "home"
            home.mkdir()
            home.chmod(0o700)
            no_python_path = root / "no-python-path"
            no_python_path.mkdir()
            missing_tool = []
            for name in ("dirname", "sed"):
                source = shutil.which(name, path="/usr/bin:/bin:/usr/sbin:/sbin")
                if source:
                    (no_python_path / name).symlink_to(source)
                else:
                    missing_tool.append(name)
            if missing_tool:
                self.base.record(
                    "localized missing-Python failure",
                    "inconclusive",
                    "required shell tools unavailable: " + ",".join(missing_tool),
                )
            else:
                prefix = root / "prefix"
                rc, out, err = self.call(
                    "missing-python-zh-install",
                    [zh_pack / "install", "--prefix", prefix],
                    {
                        "HOME": str(home),
                        "PATH": str(no_python_path),
                        "CORD_PLG_PREFIX": str(prefix),
                        "LC_ALL": "C",
                        "LANG": "C",
                    },
                )
                raw = (out + err).decode("utf-8", "replace")
                self.check(
                    "missing Python uses persisted Chinese failure before install",
                    rc == 2 and "本机缺少 python3" in raw
                    and "python3 is required" not in raw,
                    raw,
                )
                self.check("missing Python creates no prefix", path_absent(prefix), path_presence(prefix))

    def owner_failure_diagnostics(self):
        # Real first-run entry; faults are injected after the real rename via
        # PATH commands, never via product-only test switches or fake verdicts.
        faults = {
            "directory": ("prefix_directory", 1, "not_run"),
            "owner": ("owner_file", 1, "not_run"),
            "kind": ("owner_kind", 1, "not_run"),
            "installer": ("owner_installer", 1, "not_run"),
            "grep-error": ("owner_kind", 2, "not_run"),
            "id": ("install_id_equal", 1, "0"),
            "recovered": ("owner_kind", 1, "not_run"),
            "id-read-error": ("install_id_equal", 1, "2"),
        }
        wrapper = '''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
name = pathlib.Path(sys.argv[0]).name
prefix = pathlib.Path(os.environ["CORD_TEST_PREFIX"])
mode = os.environ["CORD_TEST_OWNER_FAULT"]
marker = pathlib.Path(os.environ["CORD_TEST_FAULT_HIT"])
args = sys.argv[1:]
if name == "mv":
    rc = subprocess.call(["/bin/mv", *args])
    if rc or len(args) != 2 or ".staging." not in args[0] or args[1] != str(prefix):
        sys.exit(rc)
    owner = prefix / "owner"
    original = owner.read_text()
    (prefix / "keep.txt").write_text("private-owner-canary")
    if mode == "directory":
        prefix.rename(str(prefix) + ".retained")
    elif mode == "owner":
        owner.rename(prefix / "owner.retained")
    else:
        if mode in ("kind", "recovered"):
            owner.write_text(original.replace("kind=cord-plg-prefix", "kind=foreign")
                             + "private=private-owner-canary\\n")
        elif mode == "installer":
            owner.write_text(original.replace("installer=cord-plg-plg-0", "installer=foreign"))
        elif mode == "id":
            owner.write_text("kind=cord-plg-prefix\\ninstaller=cord-plg-plg-0\\n"
                             "install_id=private-owner-canary\\n")
    marker.write_text(json.dumps({"original": original}))
    sys.exit(0)
if marker.exists() and args and args[-1] == str(prefix / "owner"):
    if name == "grep" and "kind=cord-plg-prefix" in args:
        if mode == "grep-error": sys.exit(2)
        if mode == "recovered":
            rc = subprocess.call([os.environ["CORD_TEST_REAL_GREP"], *args])
            if rc:
                (prefix / "owner").write_text(json.loads(marker.read_text())["original"])
            sys.exit(rc)
    if name == "awk" and mode == "id-read-error": sys.exit(2)
sys.exit(subprocess.call([os.environ["CORD_TEST_REAL_" + name.upper()], *args]))
'''
        for mode in ("normal", *faults):
            root, home, prefix, env = self.case("owner-diagnostic-" + mode)
            extra = {}
            if mode != "normal":
                fault_bin = root / "fault-bin"
                fault_bin.mkdir()
                for command in ("mv", "grep", "awk"):
                    target = fault_bin / command
                    target.write_text(wrapper, encoding="utf-8")
                    target.chmod(0o700)
                extra = {"PATH": str(fault_bin) + os.pathsep + env["PATH"],
                         "CORD_TEST_PREFIX": str(prefix), "CORD_TEST_OWNER_FAULT": mode,
                         "CORD_TEST_FAULT_HIT": str(root / "fault-hit"),
                         **{"CORD_TEST_REAL_" + name.upper(): shutil.which(name, path=env["PATH"])
                            for name in ("grep", "awk")}}
            rc, out, err = self.call("owner-diagnostic-" + mode,
                [self.pack / "install", "--json", "--prefix", prefix, "--skill", "none"],
                {**env, **extra})
            obj = parse_exact_json(out)
            diagnostics = re.findall(rb"owner_check phase=(\w+) predicate=(\w+) status=(\d+) read_status=(\w+)", err)
            snapshots = [parse_exact_json(line) for line in err.splitlines()
                         if line.startswith(b'{"kind": "cord-plg-install-diagnostic"')]
            if mode == "normal":
                self.check("normal install has no ownership failure diagnostic", rc == 0
                           and obj is not None and obj.get("result") == "pass"
                           and not diagnostics and not snapshots, (out + err).decode("utf-8", "replace"))
                continue
            label = "owner diagnostic " + mode
            self.check(label + " injected after real publication", (root / "fault-hit").is_file())
            self.check(label + " install still refuses with one JSON object", rc == (2 if mode == "id-read-error" else 1)
                       and obj is not None and obj.get("result") == "failed", obj)
            predicate, status, read_status = faults[mode]
            expected = tuple(x.encode() for x in ("published", predicate, str(status), read_status))
            self.check(label + " preserves first predicate status", bool(diagnostics)
                       and diagnostics[0] == expected
                       and sum(row[0] == b"published" for row in diagnostics) == 1, diagnostics)
            self.check(label + " snapshot is explicitly subsequent metadata", bool(snapshots)
                       and all(s and s.get("operation") == "prefix_ownership"
                               and s.get("observation") == "after_failed_predicate"
                               and set(s["paths"]) == {"prefix", "owner"} for s in snapshots), snapshots)
            self.check(label + " no owner content or ID leak", b"private-owner-canary" not in out + err)
            self.check(label + " no command or Skill publication",
                       path_absent(home / ".local/bin/cord-plg")
                       and path_absent(home / ".agents/skills/cord-plg"))
            # A subsequent successful ownership check may still clean up the
            # proven-owned prefix. Logging must not alter that existing rule.
            retained = Path(str(prefix) + ".retained") if mode == "directory" else prefix
            self.check(label + " existing cleanup policy preserved",
                       path_absent(prefix) if mode == "recovered" else (retained / "keep.txt").is_file())
            if mode == "recovered":
                self.check(label + " later normal file cannot erase the failure",
                           snapshots[0]["paths"]["owner"].get("kind") == "file")

    def post_publish_failures(self):
        # Shared Skill publication is retired; migration rollback is covered by optional_skill.py.
        root, home, prefix, env = self.case("post-shim-failure")
        fault_bin = root / "fault-bin"
        fault_bin.mkdir()
        state = root / "readlink-fault-hit"
        real_readlink = shutil.which("readlink", path=env["PATH"])
        if not real_readlink:
            self.base.record("post-shim failure rollback", "inconclusive", "readlink unavailable")
        else:
            shim = fault_bin / "readlink"
            shim.write_text(
                "#!/bin/sh\n"
                "case \"${1:-}\" in */.local/bin/cord-plg) "
                "if [ ! -e \"$CORD_TEST_FAULT_STATE\" ]; then "
                ": > \"$CORD_TEST_FAULT_STATE\"; printf '/foreign/target\\n'; exit 0; fi;; esac\n"
                "exec \"$CORD_TEST_REAL_READLINK\" \"$@\"\n",
                encoding="utf-8",
            )
            shim.chmod(0o700)
            rc, obj, out, err = self.install("post-shim-failure", home, prefix, env, {
                "PATH": str(fault_bin) + os.pathsep + env["PATH"],
                "CORD_TEST_FAULT_STATE": str(state),
                "CORD_TEST_REAL_READLINK": real_readlink,
            })
            self.check("post-shim verification fault is reached", state.is_file(), tree_snapshot(root))
            self.check(
                "post-shim failure returns failed JSON",
                rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
                obj or (out + err).decode("utf-8", "replace"),
            )
            published_shim = home / ".local/bin/cord-plg"
            published_skill = home / ".agents/skills/cord-plg"
            self.check("post-shim failure removes exact shim", path_absent(published_shim), path_presence(published_shim))
            self.check("post-shim failure removes exact prefix", path_absent(prefix), path_presence(prefix))
            self.check("post-shim failure leaves no shared skill", path_absent(published_skill), path_presence(published_skill))
            self.check("post-shim failure leaves no staging", not self.stage_paths(prefix), self.stage_paths(prefix))

    def trusted_command_selection(self):
        root = self.cases / "no-trusted-bin"
        home = root / "home"
        home.mkdir(parents=True)
        home.chmod(0o700)
        prefix = root / "prefix"
        env = {
            "HOME": str(home),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "CORD_PLG_PREFIX": str(prefix),
        }
        rc, obj, out, err = self.install("no-trusted-bin", home, prefix, env)
        self.check(
            "missing trusted user bin refuses install",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check("missing trusted user bin creates no prefix", path_absent(prefix), path_presence(prefix))

        root, home, prefix, env = self.case("symlinked-bin")
        trusted_bin = home / ".local/bin"
        trusted_bin.rmdir()
        escaped = root / "escaped-bin"
        escaped.mkdir()
        trusted_bin.symlink_to(escaped)
        before = tree_snapshot(escaped)
        rc, obj, out, err = self.install("symlinked-bin", home, prefix, env)
        self.check(
            "symlinked trusted bin refuses install",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check(
            "symlinked trusted bin target stays untouched",
            before == tree_snapshot(escaped), snapshot_diff(before, tree_snapshot(escaped)),
        )
        self.check("symlinked trusted bin creates no prefix", path_absent(prefix), path_presence(prefix))

        root, home, prefix, env = self.case("earlier-foreign-path-command")
        foreign_bin = root / "foreign-bin"
        foreign_bin.mkdir()
        foreign_command = foreign_bin / "cord-plg"
        foreign_command.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        foreign_command.chmod(0o700)
        before = foreign_command.read_bytes()
        foreign_env = dict(env)
        foreign_env["PATH"] = str(foreign_bin) + os.pathsep + env["PATH"]
        rc, obj, out, err = self.install(
            "earlier-foreign-path-command", home, prefix, foreign_env
        )
        self.check(
            "earlier foreign PATH command refuses install",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check("earlier foreign PATH command is unchanged", foreign_command.read_bytes() == before)
        self.check("earlier foreign PATH command creates no prefix", path_absent(prefix), path_presence(prefix))

        root = self.cases / "legitimate-home-alias"
        real_home = root / "real-home"
        alias_home = root / "alias-home"
        real_bin = real_home / ".local/bin"
        real_bin.mkdir(parents=True)
        real_home.chmod(0o700)
        (real_home / ".local").chmod(0o700)
        real_bin.chmod(0o700)
        alias_home.symlink_to(real_home)
        alias_bin = alias_home / ".local/bin"
        prefix = root / "prefix"
        env = {
            "HOME": str(alias_home),
            "PATH": os.pathsep.join((str(alias_bin), "/usr/bin", "/bin", "/usr/sbin", "/sbin")),
            "CORD_PLG_PREFIX": str(prefix),
        }
        if self.require_install("legitimate-home-alias", alias_home, prefix, env):
            shim = alias_bin / "cord-plg"
            self.check(
                "legitimate HOME alias publishes exact shim",
                os.path.lexists(shim) and shim.is_symlink()
                and os.readlink(shim) == str(prefix / "bin/cord-plg"),
                {"presence": path_presence(shim),
                 "target": os.readlink(shim) if shim.is_symlink() else None},
            )
            rc, out, err = self.uninstall("legitimate-home-alias", prefix, env)
            obj = parse_exact_json(out)
            self.check(
                "legitimate HOME alias uninstall succeeds",
                rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass",
                obj or (out + err).decode("utf-8", "replace"),
            )
            self.check("legitimate HOME alias removes exact shim", path_absent(shim), path_presence(shim))
            self.check("legitimate HOME alias removes exact prefix", path_absent(prefix), path_presence(prefix))

    def publish_ownership(self):
        root, home, prefix, env = self.case("foreign-shim")
        shim = home / ".local/bin/cord-plg"
        shim.write_text("foreign command\n", encoding="utf-8")
        before = shim.read_bytes()
        rc, obj, out, err = self.install("foreign-shim", home, prefix, env)
        self.check(
            "foreign shim blocks install",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check("foreign shim is unchanged", shim.read_bytes() == before, shim)
        self.check("foreign shim refusal creates no prefix", path_absent(prefix), path_presence(prefix))

        root, home, prefix, env = self.case("symlinked-bin-parent")
        shutil.rmtree(home / ".local")
        escaped = root / "escaped-local"
        (escaped / "bin").mkdir(parents=True)
        os.symlink(escaped, home / ".local")
        before = tree_snapshot(escaped)
        rc, obj, out, err = self.install("symlinked-bin-parent", home, prefix, env)
        self.check(
            "symlinked command parent blocks install",
            rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check(
            "symlinked command parent target is untouched",
            before == tree_snapshot(escaped), snapshot_diff(before, tree_snapshot(escaped)),
        )
        self.check("symlinked parent refusal creates no prefix", path_absent(prefix), path_presence(prefix))

        root, home, prefix, env = self.case("foreign-skill")
        skill = home / ".agents/skills/cord-plg/SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text("user skill\n", encoding="utf-8")
        before = skill.read_bytes()
        rc, obj, out, err = self.install("foreign-skill", home, prefix, env)
        self.check(
            "foreign shared skill does not block Skill-free install",
            rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass",
            obj or (out + err).decode("utf-8", "replace"),
        )
        self.check("foreign shared skill is unchanged", skill.read_bytes() == before, skill)
        if rc == 0:
            removed, out, err = self.uninstall("foreign-skill", prefix, env)
            self.check("Skill-free uninstall preserves foreign Skill", removed == 0 and skill.read_bytes() == before,
                       (out + err).decode("utf-8", "replace"))

        root, home, prefix, env = self.case("modified-shim-uninstall")
        if self.require_install("modified-shim-uninstall", home, prefix, env):
            shim = home / ".local/bin/cord-plg"
            shim.unlink()
            shim.write_text("user replacement\n", encoding="utf-8")
            before = shim.read_bytes()
            prefix_before = tree_snapshot(prefix)
            rc, out, err = self.uninstall("modified-shim", prefix, env)
            obj = parse_exact_json(out)
            self.check(
                "user-modified shim blocks uninstall",
                rc not in (0, None) and isinstance(obj, dict) and obj.get("result") == "failed",
                obj or (out + err).decode("utf-8", "replace"),
            )
            self.check("modified shim is preserved", shim.read_bytes() == before, shim)
            prefix_after = tree_snapshot(prefix)
            self.check(
                "modified shim refusal preserves full prefix seal",
                prefix_before == prefix_after,
                snapshot_diff(prefix_before, prefix_after),
            )

    def loading_points_and_exact_uninstall(self):
        root, home, prefix, env = self.case("loading-and-uninstall", with_json_host=True)
        if not self.require_install("loading-and-uninstall", home, prefix, env):
            return
        instruction = home / ".claude/CLAUDE.md"
        hooks_path = home / ".claude/settings.json"
        skill = home / ".agents/skills/cord-plg/SKILL.md"
        hook_obj = json.loads(hooks_path.read_text(encoding="utf-8"))
        commands = [
            hook.get("command")
            for entries in hook_obj.get("hooks", {}).values()
            for entry in entries
            for hook in entry.get("hooks", [])
        ]
        self.check(
            "install preserves user instruction and adds managed block",
            "keep-user-instruction" in instruction.read_text(encoding="utf-8")
            and "cord-plg:begin" in instruction.read_text(encoding="utf-8"),
            instruction.read_text(encoding="utf-8"),
        )
        self.check(
            "install preserves user hook and adds managed hooks",
            "/usr/bin/true" in commands
            and any(str(prefix / "bin/cord-plg") in str(command) for command in commands),
            commands,
        )
        self.check(
            "install leaves shared Skill undiscovered",
            path_absent(skill.parent) and path_absent(prefix / "share/skills/cord-plg"),
            tree_snapshot(skill.parent),
        )
        rc, out, err = self.doctor("loading-and-uninstall", prefix, env)
        obj = parse_exact_json(out)
        points = obj.get("loading_points", []) if isinstance(obj, dict) else []
        self.check(
            "doctor reports real host loading points without making them readiness authority",
            rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass"
            and any(point.get("name") == "claude-code" and point.get("status") == "pass"
                    for point in points),
            obj or (out + err).decode("utf-8", "replace"),
        )

        old_sibling = root / "prefix.old.foreign"
        staging_sibling = root / "prefix.staging.foreign"
        old_sibling.mkdir()
        staging_sibling.mkdir()
        (old_sibling / "secret").write_text("keep old sibling\n", encoding="utf-8")
        (staging_sibling / "secret").write_text("keep staging sibling\n", encoding="utf-8")
        siblings_before = {
            "old": tree_snapshot(old_sibling),
            "staging": tree_snapshot(staging_sibling),
        }
        rc, out, err = self.uninstall("loading-and-uninstall", prefix, env)
        obj = parse_exact_json(out)
        self.check(
            "owned uninstall succeeds",
            rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass",
            obj or (out + err).decode("utf-8", "replace"),
        )
        published_shim = home / ".local/bin/cord-plg"
        self.check("owned uninstall removes exact prefix", path_absent(prefix), path_presence(prefix))
        self.check("owned uninstall removes exact shim", path_absent(published_shim), path_presence(published_shim))
        self.check("owned uninstall leaves no shared Skill", path_absent(skill.parent), path_presence(skill.parent))
        self.check(
            "owned uninstall preserves prefix siblings",
            siblings_before == {
                "old": tree_snapshot(old_sibling),
                "staging": tree_snapshot(staging_sibling),
            },
            {"before": siblings_before, "after": {
                "old": tree_snapshot(old_sibling), "staging": tree_snapshot(staging_sibling),
            }},
        )
        hook_after = json.loads(hooks_path.read_text(encoding="utf-8"))
        after_commands = [
            hook.get("command")
            for entries in hook_after.get("hooks", {}).values()
            for entry in entries
            for hook in entry.get("hooks", [])
        ]
        self.check(
            "uninstall removes only managed loading points",
            "keep-user-instruction" in instruction.read_text(encoding="utf-8")
            and "cord-plg:begin" not in instruction.read_text(encoding="utf-8")
            and "/usr/bin/true" in after_commands
            and not any("cord-plg" in str(command) for command in after_commands),
            {"instruction": instruction.read_text(encoding="utf-8"),
             "commands": after_commands},
        )

    def finish(self):
        result = aggregate_result(self.checks)
        summary = {
            "schema": "cord-plg-standalone-install-safety/v1",
            "result": result,
            "live": False,
            "environment": "isolated_real_pack_install",
            "live_reason": "no real host or global installation was exercised",
            "evidence_dir": str(self.root),
            "native": {
                "path": str(self.base.native),
                "sha256": "sha256:" + digest(self.base.native),
            },
            "contract_map": CONTRACT_MAP,
            "calls": self.base.calls,
            "checks": self.checks,
            "counts": {
                state: sum(1 for row in self.checks if row["result"] == state)
                for state in ("pass", "failed", "inconclusive")
            },
        }
        summary["count_summary_fingerprint"] = snapshot_seal({
            "calls": str(len(self.base.calls)),
            "checks": str(len(self.checks)),
            "native": summary["native"]["sha256"],
        })
        path = self.root / "summary.json"
        path.write_text(
            json.dumps(summary, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        print(json.dumps({
            "result": result,
            "evidence_dir": str(self.root),
            "summary": str(path),
            **summary["counts"],
        }, sort_keys=True))
        return 0 if result == "pass" else 1

    def run(self):
        if not self.base.make_pack():
            return self.finish()
        self.doctor_tamper_cases()
        self.doctor_structural_failures()
        self.prefix_ownership()
        self.transactional_failures()
        self.cli_identity_and_arguments()
        self.installer_protocol_failures()
        self.owner_failure_diagnostics()
        self.post_publish_failures()
        self.trusted_command_selection()
        self.publish_ownership()
        self.loading_points_and_exact_uninstall()
        return self.finish()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native", required=True, type=Path)
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    required = (
        args.native,
        args.native.with_name("cord-plg-native.sha256"),
        args.native.with_name("cord-plg-bootstrap"),
        args.native.with_name("cord-plg-bootstrap.sha256"),
    )
    missing = [str(path) for path in required if not path.is_file()]
    if missing or not os.access(args.native, os.X_OK):
        parser.error("--native must name an executable native pair; missing: " + ", ".join(missing))
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    try:
        return SafetyHarness(args).run()
    except Exception as exc:
        print(json.dumps({
            "result": "failed",
            "reason": "unexpected harness error: %s: %s" % (type(exc).__name__, exc),
        }, sort_keys=True))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
