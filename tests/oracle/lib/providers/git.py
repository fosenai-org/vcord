# basis provider: git — the default. A Git worktree is the basis; version =
# HEAD, line = the symbolic ref, dirty = tracked diff + untracked files.
import hashlib, json, re, stat, subprocess

NAME = "git"
PRIORITY = 100  # the default: asked last, claims whatever is left


def detect(workspace):
    return False  # git is what remains when no other provider claims the directory


def facts(workspace):
    # three answers from one rev-parse; the values are identical to asking one by one
    lines = git(workspace, "rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir", "--git-dir").decode().splitlines()
    if len(lines) != 3: fail("git_unavailable")
    top = os.path.realpath(lines[0].strip())
    strict_dir(top)
    common = os.path.realpath(lines[1].strip())
    git_dir = os.path.realpath(lines[2].strip())
    strict_dir(common); strict_dir(git_dir)
    # one call: the commit id, then the symbolic ref ("HEAD" when detached)
    hb = git(top, "rev-parse", "HEAD^{commit}", "--symbolic-full-name", "HEAD").decode().splitlines()
    if not hb or not re.match(r"^[0-9a-f]{40}$", hb[0].strip()): fail("git_unavailable")
    head = hb[0].strip()
    branch = hb[1].strip() if len(hb) > 1 and hb[1].strip() and hb[1].strip() != "HEAD" else None
    tracked = git(top, "diff", "HEAD", "--binary")
    raw = git(top, "ls-files", "-o", "--exclude-standard", "-z")
    # side channel for touched(): the paths this diff and listing already name,
    # so a save does not ask git the same questions twice
    _GIT_PATHS[top] = {"dirty": {l[len("diff --git a/"):].split(" b/")[0] for l in tracked.decode("utf-8", "replace").splitlines() if l.startswith("diff --git a/")},
                       "untracked": set()}
    untracked = []
    for item in raw.split(b"\0"):
        if not item: continue
        rel = item.decode("utf-8")
        _GIT_PATHS[top]["untracked"].add(rel)
        path = os.path.join(top, rel)
        st = strict_file(path)
        h = sha_file(path)
        untracked.append({"path": rel, "mode": format(stat.S_IMODE(st.st_mode), "o"), "size": st.st_size, "sha256": h})
    untracked.sort(key=lambda x: x["path"])
    roots = git(top, "rev-list", "--max-parents=0", "--all").decode().splitlines()
    repository_seed = (common + "\0" + "\0".join(sorted(roots))).encode()
    body = json.dumps({"head": head, "diff_sha256": hashlib.sha256(tracked).hexdigest(), "untracked": untracked}, sort_keys=True, separators=(",", ":")).encode()
    return {"repository_common_dir": common, "repository_fingerprint": sha(repository_seed),
            "workspace": top, "worktree_git_dir": git_dir, "branch_ref": branch,
            "head": head, "dirty_fingerprint": sha(body)}


def touched(workspace, parent_head):
    # Computed by the tool, never declared by the agent: files changed between the
    # parent checkpoint's head and now (committed) plus the current uncommitted and
    # untracked files. Each carries the working-tree content digest at save time
    # (None = absent). Expiry then asks "did *these* change?" before "did the repo change?".
    top = os.path.realpath(git(workspace, "rev-parse", "--show-toplevel").decode().strip())
    paths = set()
    if parent_head:
        # a vanished parent commit just yields no diff (git_optional → None)
        paths.update(p for p in (git_optional(top, "diff", "--name-only", parent_head, "HEAD") or "").splitlines() if p)
    if not parent_head and git_optional(top, "rev-parse", "--verify", "-q", "HEAD~1") is not None:
        # first save of a line: the work rests at least on what the last commit
        # changed (a clean tree would otherwise record nothing and fall back to
        # "any change → stale")
        paths.update(p for p in (git_optional(top, "diff", "--name-only", "HEAD~1", "HEAD") or "").splitlines() if p)
    known = _GIT_PATHS.get(top)
    if known is not None:
        paths.update(known["dirty"]); paths.update(known["untracked"])
    else:
        paths.update(p for p in (git_optional(top, "diff", "--name-only", "HEAD") or "").splitlines() if p)
        paths.update(p for p in (git_optional(top, "ls-files", "-o", "--exclude-standard") or "").splitlines() if p)
    out = []
    for rel in sorted(paths):
        path = os.path.join(top, rel)
        if os.path.isfile(path) and not os.path.islink(path): out.append({"path": rel, "sha256": "sha256:" + sha_file(path)})
        else: out.append({"path": rel, "sha256": None})
    return out


def is_ancestor(workspace, ancestor, descendant):
    # "Has the basis only moved forward?" — answered by content, not by ref names.
    # Forward = the saved commit is an ancestor of the current one, or (M2 ⓪b)
    # the current line contains the saved work: a squash-merged PR (any number
    # of commits), a rebase, a re-worded amend all keep it; a rewind, a rewrite
    # with different content or a diverged sibling do not. An unknown saved
    # commit is not forward.
    try:
        result = subprocess.run(["git", "-C", workspace, "merge-base", "--is-ancestor", ancestor, descendant],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except OSError: fail("git_unavailable")
    if result.returncode not in (0, 1): fail("git_unavailable")
    if result.returncode == 0: return True
    try:
        back = subprocess.run(["git", "-C", workspace, "merge-base", "--is-ancestor", descendant, ancestor],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
    except OSError: fail("git_unavailable")
    if back == 0: return False  # a strict rewind is never forward, whatever the trees say
    return contains(workspace, ancestor, descendant)


def contains(workspace, saved, current):
    # The saved line's work = for every path it changed since the merge base,
    # the blob it left there. Contained = each such blob was, at some point on
    # the current line since that base, the content of that path (it may have
    # moved on since; the three tiers say what that costs). Two git calls.
    mb = _q(workspace, "merge-base", saved, current)
    if not mb: return False
    saved_raw = _q(workspace, "diff", "--raw", "--no-renames", mb, saved)
    if saved_raw is None: return True  # the saved line added nothing to the base: nothing to lose
    wanted = {}  # path -> blob the saved line left (all-zero = deleted)
    for line in saved_raw.splitlines():
        if not line.startswith(":"): continue
        meta, _, path = line.partition("\t")
        parts = meta.split()
        if len(parts) < 5: continue
        wanted[path] = parts[3]
    if not wanted: return True
    seen = {}  # path -> blobs it had on the current line since the base
    log = _q(workspace, "log", "--raw", "--no-renames", "--format=", mb + ".." + current, "--", *wanted) or ""
    for line in log.splitlines():
        if not line.startswith(":"): continue
        meta, _, path = line.partition("\t")
        parts = meta.split()
        if len(parts) < 5: continue
        seen.setdefault(path, set()).add(parts[3])
    return all(blob in seen.get(path, ()) for path, blob in wanted.items())


def _q(workspace, *args):
    try:
        return subprocess.run(["git", "-C", workspace, *args], capture_output=True, text=True, timeout=20).stdout.strip() or None
    except Exception:
        return None


def fresh(workspace):
    head = _q(workspace, "rev-parse", "HEAD")
    st = _q(workspace, "status", "--porcelain") or ""
    return {"branch": _q(workspace, "rev-parse", "--abbrev-ref", "HEAD"), "head": head,
            "head_short": _q(workspace, "rev-parse", "--short", "HEAD"),
            "dirty": len([l for l in st.splitlines() if l.strip()]) if head else None,
            "upstream": _q(workspace, "rev-list", "--count", "@{upstream}..HEAD") if head else None}


def basis_id(workspace):
    h = _q(workspace, "rev-parse", "HEAD")
    return "git:" + h if h else "git:none"
