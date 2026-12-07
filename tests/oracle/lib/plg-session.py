#!/usr/bin/env python3
"""Cord PLG — the session as a managed object (S1, 2026-09-18).

A session is where memory gets produced. Until now it existed only as a
counter in a hook; now it is an object with a lifecycle, fed by the host's own
events, so that facts (what was run, what changed, how it ended) can later be
derived instead of declared, and a session that was killed is noticed.

    <prefix>/sessions/<session_id>/meta.json
        {schema, session_id, host, workspace, workspace_identity?, started,
         source, ended?, end_kind?: stopped|killed|compacted, events}
    <prefix>/sessions/<session_id>/events.jsonl   one event per line:
        {ts, kind, ...}   kind ∈ start | tool | save | projection | stop_requested
                               | compact | ended

Only pointers and digests are recorded — a path, a command, the last 512 bytes
of an output and its sha256 — never file contents. The session object is not
memory: capsules are. It is the production record memory is derived from, and
it can be pruned like the archive.

Every function here is fail-quiet: a session record that cannot be written
must never break the host or the save path.
"""
import hashlib
import fcntl
import json
import os
import re
import stat
import tempfile
import threading
import time
from contextlib import contextmanager

SCHEMA = "cord-plg-session/v1"
TAIL_BYTES = 512
SAVE_TOOLS = ("memory_save", "loop_score", "loop_select", "loop_propose", "loop_init")
SHELL_SAVE = re.compile(r"cord-plg\s+(--json\s+)?(memory\s+save|checkpoint\s+create|memory\s+close|loop\s+(score|select|propose|init))")
SQLITE_MARKER = b"cord-plg-session-sqlite/v1\n"
SQLITE_DATABASE_NAMES = (
    "session-state.sqlite3",
    "session-state.sqlite3-wal",
    "session-state.sqlite3-shm",
    "session-state.sqlite3-journal",
)
INSTALL_MANIFEST_LIMIT = 64 * 1024
_SESSION_WRITE_LOCKS = threading.local()
_ORIGIN_FORMAT_MARKER = ".source-origin-v1"
_COVERAGE_KEYS = ("_cord_folded_bytes", "_cord_folded_checkpoint",
                  "_cord_coverage_stamp", "_cord_coverage_proof")


class UnsupportedSessionStorage(RuntimeError):
    """Python must not read or write the Rust-owned SQLite session store."""


def _manifest_session_store(prefix):
    path = os.path.join(prefix, "manifest.json")
    try:
        before = os.lstat(path)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise UnsupportedSessionStorage("session storage manifest is unreadable") from error
    if stat.S_ISLNK(before.st_mode) or not stat.S_ISREG(before.st_mode):
        raise UnsupportedSessionStorage("session storage manifest is not a regular file")
    flags = os.O_RDONLY | getattr(os, "O_NONBLOCK", 0)
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        fd = os.open(path, flags)
        try:
            opened = os.fstat(fd)
            if (not stat.S_ISREG(opened.st_mode) or opened.st_dev != before.st_dev
                    or opened.st_ino != before.st_ino):
                raise UnsupportedSessionStorage("session storage manifest changed while opening")
            raw = os.read(fd, INSTALL_MANIFEST_LIMIT + 1)
        finally:
            os.close(fd)
    except UnsupportedSessionStorage:
        raise
    except OSError as error:
        raise UnsupportedSessionStorage("session storage manifest is unreadable") from error
    if len(raw) > INSTALL_MANIFEST_LIMIT:
        raise UnsupportedSessionStorage("session storage manifest is oversized")
    try:
        def reject_duplicates(pairs):
            value = {}
            for key, item in pairs:
                if key in value:
                    raise ValueError("duplicate manifest key")
                value[key] = item
            return value

        manifest = json.loads(raw.decode("utf-8"), object_pairs_hook=reject_duplicates)
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise UnsupportedSessionStorage("session storage manifest is invalid") from error
    if not isinstance(manifest, dict):
        raise UnsupportedSessionStorage("session storage manifest is invalid")
    if "session_store" not in manifest:
        return None
    value = manifest["session_store"]
    if value == "sqlite-v1":
        raise UnsupportedSessionStorage("SQLite session storage is unsupported by Python")
    raise UnsupportedSessionStorage("session storage manifest names an unsupported format")


def _session_storage_guard(prefix):
    _manifest_session_store(prefix)
    root = os.path.join(prefix, "sessions")
    if os.path.lexists(root):
        if os.path.islink(root):
            raise UnsupportedSessionStorage("session storage marker must not be a symlink")
        if not os.path.isdir(root):
            marker = None
            if os.path.isfile(root):
                try:
                    with open(root, "rb") as handle:
                        marker = handle.read(len(SQLITE_MARKER) + 1)
                except OSError:
                    pass
            if marker == SQLITE_MARKER:
                raise UnsupportedSessionStorage("SQLite session storage is unsupported by Python")
            raise UnsupportedSessionStorage("session storage path is not a legacy directory")
    for name in SQLITE_DATABASE_NAMES:
        if os.path.lexists(os.path.join(prefix, name)):
            raise UnsupportedSessionStorage("SQLite session storage is unsupported by Python")
    return root


def _now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _safe_id(session_id):
    s = re.sub(r"[^A-Za-z0-9_.-]", "_", str(session_id or ""))[:80]
    return s or None


def session_dir(prefix, session_id, create=False):
    root = _session_storage_guard(prefix)
    sid = _safe_id(session_id)
    if not sid:
        return None
    d = os.path.join(root, sid)
    if create:
        try:
            os.makedirs(d, mode=0o700, exist_ok=True)
        except OSError:
            return None
    return d


def _source_stat_stamp(d):
    """Private coverage guard; never an authority for source facts."""
    try:
        info = os.lstat(os.path.join(d, "events.jsonl"))
    except OSError:
        return None
    return _source_stamp_from_stat(info)


def _source_stamp_from_stat(info):
    if not stat.S_ISREG(info.st_mode):
        return None
    msec, mnsec = divmod(info.st_mtime_ns, 1_000_000_000)
    csec, cnsec = divmod(info.st_ctime_ns, 1_000_000_000)
    return [info.st_dev, info.st_ino, info.st_size,
            msec, mnsec, csec, cnsec]


def _coverage_racy(stamp):
    now = time.time_ns()
    # Future times (including clock rollback) are untrusted too.
    return any(now - (stamp[sec] * 1_000_000_000 + stamp[sec + 1]) <= 2_000_000_000
               for sec in (3, 5))


def _valid_coverage_proof(proof, folded):
    return (type(folded) is int and isinstance(proof, dict) and type(proof.get("version")) is int
            and proof["version"] == 1 and type(proof.get("bytes")) is int
            and proof["bytes"] == folded and folded >= 0
            and isinstance(proof.get("sha256"), str)
            and re.fullmatch(r"[0-9a-f]{64}", proof["sha256"]) is not None
            and type(proof.get("racy")) is bool)


def _coverage_prefix_digest(d, length, stamp, prior=None):
    """Hash exactly the covered bytes, with nofollow and stable fd/path checks."""
    if type(length) is not int or length < 0 or stamp is None or length > stamp[2]:
        return None
    if prior is not None and prior["bytes"] > length:
        return None
    fd = None
    try:
        if _source_stat_stamp(d) != stamp:
            return None
        fd = os.open(os.path.join(d, "events.jsonl"),
                     os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
        if _source_stamp_from_stat(os.fstat(fd)) != stamp:
            return None
        digest = hashlib.sha256()
        prior_digest = hashlib.sha256()
        prior_remaining = prior["bytes"] if prior is not None else 0
        remaining = length
        while remaining:
            chunk = os.read(fd, min(remaining, 1024 * 1024))
            if not chunk:
                return None
            digest.update(chunk)
            if prior_remaining:
                prior_digest.update(chunk[:prior_remaining])
                prior_remaining = max(0, prior_remaining - len(chunk))
            remaining -= len(chunk)
        if prior is not None and prior_digest.hexdigest() != prior["sha256"]:
            return None
        if (_source_stamp_from_stat(os.fstat(fd)) != stamp
                or _source_stat_stamp(d) != stamp):
            return None
        return digest.hexdigest()
    except OSError:
        return None
    finally:
        if fd is not None:
            os.close(fd)


def _validated_coverage(stored, d):
    if not isinstance(stored, dict):
        return {}
    folded = stored.get("_cord_folded_bytes")
    stamp = stored.get("_cord_coverage_stamp")
    current = _source_stat_stamp(d)
    checkpoint = stored.get("_cord_folded_checkpoint")
    proof = stored.get("_cord_coverage_proof")
    if (type(folded) is not int or folded < 0 or current is None or folded > current[2]
            or not isinstance(stamp, list) or len(stamp) != 7
            or any(type(item) is not int for item in stamp) or stamp != current
            or not _valid_coverage_proof(proof, folded)
            or ("_cord_folded_checkpoint" in stored and (not isinstance(checkpoint, str)
                or re.fullmatch(r"sha256:[0-9a-f]{64}", checkpoint) is None))):
        return {}
    racy = _coverage_racy(current)
    if ((proof["racy"] or racy)
            and _coverage_prefix_digest(d, folded, current) != proof["sha256"]):
        return {}
    result = {key: stored[key] for key in _COVERAGE_KEYS if key in stored}
    # Aging alone cannot settle a stored racy proof: the audit above must pass.
    result["_cord_coverage_proof"] = dict(proof, racy=racy)
    return result


def _read_meta(d):
    try:
        with open(os.path.join(d, "meta.json"), encoding="utf-8") as handle:
            stored = json.load(handle)
        if not isinstance(stored, dict):
            stored = None
    except (OSError, ValueError, UnicodeError):
        stored = None
    try:
        origin, replayed = _replay_origin_meta(d)
    except (OSError, ValueError, UnicodeError):
        return None
    if not origin:
        try:
            new_format = _origin_format_present(d)
        except OSError:
            return None
        if (new_format or stored is not None
                and ("_cord_cursor" in stored or "_cord_generation" in stored)):
            return None
        # No source origin means the historical meta.json format still owns
        # this session. Do not infer a new counter from unmarked old events.
        if stored is not None:
            coverage = _validated_coverage(stored, d)
            for key in _COVERAGE_KEYS:
                stored.pop(key, None)
            stored.update(coverage)
        return stored
    if replayed is None:
        return None
    if stored is not None:
        immutable = ("schema", "session_id", "host", "workspace", "started", "source",
                     "recovered_origin", "recovered_at", "workspace_identity")
        if any(key in stored and stored[key] != replayed.get(key) for key in immutable):
            return None
        # These are old native validation stamps, never freshly asserted by
        # Python. The source append invalidates them for native replay.
        for key in ("_cord_cursor", "_cord_generation"):
            if key in stored:
                replayed[key] = stored[key]
        coverage = _validated_coverage(stored, d)
        cursor = stored.get("_cord_cursor")
        if (coverage and ((type(cursor) is int and 0 <= cursor <= coverage["_cord_coverage_stamp"][2])
                          or (cursor is None and _origin_format_present(d)))):
            replayed.update(coverage)
    return replayed


def _origin_format_present(d):
    path = os.path.join(d, _ORIGIN_FORMAT_MARKER)
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return False
    # A damaged or substituted format fence still forbids legacy fallback.
    return info is not None


def _mark_origin_format(d):
    path = os.path.join(d, _ORIGIN_FORMAT_MARKER)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except FileExistsError:
        info = os.lstat(path)
        if not stat.S_ISREG(info.st_mode) or info.st_size != len(b"origin-v1\n"):
            return False
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        try:
            opened = os.fstat(fd)
            return ((opened.st_dev, opened.st_ino) == (info.st_dev, info.st_ino)
                    and os.read(fd, len(b"origin-v1\n") + 1) == b"origin-v1\n")
        finally:
            os.close(fd)
    try:
        os.write(fd, b"origin-v1\n")
    finally:
        os.close(fd)
    return True


def _nonempty_text(value):
    return isinstance(value, str) and bool(value)


def _replay_origin_meta(d):
    """Cold projection of a new-format source log; no independent counter."""
    path = os.path.join(d, "events.jsonl")
    try:
        before = os.stat(path, follow_symlinks=False)
    except FileNotFoundError:
        return False, None
    if not stat.S_ISREG(before.st_mode):
        raise OSError("session events are not a regular file")
    source = None
    saw_origin = False
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(path, flags)
    if not stat.S_ISREG(os.fstat(fd).st_mode) or (os.fstat(fd).st_dev, os.fstat(fd).st_ino) != (before.st_dev, before.st_ino):
        os.close(fd)
        raise OSError("session events changed while opening")
    with os.fdopen(fd, encoding="utf-8") as handle:
        for line_number, line in enumerate(handle, 1):
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(event, dict):
                continue
            if "_cord_session" in event:
                if line_number != 1 or saw_origin or not isinstance(event["_cord_session"], dict):
                    return True, None
                base = event["_cord_session"]
                kind = event.get("kind")
                if (base.get("schema") != SCHEMA
                        or base.get("session_id") != os.path.basename(d)
                        or base.get("events") != 0 or type(base.get("events")) is not int
                        or kind not in ("start", "recovered")
                        or base.get("workspace") != event.get("workspace")
                        or any(not isinstance(base.get(key), str) for key in ("workspace", "host", "source"))
                        or "ended" in base or "end_kind" in base
                        or kind == "start" and (
                            not _nonempty_text(base.get("started"))
                            or not _nonempty_text(event.get("ts"))
                            or base["started"] != event["ts"]
                            or base.get("source") != event.get("source"))
                        or kind == "recovered" and (
                            not _nonempty_text(base.get("recovered_at"))
                            or not _nonempty_text(event.get("ts"))
                            or base["recovered_at"] != event["ts"]
                            or not _nonempty_text(base.get("recovered_origin"))
                            or not _nonempty_text(event.get("origin"))
                            or base["recovered_origin"] != event["origin"]
                            or base.get("source") != "recovered:" + event["origin"])):
                    return True, None
                source = dict(base)
                saw_origin = True
                continue
            if source is None:
                continue
            kind = event.get("kind")
            counted = event.get("_cord_counted") is True
            if counted or kind == "start":
                if source["events"] == (1 << 64) - 1:
                    return True, None
                source["events"] += 1
            if not counted and kind in ("start", "reopened"):
                source.pop("ended", None)
                source.pop("end_kind", None)
            elif not counted and kind == "ended":
                source["ended"] = event.get("ts")
                source["end_kind"] = event.get("end_kind")
            source.pop("_cord_folded_bytes", None)
    after = os.stat(path, follow_symlinks=False)
    identity = lambda s: (s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
    if identity(before) != identity(after):
        raise OSError("session events changed during replay")
    return saw_origin, source


def _public_meta(meta):
    result = dict(meta)
    for key in ("_cord_cursor", "_cord_generation", "_cord_folded_bytes",
                "_cord_folded_checkpoint", "_cord_coverage_stamp", "_cord_coverage_proof",
                "_cord_published_facts"):
        result.pop(key, None)
    return result


def _public_event(event):
    if not isinstance(event, dict):
        return event
    result = dict(event)
    result.pop("_cord_session", None)
    result.pop("_cord_counted", None)
    return result


def _invalidate_session_index(d):
    """Persist a legacy-writer generation before and after source mutation.

    This is a cache invalidation hint, never session or fold authority.
    """
    root = os.path.dirname(d)
    marker = os.path.join(root, ".index-invalidated")
    tmp = None
    try:
        fd, tmp = tempfile.mkstemp(prefix=".index-invalidated.", dir=root)
        with os.fdopen(fd, "wb") as handle:
            handle.write(os.urandom(16))
            handle.flush()
        os.replace(tmp, marker)
        tmp = None
        return True
    except OSError:
        return False
    finally:
        if tmp is not None:
            try:
                os.unlink(tmp)
            except OSError:
                pass


@contextmanager
def _session_source_write_lock(d, create=True):
    """Thread-local reentry keeps a whole operation under one source lock."""
    key = os.path.abspath(d)
    directory = os.lstat(d)
    if not stat.S_ISDIR(directory.st_mode):
        raise OSError("session directory is not a real directory")
    identity = (directory.st_dev, directory.st_ino)
    held = getattr(_SESSION_WRITE_LOCKS, "held", None)
    if held is None:
        held = {}
        _SESSION_WRITE_LOCKS.held = held
    if key in held:
        fd, depth, locked_identity = held[key]
        if identity != locked_identity:
            raise OSError("session directory changed while locked")
        held[key] = (fd, depth + 1, locked_identity)
        try:
            yield
        finally:
            held[key] = (fd, depth, locked_identity)
        return
    flags = os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
    if create:
        flags |= os.O_CREAT
    fd = os.open(os.path.join(d, ".session-v1.lock"), flags, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError("session source lock is not a regular file")
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        current = os.lstat(d)
        if (current.st_dev, current.st_ino) != identity:
            raise OSError("session directory changed while locking")
        held[key] = (fd, 1, identity)
        try:
            yield
        finally:
            del held[key]
    finally:
        os.close(fd)


@contextmanager
def _session_index_write_lock(d):
    """Serialize a legacy source write against Rust index snapshots."""
    index = os.path.join(os.path.dirname(d), ".active-index")
    os.makedirs(index, mode=0o700, exist_ok=True)
    if os.path.islink(index):
        raise OSError("session index is a symlink")
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(os.path.join(index, ".lock"), flags, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError("session index lock is not a regular file")
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def _write_meta(d, meta, coverage_stamp=None, coverage_digest=None, require_coverage=False):
    try:
        with _session_source_write_lock(d):
            with _session_index_write_lock(d):
                if not _invalidate_session_index(d):
                    return False
                # A stored coverage offset remains a prefix hint after append.
                # New facts past it stay pending; lifecycle-only suffixes do not
                # invalidate already accepted facts.
                # Retain native cursor/generation exactly as read. A source
                # append makes that old stamp stale and forces native replay.
                meta = dict(meta)
                coverage = {}
                append = getattr(_SESSION_WRITE_LOCKS, "trusted_appends", {}).pop(os.path.abspath(d), None)
                if type(meta.get("_cord_folded_bytes")) is int:
                    stamp = _source_stat_stamp(d)
                    if stamp is None:
                        return False
                    previous = meta.get("_cord_coverage_stamp")
                    proof = meta.get("_cord_coverage_proof")
                    folded = meta["_cord_folded_bytes"]
                    authorized = (coverage_stamp is not None and coverage_stamp == stamp)
                    trusted_append = append is not None and append == (previous, stamp)
                    valid_prior = (isinstance(proof, dict)
                                   and _valid_coverage_proof(proof, proof.get("bytes")))
                    checkpoint = meta.get("_cord_folded_checkpoint")
                    valid_checkpoint = ("_cord_folded_checkpoint" not in meta
                                        or isinstance(checkpoint, str)
                                        and re.fullmatch(r"sha256:[0-9a-f]{64}", checkpoint) is not None)
                    if (0 <= folded <= stamp[2] and (authorized
                            or valid_prior and (trusted_append
                                or previous == stamp and folded == proof["bytes"])) and valid_checkpoint):
                        racy = _coverage_racy(stamp)
                        # Audit old and extended coverage in the same stable
                        # descriptor read, before accepting any new digest.
                        digest = _coverage_prefix_digest(d, folded, stamp, prior=proof if valid_prior else None)
                        if digest is not None and (coverage_digest is None or digest == coverage_digest):
                            # Keep the validated digest when the covered length
                            # is unchanged; never re-hash changed bytes into a
                            # replacement proof for old, already published facts.
                            if valid_prior and proof["bytes"] == folded:
                                digest = proof["sha256"]
                            meta["_cord_coverage_stamp"] = stamp
                            meta["_cord_coverage_proof"] = {
                                "version": 1, "bytes": folded, "sha256": digest, "racy": racy}
                            coverage = {key: meta[key] for key in _COVERAGE_KEYS if key in meta}
                for key in _COVERAGE_KEYS:
                    meta.pop(key, None)
                meta.update(coverage)
                tmp = os.path.join(d, "meta.json.tmp")
                with open(tmp, "w", encoding="utf-8") as f:
                    json.dump(meta, f, ensure_ascii=False, separators=(",", ":"))
                os.replace(tmp, os.path.join(d, "meta.json"))
                # Generic writes succeed even when stale coverage is dropped.
                # Publication acknowledgement additionally requires accepted
                # coverage; rejection never rolls back the saved checkpoint.
                return _invalidate_session_index(d) and (not require_coverage or bool(coverage))
    except OSError:
        return False


def _append(d, ev):
    try:
        with _session_source_write_lock(d):
            appends = getattr(_SESSION_WRITE_LOCKS, "trusted_appends", None)
            if appends is None:
                appends = {}
                _SESSION_WRITE_LOCKS.trusted_appends = appends
            appends.pop(os.path.abspath(d), None)
            with _session_index_write_lock(d):
                if not _invalidate_session_index(d):
                    return False
                ev = dict(ev)
                ev.setdefault("ts", _now())
                path = os.path.join(d, "events.jsonl")
                try:
                    before = os.lstat(path)
                except FileNotFoundError:
                    before = None
                if before is not None and not stat.S_ISREG(before.st_mode):
                    return False
                before_stamp = _source_stat_stamp(d)
                flags = os.O_RDWR | os.O_APPEND | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
                fd = os.open(path, flags, 0o600)
                try:
                    opened = os.fstat(fd)
                    if (not stat.S_ISREG(opened.st_mode)
                            or before is not None and (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino)):
                        return False
                    if opened.st_size:
                        os.lseek(fd, -1, os.SEEK_END)
                        if os.read(fd, 1) != b"\n":
                            os.write(fd, b"\n")
                    payload = (json.dumps(ev, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")
                    view = memoryview(payload)
                    while view:
                        written = os.write(fd, view)
                        if written == 0:
                            raise OSError("session append made no progress")
                        view = view[written:]
                    # OS-visible append, matching Rust's process-restart
                    # contract. No power-loss persistence is claimed here.
                    after = os.lstat(path)
                    if (after.st_dev, after.st_ino) != (opened.st_dev, opened.st_ino):
                        return False
                finally:
                    os.close(fd)
                if not _invalidate_session_index(d):
                    return False
                appends[os.path.abspath(d)] = (before_stamp, _source_stat_stamp(d))
                return True
    except OSError:
        return False


def open_session(prefix, session_id, workspace, host, source=None):
    """Start (or re-enter) a session. Re-entering after a compact keeps the object."""
    d = session_dir(prefix, session_id, create=True)
    if not d:
        return None
    try:
        with _session_source_write_lock(d):
            return _open_session_locked(d, session_id, workspace, host, source)
    except OSError:
        return None


def _open_session_locked(d, session_id, workspace, host, source):
    meta = _read_meta(d)
    if meta is None:
        if _origin_format_present(d):
            # A prior new-format creation needs repair, never a second origin.
            return None
        events_path = os.path.join(d, "events.jsonl")
        try:
            existing = os.lstat(events_path)
        except FileNotFoundError:
            existing = None
        if existing is not None and (not stat.S_ISREG(existing.st_mode) or existing.st_size):
            # Never add a second origin after history that needs recovery.
            return None
        meta = {"schema": SCHEMA, "session_id": _safe_id(session_id), "host": host, "workspace": workspace,
                "started": _now(), "source": source or "startup", "events": 0}
        if not _mark_origin_format(d):
            return None
        # The first source event carries the base metadata for crash replay.
        if not _append(d, {"kind": "start", "source": meta["source"], "workspace": workspace,
                           "ts": meta["started"],
                           "_cord_session": dict(meta)}):
            return None
        if not _write_meta(d, meta):
            return None
    else:
        if meta.get("workspace") != workspace:
            # the same host session moved to another directory: the object follows the workspace it began in
            if not _append(d, {"kind": "start", "source": source or "reenter", "workspace": workspace, "note": "different workspace"}):
                return None
        else:
            if not _append(d, {"kind": "start", "source": source or "reenter", "workspace": workspace}):
                return None
        meta["events"] = meta.get("events", 0) + 1
        meta.pop("ended", None); meta.pop("end_kind", None)   # a compacted/resumed session is alive again
        if not _write_meta(d, meta):
            return None
    return d


def record_event(prefix, session_id, ev):
    d = session_dir(prefix, session_id)
    if not d or not os.path.isdir(d):
        return False
    try:
        with _session_source_write_lock(d):
            return _record_event_locked(d, ev)
    except OSError:
        return False


def _accepted_save_digest(response):
    if not isinstance(response, dict):
        return None
    if _receipt_layer_failed(response):
        return None
    reply = response.get("structuredContent")
    if not isinstance(reply, dict):
        reply = response
    if _receipt_layer_failed(reply):
        return None
    if "capsule_sha256" not in reply and isinstance(response.get("stdout"), str):
        # Shell tool replies carry the CLI's JSON in stdout. Never infer an
        # accepted publication from a command name or a digest in prose.
        try:
            reply = json.loads(response["stdout"].strip())
        except (ValueError, TypeError):
            return None
    if not isinstance(reply, dict):
        return None
    if _receipt_layer_failed(reply):
        return None
    digest = reply.get("capsule_sha256")
    if reply.get("result") == "pass" and isinstance(digest, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        return digest
    return None


def _receipt_layer_failed(layer):
    return (layer.get("result") not in (None, "pass")
            or layer.get("ok") is False
            or ("error" in layer and layer["error"] is not None)
            or any(layer.get(key) for key in ("isError", "is_error", "is_interrupt", "interrupted"))
            or layer.get("exit_code") not in (None, 0))


def _accepted_event_save_digest(ev, response):
    if not isinstance(ev, dict) or ev.get("save") is not True:
        return None
    if ev.get("interrupted") is True or ev.get("exit_code") not in (None, 0):
        return None
    name = ev.get("name")
    if name == "Bash":
        command = ev.get("command") or ""
        # tool_event keeps only the first 500 characters. A suffix could hide
        # another shell operation, so a full buffer is never a pure-save proof.
        if not isinstance(command, str) or len(command) >= 500:
            return None
        pure = re.fullmatch(r"cord-plg[ \t]+(?:--json[ \t]+)?checkpoint[ \t]+create", command.strip())
        if not pure:
            pure = re.fullmatch(
                r"cord-plg[ \t]+(?:--json[ \t]+)?memory[ \t]+save"
                r"(?:[ \t]+(?:--merge|--session[ \t]+[A-Za-z0-9_.-]{1,80})){0,2}",
                command.strip())
        if not pure:
            return None
    elif not isinstance(name, str) or not name.endswith("memory_save"):
        return None
    return _accepted_save_digest(response)


def record_with_receipt(prefix, session_id, ev, response):
    d = session_dir(prefix, session_id)
    if not d or not os.path.isdir(d):
        return False
    try:
        with _session_source_write_lock(d):
            return _record_event_locked(d, ev, _accepted_event_save_digest(ev, response))
    except OSError:
        return False


def _record_event_locked(d, ev, receipt_digest=None):
    # Native source replay counts recorded payloads from this log marker.
    # Lifecycle events appended by open/end/sweep must remain unmarked.
    recorded = dict(ev)
    recorded.pop("_cord_session", None)
    recorded["_cord_counted"] = True
    meta = _read_meta(d)
    if meta is None:
        return False
    before = os.lstat(os.path.join(d, "events.jsonl"))
    if not stat.S_ISREG(before.st_mode):
        return False
    advance_save = (recorded.get("save") is True
                    and receipt_digest is not None
                    and receipt_digest == meta.get("_cord_folded_checkpoint")
                    and meta.get("_cord_folded_bytes") == before.st_size)
    ok = _append(d, recorded)
    if not ok:
        return False
    meta["events"] = meta.get("events", 0) + 1
    if advance_save:
        after = os.lstat(os.path.join(d, "events.jsonl"))
        if stat.S_ISREG(after.st_mode) and (after.st_dev, after.st_ino) == (before.st_dev, before.st_ino):
            meta["_cord_folded_bytes"] = after.st_size
            meta.pop("_cord_folded_checkpoint", None)
    return _write_meta(d, meta)


def _source_token_locked(d):
    """Capture the exact raw prefix used by a Python auto-save."""
    path = os.path.join(d, "events.jsonl")
    before = os.lstat(path)
    if not stat.S_ISREG(before.st_mode):
        raise OSError("session events are not a regular file")
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    try:
        opened = os.fstat(fd)
        if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
            raise OSError("session source changed while opening")
        digest = hashlib.sha256()
        size = 0
        while True:
            chunk = os.read(fd, 1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
            size += len(chunk)
        after = os.fstat(fd)
        if (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns) != (
                before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns):
            raise OSError("session source changed during capture")
        return {"size": size, "sha256": digest.hexdigest(),
                "dev": opened.st_dev, "ino": opened.st_ino}
    finally:
        os.close(fd)


def derive_for_publication(prefix, session_id):
    """Bind the existing Python derive to one captured source prefix."""
    d = session_dir(prefix, session_id)
    if not d or not os.path.isdir(d):
        return None, None
    try:
        with _session_source_write_lock(d):
            token = _source_token_locked(d)
            facts = derive(prefix, session_id)
            if not facts or _source_token_locked(d) != token:
                return None, None
            token["session_id"] = _safe_id(session_id)
            return facts, token
    except (OSError, ValueError, UnicodeError):
        return None, None


def capture_declared(prefix, workspace):
    """Capture one unambiguous live session before a declared publisher runs."""
    root = _session_storage_guard(prefix)
    workspace = os.path.realpath(workspace)
    found = None
    try:
        names = sorted(os.listdir(root))
        for name in names:
            if name == ".active-index" or _safe_id(name) != name:
                continue
            d = os.path.join(root, name)
            if not os.path.isdir(d) or not os.path.lexists(os.path.join(d, "meta.json")):
                continue
            with _session_source_write_lock(d, create=False):
                meta = _read_meta(d)
                if not meta or meta.get("workspace") != workspace or meta.get("ended"):
                    continue
                if found is not None:
                    return None
                token = _source_token_locked(d)
                token["session_id"] = name
                found = token
    except (OSError, ValueError, UnicodeError):
        return None
    return found


def ack_publication(prefix, token, checkpoint, manual=False):
    """After accepted checkpoint creation, acknowledge only its captured bytes."""
    if not isinstance(checkpoint, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", checkpoint):
        return False
    if not isinstance(token, dict):
        return False
    sid = token.get("session_id")
    size = token.get("size")
    digest = token.get("sha256")
    if (not isinstance(sid, str) or _safe_id(sid) != sid
            or type(size) is not int or size < 0
            or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)):
        return False
    d = session_dir(prefix, sid)
    if not d or not os.path.isdir(d):
        return False
    try:
        with _session_source_write_lock(d):
            path = os.path.join(d, "events.jsonl")
            source_before = _source_stat_stamp(d)
            fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            try:
                opened = os.fstat(fd)
                if (not stat.S_ISREG(opened.st_mode) or opened.st_size < size
                        or opened.st_dev != token.get("dev") or opened.st_ino != token.get("ino")):
                    return False
                hashed = hashlib.sha256()
                remaining = size
                while remaining:
                    chunk = os.read(fd, min(remaining, 1024 * 1024))
                    if not chunk:
                        return False
                    hashed.update(chunk)
                    remaining -= len(chunk)
                if hashed.hexdigest() != digest:
                    return False
            finally:
                os.close(fd)
            source_after = _source_stat_stamp(d)
            if source_before is None or source_before != source_after:
                return False
            meta = _read_meta(d)
            if meta is None:
                return False
            prior = meta.get("_cord_folded_bytes")
            prior = prior if type(prior) is int else 0
            if prior > size:
                return False
            meta["_cord_folded_bytes"] = size
            if manual:
                meta["_cord_folded_checkpoint"] = checkpoint
            else:
                meta.pop("_cord_folded_checkpoint", None)
            return _write_meta(d, meta, coverage_stamp=source_after, coverage_digest=digest,
                               require_coverage=True)
    except (OSError, ValueError):
        return False


def end_session(prefix, session_id, kind):
    d = session_dir(prefix, session_id)
    if not d or not os.path.isdir(d):
        return False
    try:
        with _session_source_write_lock(d):
            return _end_session_locked(d, kind)
    except OSError:
        return False


def _end_session_locked(d, kind):
    meta = _read_meta(d)
    if meta is None:
        return False
    if meta.get("ended") and meta.get("end_kind") == kind:
        return True
    ended = _now()
    if not _append(d, {"kind": "ended", "end_kind": kind, "ts": ended}):
        return False
    meta.update({"ended": ended, "end_kind": kind})
    if not _write_meta(d, meta):
        return False
    return True


def _uncovered_tools(d, offset):
    path = os.path.join(d, "events.jsonl")
    source_before = _source_stat_stamp(d)
    before = os.lstat(path)
    if source_before is None or not stat.S_ISREG(before.st_mode):
        raise OSError("session events are not a regular file")
    if type(offset) is not int or offset < 0 or offset > before.st_size:
        offset = 0
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    try:
        opened = os.fstat(fd)
        if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
            raise OSError("session events changed while opening")
        os.lseek(fd, offset, os.SEEK_SET)
        killed = False
        with os.fdopen(fd, encoding="utf-8") as handle:
            fd = None
            for line in handle:
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(event, dict) and event.get("kind") == "tool":
                    return True, before.st_size
                if (isinstance(event, dict) and event.get("kind") == "ended"
                        and event.get("end_kind") == "killed"):
                    killed = True
        if killed:
            # A kill after previously published tool facts changes the derived
            # stage once. An empty session has no fact half to publish.
            facts = derive(os.path.dirname(os.path.dirname(d)), os.path.basename(d))
            if facts and facts.get("tool_calls"):
                return True, before.st_size
        if _source_stat_stamp(d) != source_before:
            raise OSError("session source changed during uncovered scan")
        return False, before.st_size
    finally:
        if fd is not None:
            os.close(fd)


def sweep_killed(prefix, workspace, current_session_id, detailed=False):
    """At a start: every other session of this workspace that never ended was killed.
    Returns the ids marked, so the caller can fold their facts into memory later (S2)."""
    root = _session_storage_guard(prefix)
    killed_noticed, ended_pending = [], []
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return {"killed_noticed": [], "ended_pending": []} if detailed else []
    cur = _safe_id(current_session_id)
    for name in names:
        if name == cur:
            continue
        d = os.path.join(root, name)
        if not os.path.isdir(d):
            continue
        try:
            with _session_source_write_lock(d):
                meta = _read_meta(d)
                if not meta or meta.get("workspace") != workspace:
                    continue
                if meta.get("ended"):
                    if not detailed:
                        stamp = _source_stat_stamp(d)
                        if stamp is not None and meta.get("_cord_folded_bytes") != stamp[2]:
                            ended_pending.append(name)
                        continue
                    has_tools, length = _uncovered_tools(d, meta.get("_cord_folded_bytes"))
                    if has_tools:
                        ended_pending.append(name)
                    elif meta.get("_cord_folded_bytes") != length:
                        meta["_cord_folded_bytes"] = length
                        _write_meta(d, meta, coverage_stamp=_source_stat_stamp(d))
                    continue
                ended = _now()
                if not _append(d, {"kind": "ended", "end_kind": "killed",
                                   "noticed_by": cur, "ts": ended}):
                    continue
                meta.update({"ended": ended, "end_kind": "killed"})
                if _write_meta(d, meta):
                    killed_noticed.append(name)
        except OSError:
            continue
    if detailed:
        return {"killed_noticed": killed_noticed, "ended_pending": ended_pending}
    return killed_noticed + ended_pending


# ── host event → session event ───────────────────────────────────────────────

def _digest(s):
    return "sha256:" + hashlib.sha256((s or "").encode("utf-8", "replace")).hexdigest()


def _tail(s):
    b = (s or "").encode("utf-8", "replace")
    return b[-TAIL_BYTES:].decode("utf-8", "replace")


def _rel(path, workspace):
    try:
        p = os.path.realpath(path)
        w = os.path.realpath(workspace)
        return os.path.relpath(p, w) if p.startswith(w + os.sep) else p
    except Exception:
        return path


VERIFY_KIND = "cord-plg-verify"
VERIFY_TIERS = ("agent", "declared")
_SHA256 = re.compile(r"sha256:[0-9a-f]{64}")


def verify_receipt(resp):
    """The receipt of Cord's own `verify` tool, as the host hands it to a hook:
    an object (itself, or under structuredContent / content[0].text), a content
    list, or text whose first line is the receipt. None when it is not one; a
    claimed receipt that is malformed is an error, never a verification."""
    found = None
    if isinstance(resp, dict):
        if resp.get("kind") == VERIFY_KIND:
            found = resp
        elif isinstance(resp.get("structuredContent"), dict):
            found = resp["structuredContent"]
        elif isinstance(resp.get("content"), list):
            resp = resp["content"]
    if isinstance(resp, list):
        resp = next((b.get("text") for b in resp if isinstance(b, dict) and isinstance(b.get("text"), str)), None)
    if found is None and isinstance(resp, str):
        try:
            found = json.loads(resp.split("\n", 1)[0])
        except ValueError:
            return None
    if not isinstance(found, dict) or found.get("kind") != VERIFY_KIND:
        return None
    ok = (found.get("tier") in VERIFY_TIERS and isinstance(found.get("command"), str) and found["command"]
          and type(found.get("exit_code")) is int and found["exit_code"] >= 0
          and isinstance(found.get("output_sha256"), str) and _SHA256.fullmatch(found["output_sha256"])
          and isinstance(found.get("output_tail"), str))
    if not ok:
        raise ValueError("verify receipt is malformed")
    return found


def tool_event(host_ev, workspace):
    """Reduce a PostToolUse payload to what a fact can later be derived from."""
    name = str(host_ev.get("tool_name") or "")
    inp = host_ev.get("tool_input") or {}
    resp = host_ev.get("tool_response")
    ev = {"kind": "tool", "name": name}
    if name in ("Edit", "Write", "MultiEdit", "NotebookEdit"):
        fp = inp.get("file_path") or inp.get("notebook_path")
        if fp:
            ev["files"] = [_rel(fp, workspace)]
    elif name == "Bash":
        cmd = str(inp.get("command") or "")
        ev["command"] = cmd[:500]
        # H3: the exit code is the world's answer and travels with the event. A
        # zero exit arrives as PostToolUse with {stdout, stderr}; a non-zero exit
        # arrives as PostToolUseFailure with error = "Exit code N\n<output>"
        # (Claude Code, measured 2026-09-18) — there is no exit code field.
        err = host_ev.get("error")
        if host_ev.get("hook_event_name") == "PostToolUseFailure" or isinstance(err, str):
            m = re.match(r"^Exit code (\d+)\n?", err or "")
            ev["exit_code"] = int(m.group(1)) if m else 1
            out = (err or "")[m.end():] if m else (err or "")
            ev["output_tail"] = _tail(out)
            ev["output_sha256"] = _digest(out)
            if host_ev.get("is_interrupt"):
                ev["interrupted"] = True
        elif isinstance(resp, dict):
            out = str(resp.get("stdout") or "") + (("\n" + str(resp.get("stderr"))) if resp.get("stderr") else "")
            ev["exit_code"] = 0
            ev["output_tail"] = _tail(out)
            ev["output_sha256"] = _digest(out)
            if resp.get("interrupted"):
                ev["interrupted"] = True
        if SHELL_SAVE.search(cmd):
            ev["save"] = True
    elif name.endswith("__verify") and verify_receipt(resp):
        # Cord ran the command itself: the real exit code (no pipe) and the
        # digest of the full output, not a tail the agent's command produced.
        r = verify_receipt(resp)
        ev.update(command=r["command"][:500], exit_code=r["exit_code"], output_tail=_tail(r["output_tail"]),
                  output_sha256=r["output_sha256"], verified_by="cord", tier=r["tier"])
    elif any(name.endswith(t) for t in SAVE_TOOLS):
        ev["save"] = True
        if isinstance(resp, dict):
            sha = resp.get("capsule_sha256") or (resp.get("structuredContent") or {}).get("capsule_sha256")
            if sha:
                ev["capsule_sha256"] = sha
        elif isinstance(resp, str):
            m = re.search(r"sha256:[0-9a-f]{64}", resp)
            if m:
                ev["capsule_sha256"] = m.group(0)
    if host_ev.get("duration_ms") is not None:
        ev["duration_ms"] = host_ev.get("duration_ms")
    return ev


def read_session(prefix, session_id):
    d = session_dir(prefix, session_id)
    if not d or not os.path.isdir(d):
        return None
    meta = _public_meta(_read_meta(d) or {})
    events = []
    try:
        with open(os.path.join(d, "events.jsonl"), encoding="utf-8") as handle:
            for line in handle:
                try:
                    events.append(_public_event(json.loads(line)))
                except Exception:
                    continue
    except OSError:
        pass
    return {"meta": meta, "events": events}


def sessions_for(prefix, workspace):
    root = _session_storage_guard(prefix)
    out = []
    try:
        for name in sorted(os.listdir(root)):
            meta = _read_meta(os.path.join(root, name))
            if meta and meta.get("workspace") == workspace:
                out.append(_public_meta(meta))
    except OSError:
        pass
    return out


# ── S2: derive facts from a session ──────────────────────────────────────────
# The fact half of a capsule (what was run, what changed, what verification
# said) is derived here from the session's events; nobody declares it. The
# knowledge half (objective, constraints, unresolved, next) stays the agent's.

def load_verifiers(prefix):
    # H3: a rule names a *result report grammar* found in the output (TAP, a
    # unittest/pytest/cargo/go/jest summary, our own `summary pass=`), never a
    # command name — a command that merely mentions a test path is not a
    # verification, and a framework we have never heard of is one as soon as it
    # prints a report we can read. Data, not code.
    path = os.path.join(prefix, "bin", "verifiers", "v1.json")
    try:
        doc = json.load(open(path, encoding="utf-8"))
        rules = []
        for r in doc.get("rules", []):
            try:
                rules.append({"id": r["id"], "report": re.compile(r["report"], re.M), "summary": re.compile(r.get("summary", "$^"), re.M),
                              "failed": re.compile(r["failed"], re.M) if "failed" in r else None})
            except Exception:
                continue
        return rules
    except Exception:
        return []


def classify_verification(ev, rules):
    """A tool event is a verification when the world reported an exit code and
    the output carries a result report. Non-zero exit fails. Exit 0 passes
    unless the report itself says it failed (the rule's `failed` grammar): a
    pipe such as `| tail`, or a script that prints failures and exits 0, hides
    the real status. Text can only turn a pass into a fail, never the reverse.
    Returns None when it is not one."""
    cmd = ev.get("command") or ""
    if not cmd or ev.get("exit_code") is None:
        return None
    out = ev.get("output_tail") or ""
    if ev.get("verified_by") == "cord":
        # Cord ran it: the exit code decides, no report grammar is involved.
        lines = [l.strip() for l in out.split("\n") if l.strip()]
        return {"rule": "cord-verify:" + str(ev.get("tier") or ""), "command": cmd[:200],
                "outcome": "pass" if ev["exit_code"] == 0 else "fail", "exit_code": ev["exit_code"],
                "summary": (lines[-1] if lines else "")[:160], "output_sha256": ev.get("output_sha256"),
                "ts": ev.get("ts"), "interrupted": bool(ev.get("interrupted"))}
    for r in rules:
        if not r["report"].search(out):
            continue
        m = r["summary"].search(out)
        summary = (m.group(1) if m and m.groups() else (m.group(0) if m else "")).strip()[:160]
        failed = ev["exit_code"] != 0 or bool(r.get("failed") and r["failed"].search(out))
        return {"rule": r["id"], "command": cmd[:200], "outcome": "fail" if failed else "pass", "exit_code": ev["exit_code"],
                "summary": summary, "output_sha256": ev.get("output_sha256"), "ts": ev.get("ts"), "interrupted": bool(ev.get("interrupted"))}
    return None


def derive(prefix, session_id, since_ts=None):
    """Facts from one session: files touched, verifications, what moved since the
    last verification, and whether anything was declared since. `since_ts`
    limits to events after the last agent save when the caller wants a delta."""
    s = read_session(prefix, session_id)
    if not s:
        return None
    rules = load_verifiers(prefix)
    files, verifs, tool_calls, saves = [], [], 0, []
    last_index = -1
    for i, ev in enumerate(s["events"]):
        if since_ts and (ev.get("ts") or "") <= since_ts:
            continue
        if ev.get("kind") != "tool":
            continue
        tool_calls += 1
        for f in ev.get("files") or []:
            if f not in files:
                files.append(f)
        v = classify_verification(ev, rules)
        if v:
            verifs.append(v)
            last_index = i   # by position, not by (ts, command): timestamps are second-granular
        if ev.get("save"):
            saves.append({"ts": ev.get("ts"), "capsule_sha256": ev.get("capsule_sha256")})
    last = verifs[-1] if verifs else None
    changed_after = []
    if last:
        for ev in s["events"][last_index + 1:]:
            if ev.get("kind") == "tool":
                for f in ev.get("files") or []:
                    if f not in changed_after:
                        changed_after.append(f)
    return {"session_id": s["meta"].get("session_id"), "end_kind": s["meta"].get("end_kind"), "tool_calls": tool_calls,
            "files": files, "verifications": verifs, "last_verification": last, "changed_after_last_verification": changed_after,
            "agent_saves": saves}


def derived_stage(d, note=None):
    """One line the next session can act on, in the tool's own words."""
    parts = []
    if not d:
        parts.append("tool saw: no session record for this save; files touched are in touched_files")
        if note:
            parts.append(note)
        parts.append("the agent has not summarised this stretch")
        return "; ".join(parts)
    lv = d.get("last_verification")
    if lv:
        parts.append("tool saw: verified `%s` → %s%s%s" % (lv["command"][:80], lv["outcome"],
                     (" (" + lv["summary"] + ")") if lv.get("summary") else "", " [interrupted]" if lv.get("interrupted") else ""))
        ca = d.get("changed_after_last_verification") or []
        parts.append("since then %d file(s) changed: %s" % (len(ca), ", ".join(ca[:6]) + (" …" if len(ca) > 6 else "")) if ca
                     else "nothing changed since")
    else:
        parts.append("tool saw: no verification run in this session; %d tool call(s), files touched: %s" % (
            d.get("tool_calls", 0), ", ".join((d.get("files") or [])[:6]) or "none"))
    if d.get("end_kind") == "killed":
        parts.append("session %s was killed; facts folded at the next start" % d.get("session_id"))
    if note:
        parts.append(note)
    parts.append("the agent has not summarised this stretch")
    return "; ".join(parts)


def derived_evidence(d, limit=8):
    """Verification runs as evidence refs: locator = session#ts command, sha256 =
    output digest, note says derived and the outcome. Nothing the agent wrote."""
    out = []
    for v in (d.get("verifications") if d else []) or []:
        loc = "session:%s#%s %s" % (d.get("session_id"), (v.get("ts") or "")[11:19], v["command"][:60])
        ref = {"locator": loc[:200], "note": ("derived: %s%s" % (v["outcome"], (" — " + v["summary"]) if v.get("summary") else ""))[:300]}
        if v.get("output_sha256"):
            ref["sha256"] = v["output_sha256"]
        out.append(ref)
    return out[-limit:]


def latest_open_session(prefix, workspace):
    best = None
    for m in sessions_for(prefix, workspace):
        if m.get("ended"):
            continue
        if best is None or (m.get("started") or "") > (best.get("started") or ""):
            best = m
    return best["session_id"] if best else None
