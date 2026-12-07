#!/usr/bin/env python3
"""Private, exact-store health probe for Cord PLG checkpoints.

Only local filesystem facts are emitted here. The invoking host is the sole
authority for sandbox denial, so a child environment marker or stderr string
can never create that conclusion.
"""

import errno
import json
import os
import stat
import sys
import uuid

UNAVAILABLE = "checkpoint_storage_unavailable_or_invalid"
UNIX_DENIED = "checkpoint_store_unix_permission_denied"


class ProbeFailure(Exception):
    def __init__(self, reason, *, read="failed", residue="none"):
        self.reason = reason
        self.read = read
        self.residue = residue


def result(scope, *, read, write, probe, reason, cleanup):
    return {
        "checkpoint_store_read_ready": read,
        "checkpoint_store_write_ready": write,
        "checkpoint_store_write_probe": probe,
        "checkpoint_store_probe_result": probe,
        "checkpoint_store_probe_reason": reason,
        "checkpoint_store_scope": scope,
        "checkpoint_store_cleanup": cleanup,
        "host_sandbox_permission_required": "not_available",
    }


def local_reason(store_stat, exc):
    # Without an ACL API, only missing owner write/search permission for the
    # current owner is decisive. Other EACCES/EPERM prove access denial, not
    # whether a sandbox, ACL, or another OS policy caused it.
    mode = stat.S_IMODE(store_stat.st_mode)
    if (exc.errno in (errno.EACCES, errno.EPERM)
            and store_stat.st_uid == os.geteuid()
            and (mode & 0o300) != 0o300):
        return UNIX_DENIED
    if exc.errno in (errno.EACCES, errno.EPERM):
        return "checkpoint_storage_permission_denied"
    return UNAVAILABLE


def open_verified_dir(store):
    """Return a verified fd or fail closed if lstat/open observes a swap."""
    try:
        before = os.lstat(store)
    except OSError as exc:
        raise ProbeFailure(UNAVAILABLE) from exc
    if stat.S_ISLNK(before.st_mode) or not stat.S_ISDIR(before.st_mode):
        raise ProbeFailure(UNAVAILABLE)
    if os.path.realpath(store) != store:
        raise ProbeFailure(UNAVAILABLE)
    flags = os.O_RDONLY
    if hasattr(os, "O_DIRECTORY"):
        flags |= os.O_DIRECTORY
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        fd = os.open(store, flags)
    except OSError as exc:
        raise ProbeFailure(local_reason(before, exc)) from exc
    try:
        opened = os.fstat(fd)
        if (not stat.S_ISDIR(opened.st_mode)
                or opened.st_dev != before.st_dev
                or opened.st_ino != before.st_ino):
            raise ProbeFailure(UNAVAILABLE)
        return fd, opened
    except BaseException:
        os.close(fd)
        raise


def write_all(fd, payload):
    view = memoryview(payload)
    while view:
        count = os.write(fd, view)
        if count <= 0:
            raise OSError(errno.EIO, "short checkpoint probe write")
        view = view[count:]


def probe_store(store):
    scope = os.path.abspath(store)
    try:
        dirfd, store_stat = open_verified_dir(scope)
    except ProbeFailure as failure:
        return result(scope, read=failure.read, write="failed", probe="failed",
                      reason=failure.reason, cleanup=failure.residue)

    first = ".plg-probe-%s.tmp" % uuid.uuid4().hex
    second = first + ".ready"
    active = None
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        fd = os.open(first, flags, 0o600, dir_fd=dirfd)
        active = first
        try:
            write_all(fd, b"cord-plg-checkpoint-store-probe/v1\n")
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(first, second, src_dir_fd=dirfd, dst_dir_fd=dirfd)
        active = second
        os.fsync(dirfd)
        os.unlink(second, dir_fd=dirfd)
        active = None
        os.fsync(dirfd)
    except OSError as exc:
        residue = "none"
        if active is not None:
            try:
                os.unlink(active, dir_fd=dirfd)
                active = None
                os.fsync(dirfd)
            except OSError:
                # OS-denied cleanup leaves exact residue; never claim clean.
                residue = active
        return result(scope, read="pass", write="failed", probe="failed",
                      reason=local_reason(store_stat, exc), cleanup=residue)
    finally:
        os.close(dirfd)
    return result(scope, read="pass", write="pass", probe="pass",
                  reason="checkpoint_store_write_probe_passed", cleanup="clean")


def main(argv):
    if len(argv) != 2:
        raise SystemExit("usage: plg-checkpoint-store-probe.py STORE")
    print(json.dumps(probe_store(argv[1]), sort_keys=True, separators=(",", ":")))


if __name__ == "__main__":
    main(sys.argv)
