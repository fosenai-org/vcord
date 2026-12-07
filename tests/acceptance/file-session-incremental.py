#!/usr/bin/env python3
"""Isolated black-box acceptance for incremental *file* sessions.

Example (only after the matching build is ready)::

  python3 -B tests/acceptance/file-session-incremental.py \
    --native /private/tmp/cord-file-session-incremental-target/debug/cord-plg-native \
    --probe /private/tmp/cord-file-session-incremental-target/debug/examples/session-parity \
    --prepare /private/tmp/cord-file-session-incremental-target/debug/examples/prepare-parity

The adapters are separate executables; installed save/hook/audit calls use a
fresh private pack and installed CLI. All faults target disposable prefixes.
"""

import argparse
import concurrent.futures
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
NOW = "2026-09-25T00:00:00Z"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def decoded(proc):
    try:
        return json.loads(proc.stdout)
    except (ValueError, TypeError):
        return None


class Failure(Exception):
    pass


class Runner:
    def __init__(self, args):
        self.args = args
        self.root = Path(tempfile.mkdtemp(prefix="cord-file-session-accept-", dir=args.tmpdir)).resolve()
        self.home = self.root / "home"
        self.home.mkdir()
        (self.home / ".local/bin").mkdir(parents=True)
        self.work = self.root / "work"
        self.work.mkdir()
        self.prefix = self.root / "prefix"
        self.pack = args.pack.resolve() if args.pack else self.root / "pack"
        self.calls = self.root / "calls.jsonl"
        self.rows = []
        self.env = dict(os.environ)
        for key in ("CORD_PLG_PREFIX", "CORD_PLG_PACK_ROOT", "CORD_PLG_NATIVE_COMPAT",
                    "CORD_PLG_SESSION_ID", "PYTHONPATH", "VIRTUAL_ENV"):
            self.env.pop(key, None)
        self.env.update(HOME=str(self.home), CORD_PLG_PREFIX=str(self.prefix),
                        PATH=os.pathsep.join(str(p) for p in
                                             (self.home / ".local/bin", Path("/usr/bin"), Path("/bin"),
                                              Path("/usr/sbin"), Path("/sbin"), Path("/opt/homebrew/bin"))
                                             if p.is_dir()),
                        LC_ALL="C", LANG="C")

    def check(self, name, ok, detail=None, *, fatal=True):
        self.rows.append({"name": name, "result": "pass" if ok else "failed",
                          "detail": detail if not ok else None})
        print(("pass  " if ok else "failed  ") + name, flush=True)
        if not ok and fatal:
            raise Failure(f"{name}: {detail}")

    def run(self, argv, *, data=None, cwd=None, timeout=90):
        argv = [str(x) for x in argv]
        raw = None if data is None else (data if isinstance(data, str) else json.dumps(data, ensure_ascii=False))
        begun = time.monotonic()
        try:
            p = subprocess.run(argv, input=raw, text=True, capture_output=True,
                               cwd=cwd or self.work, env=self.env, timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            self.log({"argv": argv, "timeout": timeout, "elapsed_ms": round((time.monotonic()-begun)*1000, 1)})
            raise Failure(f"timeout: {argv}: {exc}") from exc
        self.log({"argv": argv, "rc": p.returncode, "input_sha256": hashlib.sha256((raw or "").encode()).hexdigest(),
                  "stdout": p.stdout[-1200:], "stderr": p.stderr[-1200:],
                  "elapsed_ms": round((time.monotonic()-begun)*1000, 1)})
        return p

    def log(self, row):
        with self.calls.open("a", encoding="utf-8") as f:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")

    def probe(self, op, sid="main", **kw):
        req = {"op": "session-" + op, "prefix": str(self.prefix), "sid": sid,
               "workspace": str(self.work), "host": "acceptance", "now": NOW, **kw}
        p = self.run([self.args.probe], data=req, timeout=45)
        value = decoded(p)
        self.check("probe_envelope_" + op, p.returncode == 0 and isinstance(value, dict), p.stdout + p.stderr)
        return value

    def prepare(self, op, sid="main"):
        req = {"op": op, "prefix": str(self.prefix), "workspace": str(self.work),
               "sid": sid, "now": NOW}
        p = self.run([self.args.prepare], data=req, timeout=90)
        value = decoded(p)
        self.check("prepare_envelope_" + op, p.returncode == 0 and isinstance(value, dict), p.stdout + p.stderr)
        return value

    def cli(self, *args, data=None):
        return self.run([self.prefix / "bin/cord-plg", "--json", *args], data=data, timeout=90)

    def require_pass(self, label, p):
        doc = decoded(p)
        self.check(label, p.returncode == 0 and isinstance(doc, dict) and doc.get("result") == "pass",
                   {"rc": p.returncode, "out": p.stdout, "err": p.stderr})
        return doc

    def session_dir(self, sid="main"):
        return self.prefix / "sessions" / sid

    def events(self, sid="main"):
        return self.session_dir(sid) / "events.jsonl"

    def meta(self, sid="main"):
        return json.loads((self.session_dir(sid) / "meta.json").read_text())

    def cache(self, sid="main"):
        return json.loads((self.session_dir(sid) / ".validated-v1.json").read_text())["value"]

    def fold(self, sid="main"):
        return json.loads((self.session_dir(sid) / ".file-fold-v1/snapshot.json").read_text())["value"]

    def auto(self, sid="main", good=True):
        p = self.cli("memory", "save", "--auto", "--session", sid)
        if good:
            self.require_pass("installed_auto_" + sid, p)
        else:
            self.check("installed_auto_refuses_" + sid, p.returncode != 0, p.stdout + p.stderr)
        return p

    def hook(self, sub, sid="main", **event):
        payload = {"session_id": sid, "cwd": str(self.work), "hook_event_name":
                   {"session-start": "SessionStart", "post-tool": "PostToolUse", "stop": "Stop"}[sub], **event}
        p = self.run([self.prefix / "bin/cord-plg", "hook", sub], data=payload)
        self.check("installed_hook_" + sub, p.returncode == 0, p.stderr)
        return p

    def setup(self):
        for name in ("native", "probe", "prepare"):
            path = getattr(self.args, name)
            self.check("input_" + name, path.is_file() and os.access(path, os.X_OK), str(path))
        if not self.args.pack:
            p = self.run(["bash", ROOT / "scripts/make-private-pack.sh", "--native",
                          self.args.native, "--out", self.pack], cwd=ROOT, timeout=180)
            self.check("private_pack", p.returncode == 0, p.stdout + p.stderr)
        self.check("pack_install_exists", (self.pack / "install").is_file(), str(self.pack))
        self.run(["git", "init", "-q"])
        self.run(["git", "config", "user.email", "acceptance@example.invalid"])
        self.run(["git", "config", "user.name", "File session acceptance"])
        (self.work / "tracked.txt").write_text("fixture\n")
        self.run(["git", "add", "tracked.txt"])
        p = self.run(["git", "commit", "-qm", "fixture"])
        self.check("fixture_git", p.returncode == 0, p.stderr)
        p = self.run([self.pack / "install", "--json", "--prefix", self.prefix], cwd=self.pack, timeout=180)
        self.require_pass("isolated_file_install", p)
        self.check("file_store_selected", json.loads((self.prefix / "manifest.json").read_text()).get("session_store") != "sqlite-v1")

    def seed(self):
        fields = {"objective": "file session acceptance", "constraints": ["source conserved"],
                  "stage": "seed", "unresolved": ["pending work"], "evidenceRefs": [],
                  "next": {"kind": "instruction", "text": "continue"}}
        self.require_pass("installed_seed_save", self.cli("memory", "save", data=fields))
        self.hook("session-start", source="acceptance")
        self.check("start_origin_raw", self.meta()["events"] == 0 and
                   "_cord_session" in json.loads(self.events().read_text().splitlines()[0]))
        self.hook("post-tool", tool_name="Read", tool_input={"file_path": str(self.work / "tracked.txt")},
                  tool_response={"content": "fixture"})

    def long_history(self):
        # A single adapter process still calls the real native record API for
        # every event. It avoids process launch cost masking the fold path.
        count = self.args.history
        requests = []
        for i in range(count):
            requests.append(json.dumps({"op": "session-record", "prefix": str(self.prefix),
                                        "sid": "main", "now": NOW,
                                        "event": {"kind": "tool", "name": "Read", "seq": i,
                                                  "path": "tracked.txt", "content": "x" * 64}}))
        p = self.run([self.args.probe], data="\n".join(requests) + "\n", timeout=max(300, count // 3))
        lines = p.stdout.splitlines()
        self.check("long_history_all_accepted", p.returncode == 0 and len(lines) == count
                   and all(json.loads(line).get("result") is True for line in lines),
                   {"rc": p.returncode, "responses": len(lines), "stderr": p.stderr[-500:]})
        raw_before = sha(self.events())
        self.auto()
        first = self.fold()
        source = self.cache()
        self.check("fold_bounded_view", first["observed_length"] == self.events().stat().st_size
                   and first["cursor"] <= first["observed_length"]
                   and len(json.dumps(first)) < 200000, first)
        self.check("source_sha_unchanged_by_fold", sha(self.events()) == raw_before)
        self.auto()
        self.check("zero_delta_generation_stable", self.fold()["cache_generation"] == first["cache_generation"]
                   and self.cache()["generation"] == source["generation"])
        self.check("source_sha_unchanged_by_zero_delta", sha(self.events()) == raw_before)
        event = {"kind": "tool", "name": "Read", "seq": "after-fold", "path": "tracked.txt"}
        result = self.probe("record", event=event)
        self.check("record_after_fold_accepted", result.get("ok") and result.get("result") is True, result)
        self.auto()
        self.check("trusted_append_generation_stable", self.cache()["generation"] == source["generation"]
                   and self.fold()["cache_generation"] == first["cache_generation"])
        self.check("source_all_records_retained", len(self.events().read_text().splitlines()) >= count + 3)

    def concurrency(self):
        sid = "race"
        self.check("race_open", self.probe("open", sid).get("ok"))
        lock = self.session_dir(sid) / ".session-v1.lock"
        before = self.events(sid).read_bytes()
        with lock.open("r+b") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            rejected = self.probe("record", sid, event={"kind": "tool", "seq": "blocked"})
            self.check("lock_contention_explicit_refusal", rejected.get("ok") is False
                       and "lock" in rejected.get("error", "").lower(), rejected)
            self.check("refused_record_not_appended", self.events(sid).read_bytes() == before)
            fcntl.flock(held, fcntl.LOCK_UN)
        attempts = list(range(self.args.workers))
        def write(i):
            return self.probe("record", sid, event={"kind": "tool", "name": "Read", "seq": i})
        with concurrent.futures.ThreadPoolExecutor(max_workers=self.args.workers) as pool:
            outcomes = list(pool.map(write, attempts))
        accepted = {i for i, r in zip(attempts, outcomes) if r.get("ok") and r.get("result") is True}
        rejected = set(attempts) - accepted
        self.check("racing_refusals_explicit", all(not outcomes[i].get("ok") and
                   "lock" in outcomes[i].get("error", "").lower() for i in rejected), outcomes)
        for i in rejected:
            retry = write(i)
            self.check("retry_accepted_" + str(i), retry.get("ok") and retry.get("result") is True, retry)
        raw = [json.loads(x) for x in self.events(sid).read_text().splitlines()]
        seen = [x.get("seq") for x in raw if isinstance(x.get("seq"), int)]
        self.check("race_no_missing_or_duplicate_accepts", sorted(seen) == attempts, seen)
        self.check("race_counter_exact", self.meta(sid)["events"] == self.args.workers, self.meta(sid))
        view = self.probe("read", sid)
        self.check("read_strips_internal", view.get("ok") and
                   all("_cord_counted" not in x and "_cord_session" not in x
                       for x in view["result"]["events"]))
        saved = self.prepare("auto_save", sid)
        self.check("separate_prepare_save_path", saved.get("ok") is True, saved)

    def recovery(self):
        sid = "main"
        original = sha(self.events(sid))
        source_generation = self.cache(sid)["generation"]
        snapshot_generation = self.fold(sid)["cache_generation"]
        cache_path = self.session_dir(sid) / ".file-fold-v1/snapshot.json"
        cache_path.write_text("{broken")
        self.auto()
        self.check("damaged_snapshot_rebuilt", self.fold(sid)["cache_generation"] != snapshot_generation
                   and sha(self.events(sid)) == original)
        interrupted = self.fold(sid)["cache_generation"]
        cache_path.write_text('{"format":"file-fold-v1","cursor":999999999}')
        self.auto()
        self.check("interrupted_snapshot_rebuilt", self.fold(sid)["cache_generation"] != interrupted
                   and sha(self.events(sid)) == original)
        stamp_path = self.session_dir(sid) / ".validated-v1.json"
        stamp_path.unlink()
        self.auto()
        self.check("deleted_validation_rebuilt", self.cache(sid)["generation"] != source_generation
                   and sha(self.events(sid)) == original)
        stamp_path.write_text("{broken")
        self.auto()
        self.check("damaged_validation_rebuilt", self.cache(sid)["length"] == self.events(sid).stat().st_size)
        rules_path = self.prefix / "bin/verifiers/v1.json"
        rules = json.loads(rules_path.read_text())
        before = self.fold(sid)
        rules["rules"][0]["id"] += "-acceptance"
        rules_path.write_text(json.dumps(rules))
        self.auto()
        after = self.fold(sid)
        self.check("rules_change_rebuilds", before["rules_digest"] != after["rules_digest"]
                   and before["cache_generation"] != after["cache_generation"]
                   and sha(self.events(sid)) == original)
        path = self.events(sid)
        source = path.read_bytes()
        needle = b'"content":"x'
        self.check("same_length_fault_anchor", needle in source)
        generation = self.cache(sid)["generation"]
        path.write_bytes(source.replace(needle, b'"content":"y', 1))
        self.auto()
        self.check("external_same_length_edit_revalidated", self.cache(sid)["generation"] != generation
                   and self.cache(sid)["length"] == len(source))
        replacement = self.session_dir(sid) / "replacement-events.jsonl"
        replacement.write_bytes(source)
        os.replace(replacement, path)
        generation = self.cache(sid)["generation"]
        self.auto()
        self.check("inode_replacement_revalidated", self.cache(sid)["generation"] != generation
                   and path.read_bytes() == source)

    def invalid_utf8(self):
        sid = "damage"
        self.check("damage_open", self.probe("open", sid).get("ok"))
        for i in range(24):
            self.check("damage_seed_" + str(i), self.probe("record", sid,
                       event={"kind": "tool", "seq": i}).get("ok"))
        path = self.events(sid)
        data = path.read_bytes()
        mid = len(data) // 2
        path.write_bytes(data[:mid] + b"\xff" + data[mid:])
        damaged = path.read_bytes()
        count = self.meta(sid)["events"]
        attempt = self.probe("record", sid, event={"kind": "tool", "seq": "must-refuse"})
        self.check("mid_log_invalid_utf8_refuses_record", attempt.get("ok") is False, attempt)
        self.check("damaged_source_unchanged", path.read_bytes() == damaged and self.meta(sid)["events"] == count)
        self.auto(sid, good=False)

    def index_and_audit(self):
        # The large history itself becomes cold after successful publication.
        sid = "main"
        self.check("cold_end", self.probe("end", sid, kind="stopped").get("ok"))
        self.auto(sid)
        cold_meta = self.session_dir(sid) / "meta.json"
        saved_meta = cold_meta.read_bytes()
        index = self.prefix / "sessions/.active-index/candidates.json"
        self.check("index_created", index.is_file(), str(index))
        # Recent directory stamps are deliberately untrusted: discovery must
        # audit until the coarse-timestamp collision window has passed. Test
        # the O(1) cold-meta path only after a real settled stamp and one audit.
        sessions_root = self.prefix / "sessions"
        deadline = time.monotonic() + 5
        while time.time_ns() - sessions_root.stat().st_mtime_ns <= 2_000_000_000:
            self.check("index_root_can_settle", time.monotonic() < deadline,
                       str(sessions_root.stat().st_mtime_ns))
            time.sleep(0.025)
        settled = self.probe("latest", sid="observer")
        self.check("settled_index_audited", settled.get("ok") is True, settled)
        # A corrupt cold meta is a read sentinel for the settled fast path.
        # Restore it before any rebuild/audit case.
        cold_meta.write_bytes(b"{invalid cold meta")
        latest = self.probe("latest", sid="observer")
        self.check("warm_index_skips_cold_meta", latest.get("ok") is True, latest)
        ghost = self.prefix / "sessions/.active-index/dirty/precreation"
        ghost.write_bytes(b"dirty\n")
        self.check("dirty_precreation_has_no_directory", not self.session_dir("precreation").exists())
        latest = self.probe("latest", sid="observer")
        self.check("orphan_dirty_does_not_scan_cold", latest.get("ok") is True, latest)
        ghost.unlink()
        cold_meta.write_bytes(saved_meta)
        index.unlink()
        latest = self.probe("latest", sid="observer")
        self.check("deleted_index_rebuilt", latest.get("ok") is True and index.is_file(), latest)
        pending = "pending"
        self.check("pending_open", self.probe("open", pending).get("ok"))
        self.check("pending_end", self.probe("end", pending, kind="stopped").get("ok"))
        index.unlink()
        sweep = self.probe("sweep", sid="new", workspace=str(self.work))
        self.check("ended_unfolded_rediscovered", sweep.get("ok") and pending in sweep.get("result", []), sweep)
        path = self.events("main")
        original = path.read_bytes()
        audit = self.require_pass("explicit_audit", self.cli("memory", "audit", "--session", "main"))
        self.check("audit_checks_full_source", audit.get("bytes_checked") == len(original), audit)
        self.check("audit_conserves_source", path.read_bytes() == original)
        # Same-length external corruption with timestamps restored can evade a
        # stamp detector. Explicit audit is required to catch the UTF-8 fault.
        offset = len(original) // 2
        path.write_bytes(original[:offset] + b"\xff" + original[offset+1:])
        p = self.cli("memory", "audit", "--session", "main")
        self.check("audit_rejects_corrupt_source", p.returncode != 0, p.stdout + p.stderr)
        path.write_bytes(original)

    def source_safety(self):
        missing = "missing-source"
        self.check("missing_source_open", self.probe("open", missing).get("ok"))
        source = self.events(missing)
        original_source = source.read_bytes()
        original_meta = (self.session_dir(missing) / "meta.json").read_bytes()
        source.unlink()
        audit = self.cli("memory", "audit", "--session", missing)
        self.check("deleted_source_refuses_audit", audit.returncode != 0,
                   {"rc": audit.returncode, "out": audit.stdout, "err": audit.stderr}, fatal=False)
        record = self.probe("record", missing, event={"kind": "tool", "seq": "must-refuse"})
        self.check("deleted_source_refuses_record", record.get("ok") is False, record, fatal=False)
        self.check("deleted_source_not_recreated", not source.exists() and
                   (self.session_dir(missing) / "meta.json").read_bytes() == original_meta,
                   fatal=False)
        # The refusal above must leave the deleted source absent. Restore only
        # this test fixture afterward: a racy index audit correctly rejects a
        # broken neighbouring session while preparing the next fault case.
        source.write_bytes(original_source)

        sid = "bad-origin"
        self.check("bad_origin_open", self.probe("open", sid).get("ok"))
        source = self.events(sid)
        original_source = source.read_bytes()
        lines = source.read_text().splitlines()
        first = json.loads(lines[0])
        self.check("origin_marker_present", isinstance(first.get("_cord_session"), dict))
        first["_cord_session"]["session_id"] = "foreign"
        lines[0] = json.dumps(first, sort_keys=True)
        source.write_text("\n".join(lines) + "\n")
        damaged = source.read_bytes()
        before_meta = (self.session_dir(sid) / "meta.json").read_bytes()
        audit = self.cli("memory", "audit", "--session", sid)
        self.check("damaged_origin_refuses_audit", audit.returncode != 0,
                   {"rc": audit.returncode, "out": audit.stdout, "err": audit.stderr}, fatal=False)
        record = self.probe("record", sid, event={"kind": "tool", "seq": "must-refuse"})
        self.check("damaged_origin_refuses_record", record.get("ok") is False, record, fatal=False)
        self.check("damaged_origin_source_unchanged", source.read_bytes() == damaged and
                   (self.session_dir(sid) / "meta.json").read_bytes() == before_meta,
                   fatal=False)
        source.write_bytes(original_source)

    def execute(self):
        try:
            self.setup()
            self.seed()
            self.long_history()
            self.concurrency()
            self.recovery()
            self.index_and_audit()
            self.source_safety()
            self.invalid_utf8()
        except (Failure, OSError, ValueError, KeyError, TypeError) as exc:
            print(f"failed  harness: {exc}", file=sys.stderr)
            outcome = "failed"
        else:
            outcome = "failed" if any(row["result"] == "failed" for row in self.rows) else "pass"
        report = {"result": outcome, "checks": self.rows,
                  "evidence_dir": str(self.root), "history": self.args.history,
                  "workers": self.args.workers,
                  "limits": ["No power-loss or crash-during-fsync injection",
                             "No proof against an adversary forging filesystem stat stamps",
                             "Elapsed times include process, Git and warm OS page cache; no latency gate",
                             "A passing count covers these scenarios only, not the whole step-2 contract"]}
        (self.root / "summary.json").write_text(json.dumps(report, indent=2, ensure_ascii=False))
        print(json.dumps({"result": outcome, "evidence_dir": str(self.root),
                          "checks": len(self.rows)}, ensure_ascii=False))
        return 0 if outcome == "pass" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--probe", type=Path, required=True)
    parser.add_argument("--prepare", type=Path, required=True)
    parser.add_argument("--pack", type=Path, help="already assembled private pack; otherwise assemble in isolation")
    parser.add_argument("--history", type=int, default=640)
    parser.add_argument("--workers", type=int, default=12)
    parser.add_argument("--tmpdir", type=Path, default=Path("/private/tmp"))
    args = parser.parse_args()
    if args.history < 256 or args.workers < 2:
        parser.error("--history must be >=256 and --workers >=2")
    return Runner(args).execute()


if __name__ == "__main__":
    sys.exit(main())
