"""Private measurement copies, never an importer or production state migration.

All input files (including capsules and session events) are inventoried before
and after copying and compared to the copy BEFORE rewriting any paths. Reject
links/special files rather than following them during chmod, copy or execution.
This detects observed changes; it is not a lock or protection against a hostile
concurrent writer. Use a quiescent source or an externally frozen snapshot.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess


def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def inventory(root):
    root = Path(root)
    entries = {}
    def visit(p):
        s = p.lstat()
        rel = str(p.relative_to(root))
        if stat.S_ISLNK(s.st_mode) or not (stat.S_ISREG(s.st_mode) or stat.S_ISDIR(s.st_mode)):
            raise ValueError('unsafe snapshot entry: ' + rel)
        item = {'mode': stat.S_IMODE(s.st_mode), 'kind': 'dir' if p.is_dir() else 'file'}
        if item['kind'] == 'file':
            item.update(size=s.st_size, sha256=digest(p))
        entries[rel] = item
        if item['kind'] == 'dir':
            for child in sorted(p.iterdir()):
                visit(child)
    visit(root)
    return entries


def separate(src, dst):
    src, dst = src.resolve(), dst.resolve()
    if src == dst or src in dst.parents or dst in src.parents:
        raise ValueError('source and destination must be disjoint')


def clone(src, dst):
    """Copy without mutation, check all entries including modes and directories."""
    separate(src, dst)
    before = inventory(src)
    if dst.exists() or dst.is_symlink():
        raise ValueError('copy destination exists')
    dst.parent.mkdir(parents=True, exist_ok=True)
    # Bulk APFS clone avoids one process per file on large prefixes. Never
    # fall back over a partially copied tree; retain it for diagnosis instead.
    if os.uname().sysname == 'Darwin':
        result = subprocess.run(['cp', '-c', '-R', '-p', str(src), str(dst)], capture_output=True)
        if result.returncode != 0:
            raise ValueError('APFS copy failed; partial copy retained')
    else:
        shutil.copytree(src, dst, symlinks=True)
    copied, after = inventory(dst), inventory(src)
    if before != after or before != copied:
        raise ValueError('snapshot changed or copied content does not match')
    return before


def modes(root, writable):
    entries = inventory(root)  # validate the whole tree before changing anything
    for rel, item in entries.items():
        p = root / rel
        mode = item['mode']
        p.chmod((mode | (0o700 if item['kind'] == 'dir' else 0o200)) if writable else mode & ~0o222)


def relocate(copy, old):
    """Only non-content-addressed references are relocated, with an audit trail.

Capsules are NEVER edited. External locators inside capsules therefore remain
external; calls that refuse them remain failures, not successful save samples.
"""
    inventory(copy)
    rewrites = []
    for sub in ('workspace-checkpoints/selections', 'workspace-checkpoints/active.json', 'ledger', 'sessions', 'hook-state'):
        base = copy / sub
        if not base.exists():
            continue
        for p in ([base] if base.is_file() else sorted(base.rglob('*'))):
            if p.is_file() and p.suffix in ('.json', '.jsonl'):
                raw = p.read_text()
                # JSON string contents only; never corrupt arbitrary substrings.
                def change(v):
                    if isinstance(v, str) and (v == str(old) or v.startswith(str(old) + '/')):
                        return str(copy) + v[len(str(old)):]
                    if isinstance(v, list):
                        return [change(x) for x in v]
                    if isinstance(v, dict):
                        return {k: change(x) for k, x in v.items()}
                    return v
                if p.suffix == '.jsonl':
                    value = '\n'.join(json.dumps(change(json.loads(line)), ensure_ascii=False) for line in raw.splitlines() if line.strip()) + '\n'
                else:
                    value = json.dumps(change(json.loads(raw)), ensure_ascii=False)
                # No rewrite unless the decoded value actually changed.
                parsed = [json.loads(x) for x in raw.splitlines() if x.strip()] if p.suffix == '.jsonl' else json.loads(raw)
                if change(parsed) != parsed:
                    before = digest(p)
                    p.write_text(value)
                    rewrites.append({'path': str(p.relative_to(copy)), 'before': before, 'after': digest(p)})
    return rewrites


def install_pair(copy, native):
    inventory(copy)
    for name, key in [('cord-plg-native', 'native_hotpath_sha256'), ('cord-plg-bootstrap', 'native_bootstrap_sha256')]:
        binary, sidecar = native / name, native / (name + '.sha256')
        for p in (binary, sidecar):
            if p.is_symlink() or not p.is_file():
                raise ValueError('invalid native pair')
        sha = digest(binary)
        if sidecar.read_text().strip() != sha:
            raise ValueError('native sidecar mismatch')
        shutil.copy2(binary, copy / 'bin' / name)
        shutil.copy2(sidecar, copy / 'bin' / sidecar.name)
        if digest(copy / 'bin' / name) != sha or (copy / 'bin' / sidecar.name).read_text().strip() != sha:
            raise ValueError('native pair changed during copy')
        manifest = copy / 'manifest.json'
        m = json.loads(manifest.read_text())
        m[key] = sha
        manifest.write_text(json.dumps(m))


def install_entry(copy, entry):
    """Stage the caller-selected entry package before its native pair.

    Only bin (including bin/policies) is replaced on the isolated copy. Source
    state is never imported from the entry. The inventory is evidence, not a
    claim that a caller's chosen binary was built from this entry revision.
    """
    separate(entry, copy)
    selected = {}
    if not (entry / 'bin/policies').is_dir():
        raise ValueError('entry package needs bin/policies')
    for name in ('bin',):
        source = entry / name
        if not source.is_dir() or source.is_symlink():
            raise ValueError('entry package needs bin')
        selected[name] = inventory(source)
    for name, frozen in selected.items():
        target = copy / name
        if target.exists():
            inventory(target)  # reject links/special objects before replacement
            shutil.rmtree(target)
        shutil.copytree(entry / name, target)
        if inventory(target) != frozen or inventory(entry / name) != frozen:
            raise ValueError('entry package changed during copy')
    return selected
