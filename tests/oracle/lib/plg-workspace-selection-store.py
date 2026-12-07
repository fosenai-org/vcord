"""Private storage mechanics for workspace-scoped PLG navigation."""

import contextlib
import fcntl
import itertools
import os
import stat

SCOPE_VERSION = "v1"
MAX_SCOPE_SCAN_ENTRIES = 4096
MAX_SCOPE_SCAN_BYTES = 129 * 16 * 1024 * 1024
MAX_POINTER_BYTES = 16 * 1024
MAX_CAPSULE_BYTES = 16 * 1024 * 1024


class CapsuleReadError(Exception):
    """A fail-closed locator error that shell callers can map to their exit API."""

    def __init__(self, reason):
        self.reason = reason
        super().__init__(reason)


class _VerifiedReadLocator(dict):
    """Authority fields plus the physical path used for this verified read."""


def _verified_read_locator(locator, physical_path):
    verified = _VerifiedReadLocator(locator)
    verified.physical_path = physical_path
    return verified


def _verified_read_path(locator):
    return getattr(locator, "physical_path", locator["capsule_path"])


def _physical_locator_for_output(locator):
    result = dict(locator)
    result["capsule_path"] = _verified_read_path(locator)
    return result


def _capsule_read_exists(path):
    try:
        os.lstat(path)
        return True
    except FileNotFoundError:
        return False
    except NotADirectoryError as error:
        raise CapsuleReadError("directory_untrusted") from error
    except OSError as error:
        raise CapsuleReadError("checkpoint_storage_unavailable") from error


def _capsule_read_dir(path, mode=0o700):
    try:
        info = os.lstat(path)
    except FileNotFoundError as error:
        raise CapsuleReadError("directory_unavailable") from error
    except NotADirectoryError as error:
        raise CapsuleReadError("directory_untrusted") from error
    except OSError as error:
        raise CapsuleReadError("checkpoint_storage_unavailable") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise CapsuleReadError("directory_untrusted")
    if stat.S_IMODE(info.st_mode) != mode:
        raise CapsuleReadError("directory_mode")
    if os.path.realpath(path) != os.path.abspath(path):
        raise CapsuleReadError("directory_untrusted")


def _capsule_read_file(path, mode=0o600):
    try:
        info = os.lstat(path)
    except FileNotFoundError as error:
        raise CapsuleReadError("file_unavailable") from error
    except NotADirectoryError as error:
        raise CapsuleReadError("directory_untrusted") from error
    except OSError as error:
        raise CapsuleReadError("checkpoint_storage_unavailable") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise CapsuleReadError("file_untrusted")
    if stat.S_IMODE(info.st_mode) != mode:
        raise CapsuleReadError("file_mode")
    if os.path.realpath(path) != os.path.abspath(path):
        raise CapsuleReadError("file_not_canonical")


def _capsule_read_contained_file(root, path):
    """Validate every directory component, not only the terminal file."""
    current = os.path.dirname(os.path.abspath(path))
    while current != root:
        _capsule_read_dir(current)
        parent = os.path.dirname(current)
        if parent == current:
            raise CapsuleReadError("capsule_locator_invalid")
        current = parent
    _capsule_read_file(path)


def resolve_capsule_read_path(root, authority_path, digest,
                              invalid_reason="capsule_locator_invalid"):
    """Resolve one exact content-addressed capsule locator for reading.

    The pointer's loose locator remains authoritative.  Its exact archive twin
    is eligible only after the complete loose entry has disappeared; a damaged
    or partial loose entry fails closed instead of being hidden by the archive.
    """
    if (
        not isinstance(digest, str)
        or len(digest) != 71
        or not digest.startswith("sha256:")
        or any(char not in "0123456789abcdef" for char in digest[7:])
    ):
        raise CapsuleReadError(invalid_reason)
    if not isinstance(authority_path, str):
        raise CapsuleReadError(invalid_reason)

    root = os.path.abspath(root)
    _capsule_read_dir(root)
    try:
        contained = os.path.commonpath((root, os.path.abspath(authority_path))) == root
    except ValueError:
        contained = False
    if not contained:
        raise CapsuleReadError(invalid_reason)
    if _capsule_read_exists(authority_path):
        _capsule_read_contained_file(root, authority_path)
        return authority_path

    name = digest[7:]
    loose_entry = os.path.join(root, name)
    loose = os.path.join(loose_entry, "capsule.json")
    if authority_path != loose:
        raise CapsuleReadError(invalid_reason)
    if _capsule_read_exists(loose_entry):
        _capsule_read_dir(loose_entry)
        _capsule_read_file(loose)
        return loose

    archive = os.path.join(root, "archive")
    archived_entry = os.path.join(archive, name)
    archived = os.path.join(archived_entry, "capsule.json")
    if not _capsule_read_exists(archive):
        raise CapsuleReadError("file_unavailable")
    _capsule_read_dir(archive)
    if not _capsule_read_exists(archived_entry):
        raise CapsuleReadError("file_unavailable")
    _capsule_read_dir(archived_entry)
    if not _capsule_read_exists(archived):
        raise CapsuleReadError("file_unavailable")
    _capsule_read_file(archived)
    return archived


def _scope_digest(identity):
    raw = json.dumps(
        stable_identity(identity), sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()


def _scope_active_path(root, identity, create=False):
    selections = os.path.join(root, "selections")
    version = os.path.join(selections, SCOPE_VERSION)
    entry = os.path.join(version, _scope_digest(identity))
    if create:
        ensure_private_dir(selections)
        ensure_private_dir(version)
        ensure_private_dir(entry)
    else:
        for path in (selections, version, entry):
            if os.path.lexists(path):
                strict_dir(path, 0o700)
            else:
                break
    return os.path.join(entry, "active.json")


def _legacy_active_path(root):
    return os.path.join(root, "active.json")


def _scoped_active_paths(root):
    selections = os.path.join(root, "selections")
    version = os.path.join(selections, SCOPE_VERSION)
    if not os.path.lexists(selections):
        return []
    strict_dir(selections, 0o700)
    if not os.path.lexists(version):
        return []
    strict_dir(version, 0o700)
    try:
        with os.scandir(version) as entries:
            bounded = list(itertools.islice(entries, MAX_SCOPE_SCAN_ENTRIES + 1))
    except OSError:
        fail("checkpoint_storage_unavailable")
    if len(bounded) > MAX_SCOPE_SCAN_ENTRIES:
        fail("selection_scope_scan_too_large")
    names = sorted(entry.name for entry in bounded)
    paths = []
    for name in names:
        if len(name) != 64 or any(c not in "0123456789abcdef" for c in name):
            fail("scoped_pointer_identity_mismatch")
        entry = os.path.join(version, name)
        strict_dir(entry, 0o700)
        active = os.path.join(entry, "active.json")
        if os.path.lexists(active):
            paths.append((name, active))
    return paths


def _pointer_raw(pointer):
    return (json.dumps(pointer, sort_keys=True, separators=(",", ":")) + "\n").encode()


def _atomic_replace(path, raw, replace_state=None):
    directory = os.path.dirname(path)
    fd, tmp = tempfile.mkstemp(prefix=".active.", dir=directory)
    os.close(fd)
    os.unlink(tmp)
    try:
        write_exclusive(tmp, raw)
        os.replace(tmp, path)
        if replace_state is not None:
            replace_state["completed"] = True
        os.chmod(path, 0o600)
        directory_fd = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
    finally:
        if os.path.lexists(tmp):
            os.unlink(tmp)


def _captured_file(path):
    if not os.path.lexists(path):
        return None
    try:
        info = os.lstat(path)
    except OSError:
        fail("checkpoint_storage_unavailable")
    if (
        stat.S_ISLNK(info.st_mode)
        or not stat.S_ISREG(info.st_mode)
        or stat.S_IMODE(info.st_mode) != 0o600
        or os.path.realpath(path) != os.path.abspath(path)
    ):
        fail("checkpoint_storage_unavailable")
    return open(path, "rb").read()


def _restore_file(path, captured):
    if captured is None:
        if os.path.lexists(path):
            os.unlink(path)
        return
    _atomic_replace(path, captured)


@contextlib.contextmanager
def _selection_write_lock(root):
    path = os.path.join(root, ".selection-scope-v1.lock")
    flags = os.O_RDWR | os.O_CREAT
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    descriptor = os.open(path, flags, 0o600)
    try:
        os.fchmod(descriptor, 0o600)
        strict_file(path, 0o600)
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        yield
    finally:
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        os.close(descriptor)


def _write_pointer(root, identity, pointer):
    raw = _pointer_raw(pointer)
    scope_dir = os.path.join(root, "selections", SCOPE_VERSION, _scope_digest(identity))
    directory_chain = [
        os.path.join(root, "selections"),
        os.path.join(root, "selections", SCOPE_VERSION),
        scope_dir,
    ]
    created_directories = [path for path in directory_chain if not os.path.lexists(path)]
    scoped = _scope_active_path(root, identity, create=True)
    legacy = _legacy_active_path(root)
    scoped_before = _captured_file(scoped)
    legacy_before = _captured_file(legacy)
    scoped_replace = {"completed": False}
    legacy_replace = {"completed": False}
    # The pre-scope global pointer is mirrored only while this workspace owns it
    # (absent, or already pointing at this workspace). Another workspace's slot is
    # never overwritten: sticky note per room, last-writer-wins is over.
    mirror_legacy = True
    if os.path.lexists(legacy):
        try:
            _, legacy_obj, _ = _read_pointer_at(root, legacy)
            mirror_legacy = _legacy_belongs_to(legacy_obj, root, identity)
        except BaseException:
            mirror_legacy = False
    try:
        _atomic_replace(scoped, raw, scoped_replace)
        if (
            os.environ.get("CORD_PLG_PRIVATE_TEST_MODE") == "selection-scope-v1"
            and os.environ.get("CORD_PLG_PRIVATE_TEST_FAIL_AFTER_SCOPED") == "1"
        ):
            fail("selection_pointer_publish_interrupted")
        if mirror_legacy:
            _atomic_replace(legacy, raw, legacy_replace)
    except BaseException:
        rollback_error = None
        rollback_targets = (
            (legacy, legacy_before, legacy_replace),
            (scoped, scoped_before, scoped_replace),
        )
        for path, captured, replace_state in rollback_targets:
            try:
                if replace_state["completed"]:
                    _restore_file(path, captured)
                elif _captured_file(path) != captured:
                    fail("selection_pointer_rollback_failed")
            except BaseException as error:
                rollback_error = rollback_error or error
        for path in reversed(created_directories):
            try:
                os.rmdir(path)
            except OSError:
                pass
        if rollback_error is not None:
            fail("selection_pointer_rollback_failed")
        raise
