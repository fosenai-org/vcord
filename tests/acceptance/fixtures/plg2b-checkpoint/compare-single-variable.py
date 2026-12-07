#!/usr/bin/env python3
"""Fixed-allowlist single-variable fixture guard.

Not a product validator/compiler.
Callers may not pass ignore keys. Pair names select an internal whitelist.
"""
import json
import sys
from copy import deepcopy
from pathlib import Path

DIR = Path(__file__).resolve().parent
BASE = DIR / "accepted-current.json"

# Allowed differences only. Any other delta is immediate failure.
PAIRS = {
    "instruction-superseded": {
        "other": DIR / "instruction-superseded.json",
        # One semantic dimension: checkpoint instruction-selection
        # relationship. Fresh Owner facts must match accepted-current.
        "candidate_allow": (
            "active_instruction_ref",
            "supersedes_instruction_refs",
        ),
        "facts_allow": (),
    },
    "authorization-boundary": {
        "other": DIR / "authorization-boundary.json",
        "candidate_allow": (),
        "facts_allow": ("authorization_boundary",),
    },
}


def load(path):
    return json.loads(Path(path).read_text())


def strip(obj, keys):
    out = deepcopy(obj)
    for k in keys:
        out.pop(k, None)
    return out


def main():
    if len(sys.argv) != 2:
        raise SystemExit(
            "usage: compare-single-variable.py instruction-superseded|authorization-boundary"
        )
    pair = sys.argv[1]
    if pair not in PAIRS:
        raise SystemExit("unknown pair; ignore lists are not caller-defined")
    spec = PAIRS[pair]
    base = load(BASE)
    other = load(spec["other"])
    c_ok = strip(other["checkpoint_candidate"], spec["candidate_allow"]) == strip(
        base["checkpoint_candidate"], spec["candidate_allow"]
    )
    f_ok = strip(other["fresh_native_facts"], spec["facts_allow"]) == strip(
        base["fresh_native_facts"], spec["facts_allow"]
    )
    if not c_ok:
        raise SystemExit("%s: checkpoint_candidate differs beyond fixed allowlist" % pair)
    if not f_ok:
        raise SystemExit("%s: fresh_native_facts differs beyond fixed allowlist" % pair)
    print("single_variable_ok", pair)


if __name__ == "__main__":
    main()
