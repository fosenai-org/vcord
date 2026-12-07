#!/usr/bin/env python3
"""The public source selection: listed files, admitted checks and their closure.

`docs/public-source-files.txt` lists every file a public checkout carries.
`tests/acceptance/public/checks.txt` lists the checks the public runner runs.
A listed file may only depend on listed files; the closure is read from code
(comments and bare strings excluded) and is a fast guard, not proof: the
public runner in a copy holding only the listed files is.
"""
import argparse
import ast
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
LIST = "docs/public-source-files.txt"
CHECKS = "tests/acceptance/public/checks.txt"
ENTRY = {"pack": "tests/acceptance/{}.py", "shell": "tests/acceptance/{}.sh", "python": "{}", "installed": "tests/eval/{}.py"}
MODULE_DIRS = ("bin/lib", "runtime", "runtime/cord_environment", "tests/acceptance",
               "tests/acceptance/lib", "tests/bench", "tests/eval", "tests/oracle", "tests/oracle/lib")
PATH = re.compile(r"(?<![\w.-])((?:bin|docs|examples|runtime|rust|scripts|tests)/[\w./-]*[\w-])")
MENTIONS = "tests/acceptance/public/mentions.txt"
# A file named without its directory, such as Path(__file__).with_name("x.py"), is a sibling.
SIBLING = re.compile(r"(?<![\w./-])([\w-][\w.-]*\.(?:py|sh|json))(?![\w.-])")
# Internal records, private CI, workflow and recorded run originals stay private.
PRIVATE = ("AGENTS.md", ".cord/", ".github/", "docs/plans/", "docs/retained-materials", "docs/runs/",
           "scripts/handoff-kit/", "tests/acceptance/fixtures/a20-delivery/",
           "tests/acceptance/fixtures/a20-protocol-delivery/",
           "tests/acceptance/fixtures/business-action-context-delivery/")


def anchors():
    spec = importlib.util.spec_from_file_location(
        "contract_anchors", Path(__file__).resolve().parents[1] / "contract-anchors.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def read_list(root=ROOT, rev=None):
    """The listed names, from the working tree or, given `rev`, as committed there."""
    if rev is None:
        names = (root / LIST).read_text().splitlines()
    else:
        names = subprocess.check_output(["git", "-C", str(root), "show", f"{rev}:{LIST}"]).decode().splitlines()
    if names != sorted(set(names)) or "" in names:
        raise ValueError(f"{LIST} must be sorted, unique and without blank lines")
    private = [name for name in names if name.startswith(PRIVATE)]
    if private:
        raise ValueError(f"{LIST} lists private material: {private}")
    return names


def read_checks(root=ROOT):
    entries = []
    for number, line in enumerate((root / CHECKS).read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        kind, _, name = line.partition(" ")
        if kind not in ENTRY or not re.fullmatch(r"[\w./-]+", name):
            raise ValueError(f"{CHECKS}:{number}: expected '<shell|python|installed|pack> <name>'")
        if kind == "pack" and not re.fullmatch(r"[\w-]+", name):
            raise ValueError(f"{CHECKS}:{number}: expected a pack suite basename")
        entries.append((kind, name, ENTRY[kind].format(name)))
    if len({path for _, _, path in entries}) != len(entries):
        raise ValueError(f"{CHECKS}: an entry is listed twice")
    return entries


def private_checks(root=ROOT):
    """Reconcile exact outside-snapshot anchors; this gives no execution credit."""
    listed = set(read_list(root))
    expected = {}
    found = anchors().scan(root)
    for problem in found["broken"]:
        contract, _, detail = problem.split(":", 2)
        if f"docs/contracts/{contract}" not in listed:
            continue
        missing = detail.strip()
        if not missing.startswith("no such test ") or missing[len("no such test "):] in listed:
            raise ValueError(problem)
    for identity, count in found["checked"].items():
        anchor, fingerprint = identity.rsplit(" @ ", 1)
        contract, target, *name = anchor.split(" :: ")
        if f"docs/contracts/{contract}" in listed and target not in listed:
            expected[contract, fingerprint, target, name[0] if name else "-"] = count
    observed = {}
    for line in (root / "tests/acceptance/public/private-checks.txt").read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        contract, fingerprint, target, name, count, reason = line.split("\t")
        key = contract, fingerprint, target, name
        if key in observed or not reason.strip() or reason.strip() == "PENDING":
            raise ValueError(f"duplicate or unfinished private registration: {key}")
        observed[key] = int(count)
    if observed != expected:
        raise ValueError(f"private registration differs: missing/changed {sorted(expected.items()-observed.items())}, "
                         f"unexpected {sorted(observed.items()-expected.items())}")
    return sum(observed.values())


def read_mentions(root=ROOT):
    """(file, named file) pairs where code names a file it does not need."""
    pairs = set()
    for number, line in enumerate((root / MENTIONS).read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        parts = line.split(" ", 2)
        if len(parts) < 3 or not parts[2].strip():
            raise ValueError(f"{MENTIONS}:{number}: expected '<file> <named file> <reason>'")
        pairs.add((parts[0], parts[1]))
    return pairs


def tracked(root=ROOT):
    return set(subprocess.check_output(["git", "-C", str(root), "ls-files", "-z"]).decode().split("\0")) - {""}


def import_time_modules(text):
    """Dotted module names imported when the file loads; function bodies run later.
    `from a import b` also names `a.b`, which counts only if it is a module file."""
    names, pending = set(), list(ast.parse(text).body)
    while pending:
        node = pending.pop()
        if isinstance(node, ast.Import):
            names.update(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module and not node.level:
            names.add(node.module)
            names.update(f"{node.module}.{alias.name}" for alias in node.names if alias.name != "*")
        elif not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
            pending.extend(ast.iter_child_nodes(node))
    return names


def module_files(directory, dotted, files):
    """Files loading `dotted` from `directory` reads: each package's __init__.py
    and the module itself, as far as they exist."""
    found, parts = [], dotted.split(".")
    for end in range(1, len(parts) + 1):
        base = f"{directory}/{'/'.join(parts[:end])}"
        hit = next((name for name in (f"{base}.py", f"{base}/__init__.py") if name in files), None)
        if hit is None:
            break
        found.append(hit)
    return found


def references(path, text, body, files, listed, mentions=frozenset()):
    """Repository files `path` needs: paths and sibling names in its code `body`,
    and for Python the modules it imports on load. A module beside the importer
    is taken as the one it loads; otherwise a fully listed provider on the module
    path is accepted. The search path itself is not modelled."""
    here = str(Path(path).parent)
    found = {name for name in PATH.findall(body) if name in files}
    found |= {f"{here}/{name}" for name in SIBLING.findall(body) if f"{here}/{name}" in files}
    if path.endswith(".py"):
        for module in import_time_modules(text):
            own = module_files(here, module, files)
            chains = [own] if own else [c for c in (module_files(d, module, files) for d in MODULE_DIRS) if c]
            if chains and not any(set(chain) <= listed for chain in chains):
                found.update(chains[0])
    return {name for name in found if name != path and (path, name) not in mentions}


def closure_gaps(root=ROOT):
    """Unlisted repository files that listed code depends on, with who needs them."""
    files, listed, lex = tracked(root), set(read_list(root)), anchors()
    mentions = read_mentions(root)
    gaps = {}
    for path in sorted(listed):
        try:
            text = (root / path).read_text(encoding="utf-8")
        except (UnicodeDecodeError, FileNotFoundError):
            continue
        if not (path.endswith((".py", ".sh")) or text.startswith("#!")):
            continue
        body = lex.python_code(text) if path.endswith(".py") else lex.shell_code(text)
        for name in references(path, text, body, files, listed, mentions) - listed:
            gaps.setdefault(name, []).append(path)
    return gaps


def copy(out, rev="HEAD", root=ROOT):
    """Write the files listed at `rev`, as they are at `rev`, into `out`, a
    directory that must not exist yet."""
    out.mkdir(parents=True)
    for name in read_list(root, rev):
        entry = subprocess.check_output(["git", "-C", str(root), "ls-tree", rev, "--", name]).decode().split()
        if not entry or entry[0] not in ("100644", "100755"):
            raise ValueError(f"{name}: not a regular file at {rev}")
        target = out / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(subprocess.check_output(["git", "-C", str(root), "cat-file", "blob", entry[2]]))
        target.chmod(0o755 if entry[0] == "100755" else 0o644)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("checks", help="print the admitted checks as '<kind> <name>' lines")
    sub.add_parser("private-checks", help="check the outside-snapshot register against public contracts")
    sub.add_parser("gaps", help="print unlisted files that listed code depends on")
    copying = sub.add_parser("copy", help="copy the listed files at a revision into a new directory")
    copying.add_argument("--out", type=Path, required=True)
    copying.add_argument("--rev", default="HEAD")
    args = parser.parse_args(argv)
    if args.command == "checks":
        print("\n".join(f"{kind} {name}" for kind, name, _ in read_checks()))
        return 0
    if args.command == "private-checks":
        print(f"{private_checks()} private anchor occurrences")
        return 0
    if args.command == "gaps":
        gaps = closure_gaps()
        print(json.dumps(gaps, indent=1, sort_keys=True))
        return 1 if gaps else 0
    copy(args.out, args.rev)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
