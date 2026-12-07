# basis provider: dataset — a directory holding cord-basis.json (kind
# cord-dataset-manifest). version = the manifest, line = its schema version,
# dirty = whether the listed files still match their recorded digests.
# Manifests already list their files, so touched() is None (expiry falls back
# to the manifest version). Versions carry no order: only unchanged counts as
# "moved forward".
import hashlib, json

NAME = "dataset"
PRIORITY = 10
MANIFEST = "cord-basis.json"


def _mpath(workspace):
    return os.path.join(workspace, MANIFEST)


def detect(workspace):
    p = _mpath(workspace)
    return os.path.isfile(p) and not os.path.islink(p)


def _canonical(m):
    return json.dumps({"dataset_id": m["dataset_id"], "version": m["version"], "schema_version": m["schema_version"],
                       "files": sorted(({"path": f["path"], "sha256": f.get("sha256")} for f in m.get("files", [])), key=lambda x: x["path"])},
                      sort_keys=True, separators=(",", ":")).encode()


def facts(workspace):
    top = os.path.realpath(workspace); strict_dir(top)
    mpath = _mpath(top); strict_file(mpath)
    raw = open(mpath, "rb").read()
    try: m = json.loads(raw.decode("utf-8"), object_pairs_hook=no_dup)
    except (UnicodeDecodeError, json.JSONDecodeError): fail("basis_manifest_invalid")
    if not isinstance(m, dict) or m.get("kind") != "cord-dataset-manifest": fail("basis_manifest_invalid")
    for k in ("dataset_id", "version", "schema_version"):
        if not isinstance(m.get(k), str) or not m[k].strip(): fail("basis_manifest_invalid")
    files = m.get("files")
    if not isinstance(files, list): fail("basis_manifest_invalid")
    actual = []
    for f in files:
        if not isinstance(f, dict) or not isinstance(f.get("path"), str) or f["path"].startswith("/") or ".." in f["path"].split("/"): fail("basis_manifest_invalid")
        path = os.path.join(top, f["path"])
        if os.path.isfile(path) and not os.path.islink(path):
            st = os.lstat(path); actual.append({"path": f["path"], "sha256": sha_file(path), "size": st.st_size})
        else: actual.append({"path": f["path"], "sha256": None, "size": None})
    actual.sort(key=lambda x: x["path"])
    head = hashlib.sha256(_canonical(m)).hexdigest()[:40]
    body = json.dumps({"head": head, "actual": actual}, sort_keys=True, separators=(",", ":")).encode()
    return {"repository_common_dir": top, "repository_fingerprint": sha(("dataset\0" + m["dataset_id"]).encode()),
            "workspace": top, "worktree_git_dir": mpath, "branch_ref": "refs/basis/schema/" + m["schema_version"],
            "head": head, "dirty_fingerprint": sha(body)}


def touched(workspace, parent_head):
    return None


def is_ancestor(workspace, ancestor, descendant):
    return ancestor == descendant


def fresh(workspace):
    try:
        m = json.load(open(_mpath(workspace), encoding="utf-8"))
        head = hashlib.sha256(_canonical(m)).hexdigest()[:40]
        dirty = sum(1 for f in m.get("files", []) if not os.path.isfile(os.path.join(workspace, f.get("path", ""))) or
                    (f.get("sha256") and "sha256:" + hashlib.sha256(open(os.path.join(workspace, f["path"]), "rb").read()).hexdigest() != f["sha256"]))
        return {"branch": "schema/" + m["schema_version"] + " · " + m["dataset_id"] + "@" + m["version"], "head": head,
                "head_short": head[:7], "dirty": dirty, "upstream": None}
    except Exception:
        return {"branch": None, "head": None, "head_short": None, "dirty": None, "upstream": None}


def basis_id(workspace):
    try:
        m = json.load(open(_mpath(workspace), encoding="utf-8"))
        return "dataset:%s@%s" % (m.get("dataset_id"), m.get("version"))
    except Exception:
        return "dataset:unreadable"
