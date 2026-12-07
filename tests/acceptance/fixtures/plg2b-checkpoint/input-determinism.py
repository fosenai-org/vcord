#!/usr/bin/env python3
"""Fail if the same compiler input pair has two expected outputs.

Fingerprint is SHA-256 of canonical JSON for
checkpoint_candidate + fresh_native_facts only.
Does not implement Binding/Git/CallId/authorization decisions.
"""
import hashlib
import json
import sys
from pathlib import Path


def canon(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def fingerprint(candidate, facts):
    raw = canon({"checkpoint_candidate": candidate, "fresh_native_facts": facts})
    return hashlib.sha256(raw.encode()).hexdigest(), raw


def main():
    if len(sys.argv) < 2:
        raise SystemExit("usage: input-determinism.py FIXTURE.json ...")
    by_fp = {}
    for path in sys.argv[1:]:
        p = Path(path)
        obj = json.loads(p.read_text())
        fp, _ = fingerprint(obj["checkpoint_candidate"], obj["fresh_native_facts"])
        expected = (obj["expected_disposition"], obj["expected_reason_class"])
        rec = by_fp.setdefault(fp, [])
        rec.append((p.name, expected))
    conflicts = []
    for fp, recs in sorted(by_fp.items()):
        outcomes = {e for _, e in recs}
        if len(outcomes) > 1:
            names = ",".join(n for n, _ in recs)
            conflicts.append("%s %s" % (fp, names))
            print("conflict %s" % names, file=sys.stderr)
            for name, expected in recs:
                print("  %s -> %s / %s" % (name, expected[0], expected[1]), file=sys.stderr)
    if conflicts:
        raise SystemExit("input-determinism failed")
    print("ok  input-determinism %s fingerprints" % len(by_fp))


if __name__ == "__main__":
    main()
