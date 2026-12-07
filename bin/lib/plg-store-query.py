"""Management transport only. Native owns store selection and byte validation."""
import json
import os
import subprocess
import tempfile


class StoreError(RuntimeError):
    pass


def query(prefix, operation, **fields):
    bootstrap = os.path.join(prefix, "bin", "cord-plg-bootstrap")
    if (not os.path.isfile(bootstrap) or os.path.islink(bootstrap)
            or not os.access(bootstrap, os.X_OK)
            or not os.path.isfile(bootstrap + ".sha256")
            or os.path.islink(bootstrap + ".sha256")):
        raise StoreError("native_bootstrap_unavailable")
    request = json.dumps(dict(fields, operation=operation)).encode()
    try:
        # Spool the bounded inventory reply instead of an unbounded pipe buffer.
        with tempfile.TemporaryFile() as reply:
            proc = subprocess.run([bootstrap, "memory_store", "1", "0", prefix, "--",
                                   "--prefix", prefix, "--mode", "json", "store-query"],
                                  input=request, stdout=reply, stderr=subprocess.DEVNULL,
                                  timeout=30)
            if reply.tell() > 300 * 1024 * 1024:
                raise StoreError("native_store_reply_limit")
            reply.seek(0)
            value = json.load(reply)
        if (not isinstance(value, dict) or proc.returncode or value.get("result") != "pass"
                or value.get("operation") != operation or value.get("read_only") is not True):
            raise StoreError(value.get("reason", "native_store_query_failed")
                             if isinstance(value, dict) else "native_store_reply_invalid")
        if operation == "inventory" and value.get("scope") != fields.get("scope", "full"):
            raise StoreError("native_store_scope_mismatch")
        return value
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        raise StoreError("native_store_unavailable") from error


def require(prefix, operation, command, **fields):
    """CLI failure projection; never replace a failed native read with Python."""
    try:
        return query(prefix, operation, **fields)
    except StoreError as error:
        print(json.dumps({"command": command, "result": "failed", "reason": str(error)}))
        raise SystemExit(1)
