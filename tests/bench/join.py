#!/usr/bin/env python3
"""Workshop join: native session trajectories plus a lossless round-map sidecar."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

import start_state
import _runtime
from cord_environment.material import digest, material

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "acceptance/lib"))
from minischema import errors, load_schema


def validate_round(run, row):
    """Validate owned material only; identity/usage eligibility belongs to callers."""
    run, trees, paths = Path(run).resolve(), [], set()
    if row["prompt_sha256"] != row["config"].get("prompt_sha256") or row["round"] != row["config"].get("round"):
        raise ValueError("round or prompt differs from snapshot configuration")
    for which in ("start_snapshot", "end_snapshot"):
        snap = row[which]
        material(run, snap["manifest"], snap["manifest_sha256"])
        tree = start_state.validate(run / snap["manifest"], row["config"])["start_state"]
        if snap.get("start_state", tree) != tree:
            raise ValueError("snapshot identity disagrees with manifest")
        trees.append(tree)
    if row["start_state"] != trees[0]:
        raise ValueError("start state disagrees with manifest")
    prompt = material(run, row["prompt_path"], row["prompt_sha256"]).decode()
    patch = material(run, row["final_diff_path"], row["final_diff_sha256"]).decode(errors="surrogateescape")
    if patch != start_state.diff(run / "snapshots", *trees):
        raise ValueError("diff disagrees with snapshots")
    owners = {}
    multi = row.get("session_reason") == "verified_feedback_sessions"
    if multi:
        ref = row["config"]["feedback_config"]
        config = json.loads(material(run, ref["path"], ref["sha256"]))
        from feedback_loop import completion_seconds, host_attempts
        feedback = row["feedback"]
        attempts = feedback["attempts"]
        completion_hosts = feedback.get("completion_hosts", [])
        if not isinstance(attempts, list) or not isinstance(completion_hosts, list):
            raise ValueError("multiple-session hosts must be lists")
        completion_s = completion_seconds(config)
        if completion_hosts and (not completion_s or len(completion_hosts) != 1
                or len(attempts) != 2 or completion_hosts[0].get("role") != "completion_only"
                or completion_hosts[0].get("index") != 3
                or completion_hosts[0].get("session") != attempts[-1].get("session")):
            raise ValueError("completion host lacks its declared second-session continuation")
        hosts = host_attempts(feedback)
        if config.get("repair_session") != "fresh" or not 1 <= len(attempts) <= 2:
            raise ValueError("multiple sessions lack a declared feedback protocol")
        if [s for a in hosts for s in a["transcript_spans"]] != row["transcript_spans"]:
            raise ValueError("multiple-session ranges differ from attempts")
        if len({a["session"] for a in attempts}) != len(attempts) or row["session"] != attempts[-1]["session"]:
            raise ValueError("multiple-session identities are missing or reused")
        intervals = {}
        for attempt in hosts:
            ref = attempt["output"]
            raw_attempt = json.loads(material(run, ref["path"], ref["sha256"]))
            identity = raw_attempt["identity"]
            if (not isinstance(attempt["session"], str) or not attempt["session"].strip()
                    or not attempt["transcript_spans"] or identity.get("identity_errors") or identity.get("session") != attempt["session"]
                    or identity.get("session_reason") not in ("reply_and_transcript", "transcript_only")
                    or identity["transcript_spans"] != attempt["transcript_spans"]):
                raise ValueError("multiple-session attempt identity differs from raw output")
            for span in attempt["transcript_spans"]:
                key = (span["path"], span["start"], span["end"])
                if key in owners:
                    raise ValueError("multiple-session span belongs to two attempts")
                if any(type(span[k]) is not int for k in ("start", "end")):
                    raise ValueError("transcript bounds must be integers")
                prior = intervals.setdefault(span["path"], [])
                if any(span["start"] < end and start < span["end"] for start, end in prior):
                    raise ValueError("overlapping transcript spans across hosts")
                prior.append((span["start"], span["end"]))
                owners[key] = attempt["session"]
    for span in row.get("transcript_spans", []):
        if any(type(span[k]) is not int for k in ("start", "end")):
            raise ValueError("transcript bounds must be integers")
        raw = material(run / "home", span["path"], span["sha256"], span["start"], span["end"])
        events = [json.loads(line) for line in raw.splitlines() if line.strip()]
        sid = owners[(span["path"], span["start"], span["end"])] if multi else row.get("session")
        if sid and (not events or not raw.endswith(b"\n") or any(
                not isinstance(e, dict) or (e.get("sessionId") or e.get("session_id")) != sid
                or e.get("isSidechain") or e.get("is_sidechain") or e.get("agentId") or e.get("parentSessionId")
                or e.get("type") not in {"user", "assistant", "system", "queue-operation"} for e in events)):
            raise ValueError("transcript is not complete main-session evidence")
        paths.add(span["path"])
    # Multiple-session material is valid evidence, but remains ineligible for
    # the single-native-trajectory outcome join below.
    transcript = ["home/" + p for p in sorted(paths)] if multi and paths else (
        "home/" + next(iter(paths)) if len(paths) == 1 else None)
    return prompt, patch, transcript


def task_round(row):
    return {**{k: row.get(k) for k in ("round", "attempt_id", "work_id", "session")},
            "external": dict(zip(("tests_passed", "tests_total", "reward", "agent_timed_out"),
                                 (row.get(k) for k in ("cases_pass", "cases_total", "reward", "agent_timed_out")))),
            "usage": {"valid": row.get("usage_valid"), **dict(zip(
                ("input", "output", "cache_read", "cache_creation", "agent_wall_s"),
                (row.get(k) for k in ("input_tokens", "output_tokens", "cache_read_input_tokens",
                                     "cache_creation_input_tokens", "agent_wall_s"))))}}


def task_binding(run, binding, parent=None):
    from cord_task import mcp_content
    for key in ("allocation", "binding"):
        ref = binding[key]
        raw = json.loads(material(run, ref["path"], ref["sha256"]))
        value = mcp_content(raw["stdout"]) if "arguments" in raw else json.loads(raw["stdout"])
        if (raw["rc"] != 0 or raw.get("timed_out") or value.get("work_id") != binding["work_id"]
                or value.get("result") not in ("ready", "pass")):
            raise ValueError("invalid native task binding")
        if parent and key == "allocation" and (value.get("parent_work_id") != parent
                or value.get("task_operation") != "fork" or raw.get("work_id") != parent
                or raw.get("arguments", {}).get("task_operation", {}).get("kind") != "fork"):
            raise ValueError("invalid native child fork binding")
    if binding.get("parent_work_id") != parent:
        raise ValueError("child binding differs from parent")


def task_records(native, run, meta, rows, material_root):
    if meta.get("agent_env") == "docker":
        raise ValueError("task export requires its original host world; Docker join is not supported")
    from cord_task import clean_env, sealed
    native = Path(native).resolve()
    schema = load_schema(Path(__file__).resolve().parents[2] / "docs/contracts/experience-task-v1.schema.json")
    bindings = [meta["cord_task"], *meta["cord_task"].get("children", [])]
    if len({b["work_id"] for b in bindings}) != len(bindings):
        raise ValueError("duplicate task binding")
    environment = {"run_id": meta["run_id"], "task": meta["task"],
                   "material_root": str(run.relative_to(material_root)),
                   "run_metadata": sealed(run, run / "run.json"), "results": sealed(run, run / "results.jsonl")}
    output = []
    for index, binding in enumerate(bindings):
        parent = meta["cord_task"]["work_id"] if index else None
        task_binding(run, binding, parent)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "native.jsonl"
            subprocess.run([str(native), "--prefix", str(run / "home/.cord-plg"), "--mode", "json",
                            "--work-id", binding["work_id"], "export-experience", "--out", str(path), "--with-text"],
                           cwd=meta["workspace"], env=clean_env(), check=True, capture_output=True)
            records = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
        if (len(records) != 1 or records[0].get("task", {}).get("work_id") != binding["work_id"]
                or records[0]["task"].get("parent_work_id") != parent):
            raise ValueError("native export selected another task or parent")
        record = records[0]
        record["environment"] = dict(environment, rounds=[task_round(r) for r in rows if r["work_id"] == binding["work_id"]])
        problems = errors(record, schema, schema)
        if problems:
            raise ValueError("invalid task experience: " + "; ".join(problems))
        output.append(record)
    return output


def join(native, runs, material_root=None):
    schema = json.loads((Path(__file__).resolve().parents[2] / "docs/contracts/experience-v1.schema.json").read_text())
    material_root = Path(material_root or os.path.commonpath([str(Path(r).resolve().parent) for r in runs])).resolve()
    output, sidecar, attempts, intervals = [], [], set(), {}
    for directory in runs:
        run = Path(directory).resolve()
        meta = json.loads((run / "run.json").read_text())
        rows = [json.loads(line) for line in (run / "results.jsonl").read_text().splitlines() if line.strip()]
        groups, contents = {}, {}
        for row in rows:
            key = (row["run_id"], row["attempt_id"])
            if row["run_id"] != meta["run_id"] or key in attempts:
                raise ValueError("duplicate attempt or conflicting run identity")
            attempts.add(key)
            contents[key] = validate_round(run, row)
            from cord_task import validate_projection
            validate_projection(run, meta, row)
            for span in row.get("transcript_spans", []):
                interval = (span["start"], span["end"])
                prior = intervals.setdefault((str(run), span["path"]), [])
                if any(interval[0] < b and a < interval[1] for a, b in prior):
                    raise ValueError("overlapping transcript spans")
                prior.append(interval)
            if meta.get("cord_task"):
                sidecar.append(dict(row, schema="cord-bench-task-round-map/v1", trajectory_id="task:" + row["work_id"],
                                    material_root=str(run.relative_to(material_root)), join_status="matched",
                                    join_reason="explicit_work_id", code_start_recoverable=True))
                continue
            tid = "tr:" + hashlib.sha256((row["session"] + "\0" + meta["workspace"]).encode()).hexdigest()[:16] if row.get("session") else None
            mapping = dict(row, schema="cord-bench-round-map/v1", trajectory_id=tid, material_root=str(run),
                           join_status="unmatched", join_reason="native_session_missing" if tid else row.get("session_reason"),
                           single_round_join_verified=False, code_start_recoverable=True)
            sidecar.append(mapping)
            if tid:
                groups.setdefault(tid, []).append(mapping)
        if meta.get("cord_task"):
            output.extend(task_records(native, run, meta, rows, material_root))
            continue
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "native.jsonl"
            subprocess.run([str(native), "--prefix", str(run / "home/.cord-plg"), "--mode", "json",
                            "export-experience", "--out", str(path), "--with-text"], check=True, capture_output=True)
            records = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
        if len({r["trajectory_id"] for r in records}) != len(records):
            raise ValueError("duplicate native trajectory")
        for record in records:
            matches = groups.get(record["trajectory_id"], [])
            single = len(matches) == 1 and not matches[0].get("identity_errors") and matches[0].get("session_reason") in ("reply_and_transcript", "transcript_only")
            row = matches[0] if single else None
            content = contents[(row["run_id"], row["attempt_id"])] if row else (None, None, None)
            single = bool(single and content[2] and row.get("transcript_spans"))
            for match in matches:
                match.update(join_status="matched", single_round_join_verified=single,
                             join_reason="single_round" if single else "multi_round_session" if meta["protocol"] == "continuous" and len(matches) > 1 else "ambiguous_or_missing_span")
            row = row if single else {}
            record.update(mode="environment", environment={"batch": run.parent.name, "run": meta["run_id"],
                "task": meta["task"], "round": row.get("round"), "arm": meta.get("arm"),
                "settings": meta.get("agent_env_extra") or {}, "model": row["models"][0] if len(row.get("models", [])) == 1 else None,
                "start_state": row.get("start_state")}, content={"prompt": content[0] if single else None,
                "transcript": content[2] if single else None, "final_diff": content[1] if single else None})
            if single:
                record["outcome"]["external"] = dict(zip(("tests_passed", "tests_total", "reward", "agent_timed_out"), (row.get(k) for k in ("cases_pass", "cases_total", "reward", "agent_timed_out"))))
                if row.get("usage_valid") is True:
                    record["cost"]["tokens"] = dict(zip(("input", "output", "cache_read", "cache_creation"), (row.get(k) for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))))
                record["cost"]["agent_wall_s"] = row.get("agent_wall_s")
            if errors(record, schema, schema):
                raise ValueError("invalid experience record: " + "; ".join(errors(record, schema, schema)))
            output.append(record)
    if len({(r["schema"], r["trajectory_id"]) for r in output}) != len(output):
        raise ValueError("duplicate experience identity across runs")
    return output, sidecar


def publish(native, target, runs):
    target = Path(target)
    paths = (target, target.with_suffix(".rounds.jsonl"))
    if paths[0] == paths[1] or any(p.exists() or p.is_symlink() for p in paths):
        raise ValueError("output already exists")
    output = join(native, runs, target.parent)
    made = []
    try:
        with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
            for i, (path, rows) in enumerate(zip(reversed(paths), reversed(output))):
                staged = Path(tmp) / str(i)
                staged.write_text("".join(json.dumps(row, ensure_ascii=True) + "\n" for row in rows))
                os.link(staged, path)
                made.append(path)
    except BaseException:
        for path in made:
            path.unlink(missing_ok=True)
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("runs", nargs="+")
    args = parser.parse_args()
    publish(args.native, args.out, args.runs)
