"""Observe Claude session identity for one round; never infer usage or task state."""
import hashlib
import json
import os
from pathlib import Path
import stat


def _files(home):
    return sorted((Path(home) / ".claude/projects").glob("*/*.jsonl"))


def _read(path, home):
    path.resolve().relative_to(Path(home).resolve())
    before = path.lstat()
    if not stat.S_ISREG(before.st_mode):
        raise ValueError("transcript must be a regular file")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as handle:
        opened = os.fstat(handle.fileno())
        if not stat.S_ISREG(opened.st_mode) or (before.st_dev, before.st_ino) != (opened.st_dev, opened.st_ino):
            raise ValueError("transcript replaced before reading")
        data = handle.read()
        after = os.fstat(handle.fileno())
    if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
        raise ValueError("transcript changed while reading")
    current = path.lstat()
    if not stat.S_ISREG(current.st_mode) or (current.st_dev, current.st_ino) != (after.st_dev, after.st_ino):
        raise ValueError("transcript replaced while reading")
    return data, (after.st_dev, after.st_ino)


def _digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def begin(home):
    """Fence existing bytes, including a final incomplete line from an older round."""
    cursor = {"files": {}, "errors": []}
    for path in _files(home):
        key = str(path.relative_to(home))
        try:
            data, identity = _read(path, home)
            cursor["files"][key] = {"identity": identity, "offset": len(data),
                                    "sha256": _digest(data), "partial": bool(data and not data.endswith(b"\n"))}
        except (OSError, ValueError) as exc:
            cursor["errors"].append(f"{key}: {exc}")
    return cursor


def resolve(home, cursor, reply):
    """Read only complete new main-session records; return uncertainty explicitly."""
    home = Path(home)
    spans, candidates, errors, seen = [], set(), list(cursor["errors"]), set()
    for path in _files(home):
        key = str(path.relative_to(home))
        seen.add(key)
        old = cursor["files"].get(key)
        try:
            data, identity = _read(path, home)
            start = old["offset"] if old else 0
            if old and (tuple(old["identity"]) != identity or len(data) < start or _digest(data[:start]) != old["sha256"]):
                raise ValueError("transcript replaced, truncated or prior bytes changed")
            if old and old["partial"]:
                newline = data.find(b"\n", start)
                start = newline + 1 if newline >= 0 else len(data)
            end = data.rfind(b"\n") + 1
            for line in data[start:end].split(b"\n")[:-1]:
                raw = line + b"\n"
                offset, start = start, start + len(raw)
                if not raw.strip():
                    continue
                row = json.loads(raw)
                if not isinstance(row, dict):
                    raise ValueError("non-object transcript record")
                if (path.name.startswith("agent-") or row.get("isSidechain") or row.get("is_sidechain")
                        or row.get("agentId") or row.get("parentSessionId")
                        or row.get("type") not in {"user", "assistant", "system", "queue-operation"}):
                    continue
                sid = row.get("sessionId") or row.get("session_id")
                if not isinstance(sid, str) or not sid.strip():
                    continue
                candidates.add(sid)
                spans.append({"path": key, "start": offset, "end": start, "sha256": _digest(raw)})
        except (OSError, ValueError) as exc:
            errors.append(f"{key}: {exc}")
    errors += [f"{key}: transcript disappeared" for key in cursor["files"] if key not in seen]
    reply_id = reply.get("session_id") if isinstance(reply, dict) else None
    if reply_id is not None and (not isinstance(reply_id, str) or not reply_id.strip()):
        errors.append("invalid reply session_id")
        reply_id = None
    session, reason = None, "no_session_evidence"
    if errors:
        reason = "unsafe_transcript"
    elif len(candidates) > 1:
        reason = "multiple_transcript_sessions"
    elif reply_id and candidates and reply_id not in candidates:
        reason = "reply_transcript_conflict"
    elif candidates:
        session = next(iter(candidates))
        reason = "reply_and_transcript" if reply_id else "transcript_only"
    elif reply_id:
        session, reason = reply_id, "reply_only_no_transcript"
    return {"session": session, "session_reason": reason, "transcript_spans": spans,
            "reply_candidates": [reply_id] if reply_id else [],
            "transcript_candidates": sorted(candidates), "identity_errors": errors}
