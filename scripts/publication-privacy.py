#!/usr/bin/env python3
"""A bounded publication check, not a general secret detector or history eraser.

Check tracked working-tree files or every byte of a newly assembled pack. No
directory, evidence, binary, or test-file exemptions exist. Only the explicit
anonymous account tokens below are permitted in absolute home-path examples.
The exact Linux CI account /home/runner/ is also non-personal; this does not
permit that name under macOS Users or any other account or host.
Generic relative paths, home-relative instructions and anonymous temporary
directories are not personal paths. Findings never print matched values.

Rust source path remapping follows the official rustc and Cargo contracts:
https://doc.rust-lang.org/rustc/remap-source-paths.html
https://doc.rust-lang.org/cargo/reference/environment-variables.html
Remapping does not sanitize arbitrary embedded strings or linker output. The
independent byte check is therefore required even for an externally built pack.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys


SYNTHETIC_ACCOUNTS = frozenset({
    "example", "example-user", "fixture", "fixture-user", "test", "tester", "user", "<user>",
})
HOME_PATH = re.compile(
    r"(?P<prefix>file://[^/\s\x00\"'`]*/(?:Users|home)/|"
    r"/" r"Users/|(?<![\w./$}-])/" r"home/|[A-Za-z]:[\\]+Users[\\]+)"
    # Spaces and angle brackets belong to the complete account segment. A
    # truncated allowed prefix must never admit a different account. There is
    # no length cap: long identifiers still require the same classification.
    r"(?P<account>[^/\\\r\n\x00\"'`]+)"
    r"(?=[/\\\r\n\x00\"'`]|$)", re.IGNORECASE)
MACOS_USER_TEMP_PATH = re.compile(
    r"/(?:private/)?var/" r"folders/(?P<bucket>[^/\\\s\x00\"'`]+)/"
    r"(?P<token>[^/\\\s\x00\"'`]+)/[TC](?=[/\\\s\x00\"'`]|$)")
SECRET_PATTERNS = {
    "private_key": re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----"),
    "github_token": re.compile(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b"),
    "api_token": re.compile(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}\b"),
    "aws_access_key": re.compile(r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
    "bearer_token": re.compile(r"\bBearer\s+[A-Za-z0-9._-]{24,}\b", re.IGNORECASE),
    "credential_assignment": re.compile(
        r"(?:ANTHROPIC_AUTH_TOKEN|ANTHROPIC_API_KEY|OPENAI_API_KEY|DEEPSEEK_API_KEY|"
        r"GITHUB_TOKEN|GH_TOKEN|api[_-]?key|access[_-]?token)\s*[\"']?\s*[:=]\s*[\"']?"
        r"(?P<value>[A-Za-z0-9_./+-]{20,})", re.IGNORECASE),
}


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def findings(data):
    """Scan text and binary string material; never return the matched bytes."""
    text = data.decode("utf-8", errors="replace")
    found = []
    for match in HOME_PATH.finditer(text):
        ci_account = match["prefix"] in ("/home/", "file:///home/", "file://localhost/home/") and match["account"] == "runner"
        if not ci_account and match["account"].lower() not in SYNTHETIC_ACCOUNTS:
            found.append(("personal_home_path", match))
    for match in MACOS_USER_TEMP_PATH.finditer(text):
        if (match["bucket"], match["token"]) != ("<bucket>", "<token>"):
            found.append(("personal_macos_temp_path", match))
    for category, pattern in SECRET_PATTERNS.items():
        found.extend((category, match) for match in pattern.finditer(text))
    return [{"category": category, "line": text.count("\n", 0, match.start()) + 1,
             "value_sha256": digest(match.group().encode())}
            for category, match in found]


def rustflags(source, environ=None):
    """Preserve caller flags and append broad-to-specific anonymous mappings."""
    env = os.environ if environ is None else environ
    encoded = env.get("CARGO_ENCODED_RUSTFLAGS")
    flags = (encoded.split("\x1f") if encoded else []) if encoded is not None else env.get("RUSTFLAGS", "").split()
    mappings = {}
    home = env.get("HOME")
    cargo = env.get("CARGO_HOME") or (str(Path(home) / ".cargo") if home else None)
    for raw, target in ((home, "/cord/home"), (cargo, "/cord/cargo"),
                        (str(source), "/cord/source")):
        if not raw:
            continue
        path = str(Path(raw).resolve())
        if path == "/" or any(c in path for c in ("\x00", "\x1f", "\n", "=")):
            raise ValueError("unsafe path mapping input")
        mappings[path] = target
    # rustc gives the last matching FROM precedence. Space-bearing paths remain
    # one argument through Cargo's documented ASCII Unit Separator encoding.
    flags += ["--remap-path-prefix=" + path + "=" + target
              for path, target in sorted(mappings.items(), key=lambda item: len(item[0]))]
    return "\x1f".join(flags)


def stable_read(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode):
            raise ValueError("not a regular file")
        data = stream.read()
        after = os.fstat(stream.fileno())
    current = path.lstat()
    keys = ("st_dev", "st_ino", "st_size", "st_mtime_ns", "st_ctime_ns")
    if any(getattr(before, k) != getattr(after, k) or getattr(before, k) != getattr(current, k)
           for k in keys):
        raise ValueError("file changed while reading")
    return data


def paths(root, tracked):
    if tracked:
        result = subprocess.run(["git", "-C", str(root), "ls-files", "-z"],
                                capture_output=True, check=True)
        return [Path(os.fsdecode(name)) for name in result.stdout.split(b"\0") if name]
    result = []
    for directory, dirs, files in os.walk(root, followlinks=False):
        parent = Path(directory)
        for name in sorted(dirs):
            path = parent / name
            if path.is_symlink():
                result.append(path.relative_to(root))
        dirs[:] = [name for name in dirs if not (parent / name).is_symlink()]
        result.extend((parent / name).relative_to(root) for name in sorted(files))
    return result


def scan(root, tracked=False):
    root = Path(root).resolve(strict=True)
    if not root.is_dir():
        raise ValueError("scan root must be a directory")
    results, errors = [], []
    names = paths(root, tracked)
    total_bytes = 0
    for relative in names:
        path = root / relative
        relative_bytes = os.fsencode(relative)
        safe_name = ("<redacted-filename-" + hashlib.sha256(relative_bytes).hexdigest()[:16] + ">"
                     if findings(relative_bytes) else str(relative))
        try:
            # Do not traverse symlinked parent directories or read outside the
            # selected tree. A link is scanned as data, then must stay inside.
            if path.parent.resolve() != path.parent:
                raise ValueError("symlinked parent is not admissible")
            if path.is_symlink():
                data = os.fsencode(os.readlink(path))
                if not path.resolve(strict=True).is_relative_to(root):
                    raise ValueError("symlink target leaves scan root")
            else:
                data = stable_read(path)
            total_bytes += len(data)
            hits = findings(data)
            # A private account may occur in a published filename itself.
            hits += [{**v, "location": "filename"} for v in findings(relative_bytes)]
            if hits:
                results.append({"path": safe_name, "sha256": digest(data), "findings": hits})
        except (OSError, ValueError) as exc:
            errors.append({"path": safe_name, "reason": type(exc).__name__ + ": " +
                           (str(exc) if isinstance(exc, ValueError) else "file unavailable")})
    return {"schema": "cord-publication-privacy/v1", "result": "failed" if results or errors else "pass",
            "scope": "tracked working-tree bytes" if tracked else "all selected tree bytes",
            "files_scanned": len(names), "bytes_scanned": total_bytes,
            "findings": results, "errors": errors,
            "limits": "Known personal home-path, macOS user temporary/cache path and credential formats only; not a general privacy or secret proof. Git history, remote metadata and compressed archive members need separate review."}


def inventory(root, expected):
    """Check an externally trusted inventory; a manifest is not provenance proof."""
    root, expected = Path(root).absolute(), Path(expected).absolute()
    if root.resolve() != root or not root.is_dir():
        raise ValueError("candidate must be a regular directory")
    if expected.parent.resolve() != expected.parent or expected.resolve().is_relative_to(root):
        raise ValueError("expected inventory must be external and unaliased")
    raw = stable_read(expected)
    value = json.loads(raw)
    if not isinstance(value, dict) or set(value) != {"schema", "files"}:
        raise ValueError("invalid inventory fields")
    files = value["files"]
    if value["schema"] != "cord-distribution-inventory/v1" or not isinstance(files, dict):
        raise ValueError("invalid inventory schema or files")
    if not {"LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"} <= set(files):
        raise ValueError("required license or notice missing")
    for name, sha in files.items():
        relative = Path(name)
        if (not relative.parts or relative.is_absolute() or ".." in relative.parts
                or relative.as_posix() != name or not isinstance(sha, str)
                or not re.fullmatch(r"sha256:[0-9a-f]{64}", sha)):
            raise ValueError("invalid inventory path or digest")
    if {str(name) for name in paths(root, False)} != set(files):
        raise ValueError("candidate membership differs")
    checked = scan(root)
    if checked["result"] != "pass":
        raise ValueError("candidate privacy check failed")
    total = 0
    for name, sha in files.items():
        path = root / name
        if path.parent.resolve() != path.parent or path.is_symlink():
            raise ValueError("candidate contains an alias")
        data = stable_read(path)
        if digest(data) != sha:
            raise ValueError("candidate digest differs")
        total += len(data)
    return {"schema": "cord-distribution-check/v1", "result": "pass", "files": len(files),
            "bytes": total, "expected_sha256": digest(raw),
            "scope": "exact candidate bytes only; external inventory trust and rights are not established"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    flags = commands.add_parser("rustflags")
    flags.add_argument("--source", type=Path, required=True)
    check = commands.add_parser("scan")
    check.add_argument("--root", type=Path, required=True)
    check.add_argument("--tracked", action="store_true")
    check.add_argument("--report", type=Path)
    listing = commands.add_parser("inventory")
    listing.add_argument("--root", type=Path, required=True)
    listing.add_argument("--expected", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "rustflags":
        print(rustflags(args.source))
        return
    if args.action == "inventory":
        try:
            result = inventory(args.root, args.expected)
        except (OSError, ValueError, TypeError):
            result = {"schema": "cord-distribution-check/v1", "result": "failed"}
        print(json.dumps(result, sort_keys=True))
        raise SystemExit(result["result"] != "pass")
    result = scan(args.root, args.tracked)
    text = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    if args.report:
        # The optional report is external evidence, never written into the
        # scanned tree and then mistaken for producer bytes in another scan.
        if args.report.resolve().is_relative_to(args.root.resolve()):
            raise ValueError("report must be outside the scanned tree")
        args.report.write_text(text)
        print(json.dumps({"result": result["result"], "scope": result["scope"],
                          "files_scanned": result["files_scanned"], "bytes_scanned": result["bytes_scanned"],
                          "finding_files": len(result["findings"]), "errors": len(result["errors"]),
                          "report_sha256": digest(text.encode())}))
    else:
        print(text, end="")
    raise SystemExit(result["result"] != "pass")


if __name__ == "__main__":
    main()
