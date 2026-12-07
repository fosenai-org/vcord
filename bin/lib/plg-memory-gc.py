#!/usr/bin/env python3
"""Read-only graph presentation; the native store owns the physical inventory."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("plg_store_query", Path(__file__).with_name("plg-store-query.py"))
store = importlib.util.module_from_spec(spec)
spec.loader.exec_module(store)
Incomplete = store.StoreError


def digest(raw):
    return "sha256:" + hashlib.sha256(raw).hexdigest()


class Scan:
    def __init__(self, prefix):
        self.prefix = prefix

    def inventory(self):
        observed = store.query(self.prefix, "inventory")
        self.edges = {sha: set(edges) for sha, edges in observed["edges"].items()}
        self.roots = set(observed["roots"])
        self.held = set(observed["held"])
        self.sessions = observed["sessions"]
        self.total = observed["bytes_observed"]
        self.files = observed["files_observed"]
        return self.report()

    def closure(self, roots):
        found = set()
        todo = list(roots)
        while todo:
            sha = todo.pop()
            if sha not in found:
                found.add(sha)
                todo.extend(self.edges[sha] - found)
        return found

    def report(self):
        active = self.closure(self.roots)
        retained = self.closure(self.held) - active
        other = set(self.edges) - active - retained
        return {"result": "pass", "observation": "structural_reachability_only",
                "active_reachable": sorted(active), "retained_reachable": sorted(retained),
                "unreferenced_observed": sorted(other), "sessions": self.sessions,
                "scanned_bytes": self.total, "scanned_files": self.files,
                "limitations": ["not_runtime_validation", "not_atomic_snapshot",
                                "external_references_and_ledger_not_resolved",
                                "unreferenced_does_not_mean_reclaimable"]}


def main():
    prefix, mode = sys.argv[1:]
    common = {"command": "memory_gc", "dry_run": True, "apply_supported": False,
              "reclaimed_bytes": 0, "raw_events_preserved": True}
    try:
        result = Scan(prefix).inventory()
    except (Incomplete, OSError, ValueError, TypeError, AttributeError, RuntimeError) as exc:
        reason = str(exc) if isinstance(exc, Incomplete) else "inventory_unreadable"
        result = {"result": "inconclusive", "reason": reason,
                  "next": "preserve all files; inspect references before maintenance"}
    result = dict(common, **result)
    if mode == "json":
        print(json.dumps(result, ensure_ascii=False, separators=(",", ":")))
    elif result["result"] == "pass":
        print("memory gc (read-only): active %d, retained %d, unreferenced observed %d" %
              tuple(len(result[k]) for k in ("active_reachable", "retained_reachable", "unreferenced_observed")))
        print("No files changed. Not a deletion plan; --apply is unavailable.")
    else:
        print("memory gc: inconclusive (%s); preserve all files" % result["reason"])
    return 0 if result["result"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
