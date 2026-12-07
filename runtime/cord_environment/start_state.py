"""Workshop-only, recoverable code trees; never write the source Git index."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time


def _run(args, data=None, env=None):
    clean = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    clean.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                 GIT_OPTIONAL_LOCKS="0")
    clean.update(env or {})
    p = subprocess.run(["git", *map(str, args)], input=data, capture_output=True, env=clean)
    if p.returncode:
        raise ValueError(p.stderr.decode(errors="replace").strip() or "Git operation failed")
    return p.stdout


def _git(store, *args, data=None, env=None):
    return _run(["--git-dir", Path(store) / "objects.git", *args], data, env)


def _sha(data):
    return hashlib.sha256(data).hexdigest()


def _tree(identity):
    if not re.fullmatch(r"tree:[0-9a-f]{40}", identity):
        raise ValueError("invalid start_state")
    return identity[5:]


def _plain(path, with_stat=False):
    if path.is_symlink() or not path.is_file():
        raise ValueError("unsafe Git metadata path: " + str(path))
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as f:
        raw = f.read()
        return (raw, os.fstat(f.fileno())) if with_stat else raw


def _source(app):
    # Agent-owned config must never launch filters/fsmonitor on the host.
    git = app / ".git"
    if not os.path.lexists(git):
        return None
    if git.is_symlink() or not git.is_dir() or os.path.lexists(git / "commondir"):
        raise ValueError("only a standalone source .git directory is supported")
    objects = git / "objects"
    if objects.is_symlink() or not objects.is_dir():
        raise ValueError("unsafe Git object directory")
    for base, dirs, files in os.walk(git, followlinks=False):
        for name in dirs + files:
            try:
                mode = (Path(base) / name).lstat().st_mode
            except FileNotFoundError:
                # Git removes transient writer locks after releasing them.
                # They are not snapshot inputs; do not fail because a lock
                # vanished after directory enumeration. All other missing
                # metadata and existing unsafe paths remain failures.
                if name in files and name.endswith(".lock"):
                    continue
                raise
            if not (stat.S_ISDIR(mode) or stat.S_ISREG(mode)):
                raise ValueError("symlink or special file in Git metadata")
    alternates = objects / "info/alternates"
    if alternates.exists() and _plain(alternates).strip():
        raise ValueError("external Git alternates are unsupported")
    head = _plain(git / "HEAD").decode().strip()
    if head.startswith("ref: "):
        ref = head[5:]
        if not ref.startswith("refs/") or any(p in ("", ".", "..") for p in ref.split("/")):
            raise ValueError("unsafe HEAD reference")
        path = git / ref
        head = _plain(path).decode().strip() if path.exists() else None
        packed = git / "packed-refs"
        if head is None and os.path.lexists(packed):
            head = next((line.split()[0] for line in _plain(packed).decode().splitlines()
                         if len(line.split()) == 2 and line.split()[1] == ref), None)
    if head is not None and not re.fullmatch("[0-9a-f]{40}", head):
        raise ValueError("invalid source HEAD")
    index, index_stat = (_plain(git / "index", with_stat=True)
                         if os.path.lexists(git / "index") else (None, None))
    with tempfile.TemporaryDirectory(prefix="a4c-metadata-") as tmp:
        shadow = Path(tmp)
        _run(["init", "--bare", "--object-format=sha1", "--template=", shadow])
        if index is not None:
            (shadow / "index").write_bytes(index)
            # Git's racy-clean check depends on index mtime as well as bytes.
            # A fresh copy timestamp can hide a same-size edit or make two
            # identical source observations disagree across a clock boundary.
            os.utime(shadow / "index", ns=(index_stat.st_atime_ns, index_stat.st_mtime_ns))
        if head is not None:
            (shadow / "HEAD").write_text(head + "\n")
        args, env = ["--git-dir", shadow, "--work-tree", app], {"GIT_OBJECT_DIRECTORY": str(objects)}
        rows = _run([*args, "ls-files", "--stage", "-z"], env=env).split(b"\0")
        if any(row.startswith(b"160000 ") for row in rows):
            raise ValueError("submodules are unsupported")
        status = _run([*args, "status", "--porcelain=v1", "-z", "--ignore-submodules=all"], env=env)
    return {"head": head, "index_sha256": _sha(index) if index is not None else None,
            "status": os.fsdecode(status), "status_scope": "isolated_git_configuration"}


def capture(app: Path, store: Path, config=None) -> dict:
    began = time.monotonic()
    app, store = Path(app), Path(store)
    if app.is_symlink() or not app.is_dir():
        raise ValueError("source must be a directory, not a symlink")
    app, store = app.resolve(), store.resolve()
    if store == app or app in store.parents:
        raise ValueError("snapshot store must be outside source")
    source = _source(app)
    store.mkdir(parents=True, exist_ok=True)
    if not (store / "objects.git").exists():
        _run(["init", "--bare", "--object-format=sha1", "--template=", store / "objects.git"])
    files = []
    for base, dirs, names in os.walk(app, followlinks=False):
        dirs[:] = sorted(d for d in dirs if d != ".git")
        links = [d for d in dirs if (Path(base) / d).is_symlink()]
        dirs[:] = [d for d in dirs if d not in links]
        for name in sorted(names + links):
            if name == ".git":
                continue
            path = Path(base) / name
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                raw, kind = os.fsencode(os.readlink(path)), "120000"
            elif stat.S_ISREG(mode):
                fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
                with os.fdopen(fd, "rb") as f:
                    raw = f.read()
                kind = "100755" if mode & 0o111 else "100644"
            else:
                raise ValueError("special files are unsupported: " + str(path))
            blob = _git(store, "hash-object", "-w", "--no-filters", "--stdin", data=raw).decode().strip()
            files.append({"path": path.relative_to(app).as_posix(), "mode": kind,
                          "blob": blob, "bytes": len(raw)})
    files.sort(key=lambda x: x["path"])
    with tempfile.TemporaryDirectory(prefix="a4c-index-") as tmp:
        env = {"GIT_INDEX_FILE": str(Path(tmp) / "index")}
        _git(store, "read-tree", "--empty", env=env)
        entries = b"".join(os.fsencode(f'{f["mode"]} {f["blob"]}\t{f["path"]}\0') for f in files)
        _git(store, "update-index", "-z", "--index-info", data=entries, env=env)
        tree = _git(store, "write-tree", env=env).decode().strip()
    if _source(app) != source:
        raise ValueError("source Git state changed during capture")
    payload = {"version": 1, "start_state": "tree:" + tree, "files": files,
               "config": config, "source_git": source}
    raw = (json.dumps(payload, sort_keys=True, separators=(",", ":")) + "\n").encode()
    digest = _sha(raw)
    directory = store / "manifests"
    directory.mkdir(exist_ok=True)
    manifest = directory / (digest + ".json")
    if manifest.exists() and manifest.read_bytes() != raw:
        raise ValueError("existing manifest is corrupt")
    if not manifest.exists():
        with manifest.open("xb") as f:
            f.write(raw)
    return {"start_state": payload["start_state"], "manifest": str(manifest),
            "manifest_sha256": "sha256:" + digest, "bytes": sum(f["bytes"] for f in files),
            "wall_s": time.monotonic() - began}


def _object(store, kind, oid):
    if not re.fullmatch(r"[0-9a-f]{40}", oid):
        raise ValueError("invalid object identity")
    raw = _git(store, "cat-file", kind, oid)
    header = f"{kind} {len(raw)}\0".encode()
    if hashlib.sha1(header + raw).hexdigest() != oid:
        raise ValueError("object content does not match identity")
    return raw


def _validated(manifest, expected_config=None):
    manifest = Path(manifest)
    raw = manifest.read_bytes()
    if manifest.name != _sha(raw) + ".json":
        raise ValueError("manifest digest mismatch")
    data = json.loads(raw)
    if data.get("version") != 1 or (expected_config is not None and
            json.dumps(data["config"], sort_keys=True) != json.dumps(expected_config, sort_keys=True)):
        raise ValueError("manifest version or configuration mismatch")
    store, tree = manifest.parent.parent, _tree(data["start_state"])
    _object(store, "tree", tree)
    entries = _git(store, "ls-tree", "-r", "-t", "-z", tree).split(b"\0")
    actual, material = {}, {}
    for entry in filter(None, entries):
        meta, path = entry.split(b"\t", 1)
        mode, kind, oid = meta.decode().split()
        body = _object(store, kind, oid)
        if kind == "tree":
            continue
        name = os.fsdecode(path)
        if mode not in ("100644", "100755", "120000") or kind != "blob":
            raise ValueError("unsupported tree entry")
        parts = name.split("/")
        if any(p in ("", ".", "..", ".git") for p in parts) or name in actual:
            raise ValueError("unsafe or duplicate snapshot path")
        actual[name] = {"path": name, "mode": mode, "blob": oid, "bytes": len(body)}
        material[name] = body
    if sorted(actual.values(), key=lambda f: f["path"]) != data["files"]:
        raise ValueError("tree and manifest disagree")
    for name in actual:
        if any(str(p) in actual for p in Path(name).parents if str(p) != "."):
            raise ValueError("snapshot has conflicting file and directory paths")
    return data, material


def validate(manifest: Path, expected_config=None) -> dict:
    return _validated(manifest, expected_config)[0]


def restore(manifest: Path, destination: Path, expected_config=None) -> dict:
    began = time.monotonic()
    manifest, destination = Path(manifest), Path(destination)
    data, material = _validated(manifest, expected_config)
    actual = {f["path"]: f for f in data["files"]}
    if any(str(p) != str(p.resolve()) for p in [destination.absolute(), *destination.absolute().parents]):
        raise ValueError("destination has a symlink or noncanonical path")
    if destination.exists() and (not destination.is_dir() or any(destination.iterdir())):
        raise ValueError("restore requires a new or empty directory")
    destination.mkdir(parents=True, exist_ok=True)
    for name, item in actual.items():
        path = destination / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if item["mode"] == "120000":
            os.symlink(os.fsdecode(material[name]), path)
        else:
            with path.open("xb") as f:
                f.write(material[name])
            path.chmod(0o755 if item["mode"] == "100755" else 0o644)
    return {"start_state": data["start_state"], "manifest": str(manifest),
            "manifest_sha256": "sha256:" + manifest.stem, "files": len(actual),
            "bytes": sum(f["bytes"] for f in actual.values()), "wall_s": time.monotonic() - began}


def diff(store: Path, start_tree: str, end_tree: str) -> str:
    return os.fsdecode(_git(store, "diff", "--no-ext-diff", "--no-textconv", "--binary",
                            _tree(start_tree), _tree(end_tree), "--"))
