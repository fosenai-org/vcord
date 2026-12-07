# Basis providers — the registry (modularity PR-1, 2026-09-17).
#
# A basis provider answers, for one workspace directory, the questions the
# runtime never answers itself:
#
#   NAME                              the value stored as capsule["basis_provider"]
#   detect(workspace) -> bool         does this directory belong to me?
#   facts(workspace) -> dict          the seven identity keys (repository_common_dir,
#                                     repository_fingerprint, workspace, worktree_git_dir,
#                                     branch_ref, head, dirty_fingerprint); may fail()
#   touched(workspace, parent_head)   [{path, sha256|None}] the work rests on, or None
#   is_ancestor(workspace, a, b)      has the basis only moved forward?
#   fresh(workspace) -> dict          {branch, head, head_short, dirty, upstream} for the
#                                     projection; never raises, None where unknown
#   basis_id(workspace) -> str        "<name>:<version>" for the loop
#
# Providers are files under bin/lib/providers/<name>.py, executed each in its own
# namespace seeded with the runtime helpers the caller passes in (fail, sha,
# sha_file, strict_dir, strict_file, git, git_optional, no_dup, _GIT_PATHS). The
# registry asks each provider detect() in PRIORITY order (lower first; default
# 50); git declares PRIORITY 100 and detects nothing — it is what remains.
# Adding a provider = adding one file; nothing in the core changes.
import os

DEFAULT = "git"
_LOADED = {}
_ORDER = []
_PICKED = {}


def load_providers(prefix, helpers):
    """Execute every provider file once; later calls return the same namespaces."""
    if _LOADED:
        return _LOADED
    # Test oracle: providers live beside it when CORD_PLG_ORACLE_LIB is set.
    oracle = os.environ.get("CORD_PLG_ORACLE_LIB")
    pdir = (os.path.join(oracle, "providers") if oracle
            else os.path.join(os.path.realpath(prefix), "bin", "lib", "providers"))
    try:
        names = sorted(f[:-3] for f in os.listdir(pdir) if f.endswith(".py") and not f.startswith("_"))
    except OSError:
        names = []
    for name in names:
        path = os.path.join(pdir, name + ".py")
        if os.path.islink(path):
            continue
        ns = dict(helpers)
        ns["__name__"] = "cord_plg_provider_" + name
        ns["os"] = os
        with open(path, "rb") as fh:
            exec(compile(fh.read(), path, "exec"), ns)
        # a provider file is trusted only when it names itself as the file does
        if ns.get("NAME") != name or not all(callable(ns.get(k)) for k in ("detect", "facts", "touched", "is_ancestor", "fresh", "basis_id")):
            continue
        _LOADED[name] = ns
    _ORDER[:] = sorted(_LOADED, key=lambda n: (int(_LOADED[n].get("PRIORITY", 50)), n))
    return _LOADED


def provider_names():
    return list(_ORDER)


def provider_for(workspace):
    """First provider whose detect() says yes, in priority order; git is the default."""
    key = os.path.realpath(workspace)
    if key in _PICKED:
        return _PICKED[key]
    for name in _ORDER:
        p = _LOADED[name]
        if name != DEFAULT and p["detect"](workspace):
            _PICKED[key] = p
            return p
    if DEFAULT in _LOADED:
        _PICKED[key] = _LOADED[DEFAULT]
        return _PICKED[key]
    raise SystemExit("no basis provider")


def provider_named(name):
    return _LOADED.get(name)
