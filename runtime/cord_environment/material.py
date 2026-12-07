"""Read bound material without workshop/export dependencies."""
import hashlib
from pathlib import Path
from .round_identity import _read

def digest(raw):
    return "sha256:" + hashlib.sha256(raw).hexdigest()

def material(root, name, expected, start=None, end=None):
    root, relative = Path(root).resolve(), Path(name)
    path = root / relative
    if relative.is_absolute() or ".." in relative.parts or path.resolve() != path:
        raise ValueError("unsafe material path")
    raw, _ = _read(path, root)
    if start is not None and (type(start) is not int or type(end) is not int or not 0 <= start < end <= len(raw)):
        raise ValueError("invalid transcript span")
    raw = raw[start:end]
    if digest(raw) != expected:
        raise ValueError("material digest mismatch: " + name)
    return raw
