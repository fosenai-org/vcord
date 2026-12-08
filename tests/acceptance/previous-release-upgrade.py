"""Upgrade a disposable installation from a checksummed official macOS release."""
import argparse
import difflib
import hashlib
import importlib.util
import json
import platform
import re
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path
from types import SimpleNamespace

spec = importlib.util.spec_from_file_location("workflow", Path(__file__).with_name("workflow-required-verifications.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


def verified_previous(directory, tag):
    names = {"install.sh", f"vcord-{tag}-macos.zip"}
    for arch in ("arm64", "x86_64"):
        archive = f"vcord-{tag}-macos-{arch}.tar.gz"
        names.update((archive, archive + ".sha256"))
    found = set()
    for line in (directory / "SHA256SUMS").read_text().splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  (.+)", line)
        if not match or match[2] not in names or match[2] in found:
            raise ValueError("invalid previous release checksum list")
        path = directory / match[2]
        if path.is_symlink() or hashlib.sha256(path.read_bytes()).hexdigest() != match[1]:
            raise ValueError("previous release digest mismatch: " + match[2])
        found.add(match[2])
    if found != names:
        raise ValueError("previous release checksum list is incomplete")


def run(args, previous):
    a = base.Acceptance(SimpleNamespace(pack=args.candidate, out=args.out))
    host_inputs = {
        ".claude.json": '{"mcpServers":{"user-server":{"command":"user-program"}}}\n',
        ".codex/config.toml": '[mcp_servers.user_server]\ncommand = "user-program"\n',
        ".codex/AGENTS.md": "User instructions for this workspace.\n",
        ".claude/CLAUDE.md": "User instructions for this workspace.\n",
        ".claude/settings.json": '{"env":{"USER_SETTING":"preserve"}}\n',
    }
    for rel, text in host_inputs.items():
        path = a.home / rel
        path.parent.mkdir(exist_ok=True)
        path.write_text(text)

    def install(directory, tag, *opts):
        result = a.run(["sh", directory / "install.sh", tag, "--prefix", a.prefix, *opts], timeout=180)
        a.check("install_" + tag + "_" + (opts[-1] if opts else "inherit"), result.returncode == 0)

    def doctor(lang):
        result = a.run([a.home / ".local/bin/vcord", "doctor"])
        expected = "仍处于就绪状态" if lang == "zh" else "is still ready"
        a.check("saved_language_" + lang, result.returncode == 0 and expected in result.stdout
                and json.loads((a.prefix / "ui.json").read_text())["lang"] == lang)

    def checkpoints():
        root = a.prefix / "workspace-checkpoints"
        return {str(p.relative_to(root)): base.sha(p) for p in root.rglob("*") if p.is_file()}

    def host_files():
        # Each installed native has its own host bindings. Compare every host
        # file after substituting only the exact bindings issued for that install.
        managed = json.loads((a.prefix / "loading-points.json").read_text())
        tokens = {entry["host_binding"].encode(): ("<binding-" + entry["name"] + ">").encode()
                  for entry in managed["points"]}
        tokens[b"install_id=" + managed["install_id"].encode()] = b"install_id=<managed>"
        def canonical(path):
            data = path.read_bytes()
            for token, marker in tokens.items():
                data = data.replace(token, marker)
            # The installer separates its own marked block from the user text
            # with blank lines. All other whitespace remains in the comparison.
            return re.sub(rb"\n+((?:<!-- cord-plg:begin|# cord-plg:mcp:begin) install_id=<managed>)",
                          rb"\n\1", data)
        return {str(p.relative_to(a.home)): canonical(p)
                for loc in (".claude", ".codex", ".claude.json")
                for p in ([a.home / loc] if (a.home / loc).is_file() else (a.home / loc).rglob("*"))
                if p.is_file()}

    install(previous, args.previous_tag, "--lang", "zh")
    doctor("zh")
    a.git("init", "-q")
    a.git("-c", "user.name=Acceptance", "-c", "user.email=test@example.invalid",
          "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "initial")
    tasks = {}
    for number in range(2):
        start, error, _ = a.mcp("memory_start", new_task=True)
        a.check(f"create_task_{number}", not error and start.get("work_id") not in tasks and bool(start.get("work_id")))
        task = start["work_id"]
        for step in range(2):
            saved = a.save(task, stage=f"Task {number}, step {step}")
        tasks[task] = saved["capsule_sha256"]
    host_before = host_files()
    a.check("user_settings_present_before_upgrade", all(
        needle in host_before[name] for name, needle in [
            (".claude.json", b"user-program"), (".codex/config.toml", b"user-program"),
            (".claude/settings.json", b"USER_SETTING"), (".claude/CLAUDE.md", b"User instructions"),
            (".codex/AGENTS.md", b"User instructions")]))
    archive_name = f"vcord-{args.tag}-macos-{platform.machine()}"
    with tarfile.open(args.candidate / (archive_name + ".tar.gz")) as tar:
        manifest = json.load(tar.extractfile(archive_name + "/release.json"))
    a.check("candidate_manifest", manifest["tag"] == args.tag and manifest["platform"] == "macos-" + platform.machine()
            and manifest["source_revision"] == args.commit and manifest["source_dirty"] is False)
    programs = ("bin/cord-plg", "bin/cord-plg-native", "bin/cord-plg-bootstrap")
    expected = {p: manifest["files"][p] for p in programs}
    a.check("old_installation_is_distinct", any(base.sha(a.prefix/p) != value for p, value in expected.items()))
    for lang, opts in (("zh", []), ("en", ["--lang", "en"])):
        old = checkpoints()
        install(args.candidate, args.tag, *opts)
        a.check("checkpoint_files_" + lang, bool(old) and old == checkpoints())
        a.check("candidate_installed_" + lang, all(base.sha(a.prefix/p) == h for p, h in expected.items()))
        doctor(lang)
        after = host_files()
        changed = sorted(p for p in after.keys() | host_before.keys() if after.get(p) != host_before.get(p))
        if changed:
            for p in changed:
                for line in difflib.unified_diff(host_before.get(p, b"").decode().splitlines(),
                                                 after.get(p, b"").decode().splitlines(), p, p):
                    print(line)
        a.check("host_files_" + lang, not changed, changed)
        for task, digest in tasks.items():
            value, error, _ = a.mcp("memory_start", work_id=task)
            a.check("readback_" + lang + "_" + task, not error and value.get("work_id") == task
                    and value.get("continuation", {}).get("capsule_sha256") == digest)
    print(f"summary pass={len(a.checks)} failed=0")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous-dir", type=Path, help="already downloaded official release directory")
    parser.add_argument("--previous-tag", default="v0.1.0")
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", args.previous_tag) or args.tag == args.previous_tag:
        parser.error("supply two distinct release versions")
    args.candidate = args.candidate.resolve()
    with tempfile.TemporaryDirectory() as tmp:
        previous = (args.previous_dir or Path(tmp)).resolve()
        try:
            if not args.previous_dir:
                subprocess.run(["gh", "release", "download", args.previous_tag, "--repo", "fosenai-org/vcord",
                                "--dir", previous], check=True, timeout=600)
            verified_previous(previous, args.previous_tag)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            print(f"previous release unavailable: {exc}", file=sys.stderr)
            print("summary pass=0 failed=0 blocked=1")
            return 2
        try:
            run(args, previous)
        except Exception as exc:
            print(f"{type(exc).__name__}: {exc}", file=sys.stderr)
            rows = args.out / "checks.json"
            passed = sum(r["result"] == "pass" for r in json.loads(rows.read_text())) if rows.exists() else 0
            print(f"summary pass={passed} failed=1")
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
