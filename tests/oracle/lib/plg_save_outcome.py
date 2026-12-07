"""Best-effort save refusal telemetry. Never a publication or decision authority."""
import json
import os
import stat
import sys
import time

# Only fixed categories cross into exports; never raw exception/field/path text.
REASONS = frozenset("""
fields_json_invalid fields_unknown_key field_invalid field_unknown_needs_reason
duplicate_json_key evidence_required index_out_of_range unresolved_item_not_found
summary_too_large workflow_phase_needs_fields protected_handoff_active
protected_handoff_unverifiable checkpoint_store_unix_permission_denied
checkpoint_storage_permission_denied checkpoint_storage_unavailable
checkpoint_storage_unavailable_or_invalid workspace_checkpoint_invalid
prefix_unavailable prefix_not_canonical nothing_to_save phase_invalid
""".split())
ORIGINS = frozenset("""
memory_save memory_save_merge mcp_save mcp_save_merge checkpoint_create agent
auto_save hook_auto_save memory_close memory_revoke mcp_revoke ui_close ui_revoke ui_phase
""".split())
CERTAIN = frozenset("""
fields_json_invalid fields_unknown_key field_invalid field_unknown_needs_reason
duplicate_json_key evidence_required index_out_of_range unresolved_item_not_found
summary_too_large workflow_phase_needs_fields protected_handoff_active
protected_handoff_unverifiable checkpoint_store_unix_permission_denied
nothing_to_save phase_invalid
""".split())


def record_refusal(prefix, origin, reason):
    """No return value, output, or exception may replace the original refusal."""
    try:
        category = str(reason).split(":", 1)[0]
        rec = {"kind": "refusal" if category in CERTAIN else "save_error", "save_outcome_version": 1,
               "origin": origin if origin in ORIGINS else "other",
               "reason": category if category in REASONS else "other",
               "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        # A refusal is not authorization to create a prefix or follow links.
        if (not os.path.isabs(prefix) or os.path.realpath(prefix) != os.path.abspath(prefix)
                or os.path.islink(prefix) or not os.path.isdir(prefix)):
            return
        pfd = os.open(prefix, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            # Same fixed installer marker as checkpoint admission; read it via
            # the pinned prefix fd, without following an owner symlink/FIFO.
            fd = os.open("owner", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=pfd)
            with os.fdopen(fd, "rb") as owner:
                if not stat.S_ISREG(os.fstat(owner.fileno()).st_mode):
                    return
                raw = owner.read(65537)
            if len(raw) > 65536 or not {"kind=cord-plg-prefix", "installer=cord-plg-plg-0"} <= set(raw.decode("utf-8").splitlines()):
                return
            try:
                os.mkdir("ledger", 0o700, dir_fd=pfd)
            except FileExistsError:
                pass
            dfd = os.open("ledger", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=pfd)
            try:
                fd = os.open("projections.jsonl", os.O_WRONLY | os.O_APPEND | os.O_CREAT |
                             os.O_NOFOLLOW | os.O_NONBLOCK, 0o600, dir_fd=dfd)
                try:
                    if stat.S_ISREG(os.fstat(fd).st_mode):
                        os.write(fd, (json.dumps(rec, separators=(",", ":")) + "\n").encode())
                finally:
                    os.close(fd)
            finally:
                os.close(dfd)
        finally:
            os.close(pfd)
    except Exception:
        pass


if __name__ == "__main__":
    try:
        prefix, origin, reason = sys.argv[1:4]
        if reason == "--response-json":
            with open(sys.argv[4], encoding="utf-8") as f:
                reason = json.load(f).get("reason", "other")
        record_refusal(prefix, origin, reason)
    except Exception:
        pass
