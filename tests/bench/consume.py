#!/usr/bin/env python3
"""Workshop reader for both session v1 and task v1, with portable owned materials."""
import argparse
import json
import re
from pathlib import Path

from join import digest, errors, load_schema, material, task_binding, task_round, validate_round
from cord_task import mcp_content, validate_projection, terminal_readback
from cord_environment import reward, feedback_loop, outcome


def event_digest(event):
    def checked(value):
        if isinstance(value, float):
            raise ValueError("event float canonicalization is not supported by this consumer")
        if isinstance(value, dict):
            return {k: checked(v) for k, v in value.items()}
        return [checked(v) for v in value] if isinstance(value, list) else value
    return digest(json.dumps(checked(event), sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode())

def managed_execution(events):
    """Independent raw-event check; never supplies native completion decisions."""
    rows = {}
    for event in events:
        cv = event.get("cord_verification", {})
        lifecycle = event.get("kind") == "verification_lifecycle" and event.get("schema") == "cord-execution-lifecycle/v1"
        terminal = (event.get("kind") == "tool" and cv.get("schema") == "cord-verification/v1"
                    and cv.get("source") == "cord_mcp" and cv.get("role") == "execution"
                    and isinstance(cv.get("observation_id"), str) and cv.get("execution_id") == cv["observation_id"]
                    and (cv.get("attribution") == "unassigned" or cv.get("attribution") == "explicit"
                         and bool(re.fullmatch(r"work-[0-9a-f]{32}", str(event.get("work_id")))))
                    and type(event.get("duration_ms")) is int and 0 <= event["duration_ms"] < 2**64
                    and event["duration_ms"] == cv.get("receipt_duration_ms"))
        if not lifecycle and not terminal:
            continue
        ident = cv.get("execution_id") if terminal else event.get("execution_id")
        if not isinstance(ident, str):
            raise ValueError("managed execution identity missing")
        row = rows.setdefault(ident, dict(execution_id=ident, **{k:event.get(k) for k in
            ("work_id", "basis", "command", "verification_request_id")}, registered=None, spawned=None, terminal=None, interval=None))
        if any(row[k] != event.get(k) for k in ("work_id", "command", "verification_request_id")):
            raise ValueError("managed execution binding differs")
        phase = "terminal" if terminal else event.get("phase")
        if phase not in ("registered", "spawned", "terminal"):
            raise ValueError("unsupported managed execution phase")
        sha = event_digest(event)
        if row[phase] is not None and row[phase] != sha:
            raise ValueError("conflicting managed execution phase")
        row[phase] = sha
        if phase == "spawned": row["spawn"] = event.get("detail")
        if terminal: row["interval"] = event.get("execution_interval")
    total = unknown = 0
    for row in rows.values():
        span, spawn = row["interval"] or {}, row.get("spawn") or {}
        valid = (all(isinstance(row[k], str) for k in ("registered", "spawned", "terminal"))
            and isinstance(span.get("clock_domain"), str) and span.get("cleanup_confirmed") is True
            and span.get("start_ns") == spawn.get("start_ns") and span.get("clock_domain") == spawn.get("clock_domain")
            and type(span.get("start_ns")) is int and type(span.get("end_ns")) is int
            and 0 <= span["start_ns"] <= span["end_ns"] < 2**64)
        row["duration_ns"] = span["end_ns"] - span["start_ns"] if valid else None
        if valid: total += row["duration_ns"]
        else: unknown += 1
    if total >= 2**64: raise ValueError("managed execution time overflow")
    return {"schema":"cord-managed-execution/v1", "scope":"native managed commands only; not whole-task cost",
            "attempts":[rows[k] for k in sorted(rows)], "known_total_ns":total, "unknown_attempts":unknown, "complete":unknown == 0}



def environment_bundle(directory):
    """Validate only copied evidence; no Docker, original host paths, or verdict writes."""
    root = directory.resolve()
    manifest_path = root / "environment-export.json"
    if manifest_path.is_symlink():
        raise ValueError("unsafe environment manifest")
    manifest = json.loads(manifest_path.read_text())
    fields = {"schema", "run_sha256", "work_id", "image_id", "native_sha256", "files", "task_file", "state_preserved"}
    v2 = manifest.get("schema") == "cord-environment-export/v2"
    if v2:
        fields.add("reward_sha256")
    if "terminal_report" in manifest:
        fields.add("terminal_report")
    if (set(manifest) != fields or manifest["schema"] not in ("cord-environment-export/v1", "cord-environment-export/v2")
            or manifest["task_file"] != "task.jsonl" or manifest["state_preserved"] is not True
            or not isinstance(manifest["files"], dict)):
        raise ValueError("invalid environment export manifest")
    files = manifest["files"]
    if any(not isinstance(v, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", v) for v in files.values()):
        raise ValueError("invalid environment material digest")
    data = {name: material(root, name, sha) for name, sha in files.items()}
    required = {"run.json", "cleanup.json", "native-export.json", "task.jsonl"}
    if not required <= set(files) or manifest["run_sha256"] != files["run.json"]:
        raise ValueError("environment run anchor or required material missing")
    run = json.loads(data["run.json"])
    identity, runtime = run["identity"], run["runtime"]
    if (run.get("schema") != "cord-environment-run/v1" or run["work_id"] != manifest["work_id"]
            or identity["work_id"] != run["work_id"] or runtime["agent_image_id"] != manifest["image_id"]
            or run["inputs"]["agent_image_id"] != manifest["image_id"]
            or runtime["native_sha256"] != manifest["native_sha256"]
            or any(not re.fullmatch(r"sha256:[0-9a-f]{64}", manifest[k]) for k in ("image_id", "native_sha256"))):
        raise ValueError("environment run identity or runtime differs")
    def query(ref, command, workspace=False):
        if files.get(ref["path"]) != ref["sha256"]:
            raise ValueError("native query is not bound by the environment manifest")
        required.add(ref["path"])
        raw = json.loads(data[ref["path"]])
        value = mcp_content(raw["stdout"]) if "arguments" in raw else json.loads(raw["stdout"])
        if (raw.get("rc") != 0 or raw.get("timed_out") or raw.get("cancelled")
                or value.get("work_id") != run["work_id"] or value.get("command") != command
                or value.get("result") not in ("ready", "pass")
                or (workspace and value.get("workspace") != "/app")):
            raise ValueError("native query identity, command, or result differs")
        return value
    task_binding(root, identity, identity.get("parent_work_id"))
    for key in ("allocation", "binding"):
        query(identity[key], "start", workspace=True)
    if json.loads(data["cleanup.json"]) != run.get("cleanup"):
        raise ValueError("environment cleanup differs from original run")
    exported = json.loads(data["native-export.json"])
    reply = json.loads(exported["stdout"])
    if (exported.get("rc") != 0 or exported.get("timed_out") or exported.get("cancelled")
            or exported.get("container_cleanup") != "pass" or reply.get("command") != "experience_export"
            or reply.get("result") != "pass" or reply.get("trajectories") != 1
            or reply.get("redaction") != "with-text" or reply.get("path") != "/cord-export/task.jsonl"):
        raise ValueError("native task export did not finish successfully")
    report = None
    projection = run.get("task_projection")
    if projection:
        if projection.get("work_id") != run["work_id"]:
            raise ValueError("task projection belongs to another work")
        # This start is the BEFORE query. Only report is the final projection.
        query(projection["start"], "start", workspace=True)
        report = query(projection["report"], "task_report")
    if "terminal_report" in manifest:
        terminal_readback(run)
        ref = manifest["terminal_report"]
        if not isinstance(ref, dict) or set(ref) != {"path", "sha256"} or ref["path"] != "terminal-report.json":
            raise ValueError("invalid terminal report reference")
        report = query(ref, "task_report")
        if json.loads(data[ref["path"]]).get("container_cleanup") != "pass":
            raise ValueError("terminal report cleanup unconfirmed")
    elif run.get("terminal_state") and not projection:
        raise ValueError("sealed terminal facts require their current native report")
    initial = None
    if report is None and run.get("feedback", {}).get("cancelled") is True:
        initial = query(identity["initialization"]["start"], "start", workspace=True)
        if initial.get("mode") != "resume":
            raise ValueError("cancelled run lacks its initialized native continuation")
    rows = [json.loads(line) for line in data["task.jsonl"].splitlines() if line.strip()]
    if len(rows) != 1 or rows[0].get("schema") != "cord-experience/task-v1" or "environment" in rows[0]:
        raise ValueError("environment bundle must contain one bare native task")
    quality = None
    if v2:
        quality, names = reward.project(root, run, rows[0])
        required |= names | {"reward.json"}
        if (manifest["reward_sha256"] != files.get("reward.json")
                or json.loads(data["reward.json"]) != quality):
            raise ValueError("reward projection differs from independently checked material")
    business = None
    if run.get("business"):
        from cord_environment.public_verification import installed_observer
        observer = installed_observer(run)
        business, names = observer.consume_business_evidence(root, run, rows[0])
        required |= names
    if set(files) != required:
        raise ValueError("environment bundle contains unregistered material")
    return {"root": str(root), "manifest": manifest, "run": run, "report": report, "initial": initial,
            "record": rows[0], "reward": quality, "business": business}


def validate_environment_task(bundle, record):
    run, manifest, report = (bundle[k] for k in ("run", "manifest", "report"))
    task = record["task"]
    if (task["work_id"] != manifest["work_id"] or task["parent_work_id"] != run["identity"].get("parent_work_id")
            or task["world"] != "ws:" + digest(b"/app")[7:23]):
        raise ValueError("exported task identity or original world differs")
    if record["provenance"]["redaction"] != "with-text" or any("content" not in s for s in record["segments"]):
        raise ValueError("environment export lacks independent event material")
    if report:
        if record.get("managed_execution") != report.get("managed_execution"):
            raise ValueError("managed execution projection differs from native report")
        part = report["result_part"]
        expected = {"capsule_sha256": report["work"]["capsule_sha256"],
                    "joined_children": report["work"]["joined_children"],
                    "closure_recorded": part["closure_recorded"], "current_completion": part["current_completion"],
                    "open_obligations": part["obligations"]["open"]}
        if (json.dumps({k: task[k] for k in expected}, sort_keys=True) != json.dumps(expected, sort_keys=True)
                or record["unassigned"]["count"] != report["unassigned"]["matched"]):
            raise ValueError("exported current task projection differs from sealed native report")
    feedback = run.get("feedback", {})
    cancelled = feedback.get("cancelled") is True
    if cancelled:
        if (run.get("result") == "pass" or feedback.get("result") == "pass"
                or type(feedback.get("signal")) is not int or feedback["signal"] <= 0
                or task["closure_recorded"] or task["current_completion"].get("eligible") is not False
                or task["current_completion"].get("status") == "pass"):
            raise ValueError("cancelled environment run was upgraded to completion")
        if report is None:
            # An initial observation is a final anchor only for this unchanged,
            # tool-free cancellation boundary; otherwise a final report is needed.
            initial = bundle["initial"]
            if (task["capsule_sha256"] != initial["continuation"]["capsule_sha256"]
                    or json.dumps(task["current_completion"], sort_keys=True)
                    != json.dumps(initial["workflow"]["current_completion"], sort_keys=True)
                    or any(e.get("kind") == "tool" for s in record["segments"] for e in s["content"])):
                raise ValueError("initial state cannot prove this cancelled task's final state")
            if record["cost"] is not None or record["outcome"] is not None or record["executions"]:
                raise ValueError("tool-free cancelled task must retain null outcome and cost")
    elif report is None:
        raise ValueError("non-cancelled environment run lacks final native report")
    cost = record["cost"]
    if report and report["cost"]["verification_runs"] and cost is None:
        raise ValueError("recorded native cost was discarded")
    if cost is not None:
        if cost["wall_s"] is not None or cost["tokens"] is not None:
            raise ValueError("unknown native task cost was replaced with a value")
        for name in ("verification", "unclassified_command"):
            if cost.get(name + "_unknown_calls", 0) and cost.get(name + "_unknown_time_ms") is not None:
                raise ValueError("unknown time was filled with a numeric subtotal")
        if report and any(cost[k] != report["cost"][k] for k in ("verification_runs", "verification_time_s")):
            raise ValueError("exported verification cost differs from native report")
    measured = outcome.usage(Path(bundle["root"]), run) if feedback.get("schema") == feedback_loop.BOUNDED_RESULT else None
    return {"work_id": task["work_id"], "run_sha256": manifest["run_sha256"], "reward": bundle["reward"], "host_usage": measured,
            "business": bundle.get("business"), "run_result": run["result"], "cancelled": cancelled, "signal": feedback.get("signal"),
            "cleanup": run["cleanup"], "current_completion": task["current_completion"],
            "scope": "copied run cancellation and native task facts; no claim of model benefit"}

def rebuild_requirements(record, known_runs):
    """C1: rebuild each requirement's backing from the exported declarations (ledger order,
    latest per requirement wins) and check the exported status against it and the executions.
    Ordering (current vs stale) is the exporter's; association, run existence and pass/fail are rebuilt."""
    latest = {}
    for row in record.get("declarations", []):
        if row.get("kind") == "requirement_backing":
            for b in row.get("backings", []):
                latest[b["text_sha256"]] = b
    results = {e["execution_id"]: e.get("result") for e in record["executions"]}
    req = record["requirements"]; items = req["items"]
    if req["total"] != len(items):
        raise ValueError("requirement count differs")
    for item in items:
        b = latest.get(item["text_sha256"])
        status, by = item["status"], item.get("by")
        evidence = b and (b.get("check") or b.get("run"))
        if status == "none":
            if evidence:
                raise ValueError("requirement shown without backing although one is declared")
            if bool(b and b.get("criterion")) != item["has_criterion"]:
                raise ValueError("criterion flag differs from declarations")
            continue
        if b and b.get("paths") and not evidence:
            # Process constraint: the exporter read the workspace from Git; an
            # export cannot re-read it. Check it agrees with the declaration and
            # with itself (current <=> no changed path); the reading stays the exporter's.
            by = by or {}
            if by.get("paths") != b["paths"] or status not in ("current", "failed", "unknown_paths"):
                raise ValueError("process constraint differs from declarations")
            if status != "unknown_paths" and (status == "current") != (by.get("violations_total") == 0):
                raise ValueError("process constraint status contradicts its changed paths")
            if bool(b.get("criterion")) != item["has_criterion"]:
                raise ValueError("criterion flag differs from declarations")
            continue
        if not evidence:
            raise ValueError("requirement status has no declared backing")
        expected = {"check": b["check"]} if b.get("check") else {"run": b["run"]}
        # `reused` marks evidence from a reuse of a recorded execution (not a run of this task)
        if {k: v for k, v in (by or {}).items() if k != "reused"} != expected or (by or {}).get("reused") not in (None, True):
            raise ValueError("requirement backing differs from declarations")
        if bool(b.get("criterion")) != item["has_criterion"]:
            raise ValueError("criterion flag differs from declarations")
        run = b.get("run")
        if run and status in ("current", "stale", "failed"):
            if run not in known_runs:
                raise ValueError("requirement backed by a run this export does not carry")
            if run in results:
                passed = results[run] == "pass"
                if passed != (status in ("current", "stale")):
                    raise ValueError("requirement status contradicts the execution result")
    if sum(i["status"] == "current" for i in items) != req["current"] \
            or sum(i["status"] != "current" for i in items) != req["without_current_backing"] \
            or sum(not i["has_criterion"] for i in items) != req["without_criterion"]:
        raise ValueError("requirement counts differ from items")


def consume(paths, material_root=None, window=None):
    records, tasks, seen, executions, bundles = [], [], set(), {}, []
    contracts = Path(__file__).resolve().parents[2] / "docs/contracts"
    schemas = {"cord-experience/v1": load_schema(contracts / "experience-v1.schema.json"),
               "cord-experience/task-v1": load_schema(contracts / "experience-task-v1.schema.json")}
    for path in map(Path, paths):
        bundle = environment_bundle(path) if path.is_dir() else None
        if bundle:
            path = path / "task.jsonl"
        root = Path(material_root or path.parent).resolve()
        lines = [json.dumps(bundle["record"])] if bundle else path.read_text().splitlines()
        for line in lines:
            if not line.strip():
                continue
            record = json.loads(line)
            schema = schemas.get(record.get("schema"))
            if schema is None or errors(record, schema, schema):
                raise ValueError("unsupported or invalid experience record")
            key = (record["schema"], record["trajectory_id"])
            if key in seen:
                raise ValueError("duplicate experience identity")
            seen.add(key)
            if bundle:
                bundles.append(validate_environment_task(bundle, record))
            if record["schema"] == "cord-experience/task-v1":
                task, env = record["task"], record.get("environment")
                material_events = {}
                for segment in record["segments"]:
                    if "content" in segment and [event_digest(e) for e in segment["content"]] != [r["sha256"] for r in segment["event_refs"]]:
                        raise ValueError("event material digest mismatch")
                    for event in segment.get("content", []):
                        if event.get("work_id") != task["work_id"]:
                            raise ValueError("event belongs to another task")
                        material_events[event_digest(event)] = event
                    if env and "content" not in segment:
                        raise ValueError("owned task export lacks event material")
                if len({e["execution_id"] for e in record["executions"]}) != len(record["executions"]):
                    raise ValueError("duplicate native execution")
                native_events = []
                if "managed_execution" in record and record["managed_execution"] != managed_execution(material_events.values()):
                    raise ValueError("managed execution projection differs from original event material")
                for execution in record["executions"]:
                    event = material_events.get(execution["event_sha256"], {})
                    cv = event.get("cord_verification", {})
                    if (event.get("kind") != "tool" or cv.get("schema") != "cord-verification/v1" or cv.get("source") != "cord_mcp"
                            or cv.get("attribution") != "explicit" or cv.get("role") != "execution"
                            or cv.get("observation_id") != cv.get("execution_id")
                            or type(event.get("duration_ms")) is not int or not 0 <= event["duration_ms"] < 2**64
                            or event["duration_ms"] != cv.get("receipt_duration_ms")):
                        raise ValueError("execution has no original native event material")
                    expected = {**{k: event.get(k) for k in ("exit_code", "duration_ms", "result", "cancelled", "output_sha256")},
                                "execution_id": cv["execution_id"], "event_sha256": execution["event_sha256"], "duration_status": "complete"}
                    if execution != expected or execution["execution_id"] in executions:
                        raise ValueError("execution projection differs or has another task owner")
                    executions[execution["execution_id"]] = execution
                    native_events.append(event)
                completion = task["current_completion"]
                if completion.get("eligible") is True and completion.get("requirements"):
                    conditions = completion.get("conditions_sha256")
                    if not isinstance(conditions, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", conditions):
                        raise ValueError("completed requirements lack current conditions")
                    for requirement in completion["requirements"].values():
                        checks = requirement.get("checks")
                        if not isinstance(checks, list) or not checks or set(checks) != set(requirement.get("results", {})):
                            raise ValueError("requirement mapping differs")
                        for check in checks:
                            if requirement["results"][check] != "pass" or not any(
                                    e.get("id") == check and e.get("conditions_sha256") == conditions
                                    and e.get("conditions_window") == "pass" and e.get("exit_code") == 0
                                    and e.get("result") == "pass" and e.get("timed_out") is False
                                    and e.get("cancelled") is False for e in native_events):
                                raise ValueError("completed requirement lacks matching native execution")
                if record["trajectory_id"] != "task:" + task["work_id"]:
                    raise ValueError("task trajectory identity differs")
                # C1: declarations are claims copied from the ledger; each must belong to this
                # task and point at a capsule, and a backing by run must name a run this export
                # knows (an execution, or an observation listed in a segment's event_refs).
                known_runs = {e["execution_id"] for e in record["executions"]}
                for segment in record["segments"]:
                    known_runs.update(r.get("observation_id") for r in segment.get("event_refs", []) if r.get("observation_id"))
                    # a reuse of another task's execution names that execution: the reuse event's ref carries its id
                    known_runs.update(r.get("execution_id") for r in segment.get("event_refs", []) if r.get("execution_id"))
                for row in record.get("declarations", []):
                    if row.get("kind") not in ("obligation_source", "requirement_backing", "requirement_interpretation"):
                        raise ValueError("unknown declaration kind")
                    if row.get("work_id") not in (None, task["work_id"]):
                        raise ValueError("declaration belongs to another task")
                    if not re.fullmatch(r"sha256:[0-9a-f]{64}", str(row.get("capsule_sha256", ""))):
                        raise ValueError("declaration lacks a capsule digest")
                    for backing in row.get("backings", []):
                        if backing.get("run") and known_runs and backing["run"] not in known_runs:
                            raise ValueError("backing names a run this export does not carry")
                        if backing.get("check") is None and backing.get("run") is None and not backing.get("criterion") \
                                and not (backing.get("paths") or {}).get("unchanged"):
                            raise ValueError("backing names neither check, run, paths nor criterion")
                if "requirements" in record:
                    rebuild_requirements(record, known_runs)
                if env:
                    relative = Path(env["material_root"])
                    run = root / relative
                    if relative.is_absolute() or ".." in relative.parts or run.resolve() != run:
                        raise ValueError("unsafe task material root")
                    data = {key: material(run, env[key]["path"], env[key]["sha256"]) for key in ("run_metadata", "results")}
                    meta = json.loads(data["run_metadata"])
                    rows = [json.loads(line) for line in data["results"].splitlines() if line.strip()]
                    bindings = [meta["cord_task"], *meta["cord_task"].get("children", [])]
                    matches = [b for b in bindings if b["work_id"] == task["work_id"]]
                    if len(matches) != 1 or env["run_id"] != meta["run_id"] or env["task"] != meta["task"]:
                        raise ValueError("run/task binding differs")
                    task_binding(run, matches[0], task["parent_work_id"])
                    for row in rows:
                        if row["run_id"] != env["run_id"]:
                            raise ValueError("round belongs to another run")
                        validate_round(run, row)
                        validate_projection(run, meta, row)
                    if env["rounds"] != [task_round(r) for r in rows if r["work_id"] == task["work_id"]]:
                        raise ValueError("task round projection differs from owned results")
                tasks.append({**task, "cost": record["cost"], "executions": record["executions"],
                              "rounds": env["rounds"] if env else [], "unassigned": record["unassigned"]})
            records.append(record)
    complete = [e for e in executions.values() if e["duration_status"] == "complete" and e["duration_ms"] is not None]
    qualified = {}
    if window is not None:
        w = json.loads(Path(window).read_text())
        if (len(records) != 1 or len(paths) != 1 or len(tasks) != 1
                or set(w) != {"work_id", "start_ns", "end_ns", "scope", "clock", "task_sha256"}
                or w["work_id"] != tasks[0]["work_id"] or w["task_sha256"] != digest(Path(paths[0]).read_bytes())
                or any(type(w[k]) is not int for k in ("start_ns", "end_ns"))
                or not 0 <= w["start_ns"] <= w["end_ns"] < 2**64
                or any(not isinstance(w[k], str) or not w[k] for k in ("scope", "clock"))):
            raise ValueError("qualification window differs from its task/source or lacks monotonic boundaries")
        qualified["qualified_measurement"] = {**w, "W_ns":w["end_ns"]-w["start_ns"],
            "managed_T_known_ns":records[0]["managed_execution"]["known_total_ns"],
            "unknown_attempts":records[0]["managed_execution"]["unknown_attempts"]}
    return {**qualified, "records": records, "tasks": tasks, "legacy_records": len(records) - len(tasks),
            "environment_exports": bundles, "execution_account": {
        "unique_executions": len(executions), "complete_known_ms": sum(e["duration_ms"] for e in complete),
        "incomplete_executions": len(executions) - len(complete)}}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", nargs="+")
    parser.add_argument("--materials-root")
    parser.add_argument("--window", help="Runner-owned qualification window; not whole-task native wall time")
    args = parser.parse_args()
    print(json.dumps(consume(args.inputs, args.materials_root, args.window), ensure_ascii=True))
