"""Export a sealed optional-environment run through its original native world.

Only transport lives here. Rust owns task selection, completion and execution
accounting. The separate manifest binds originals; it never upgrades a verdict.
"""
import argparse
import json
from pathlib import Path
import re
import shutil
import time

from . import execution, reward, feedback_loop
from .cord_task import clean_env, material_digest, prefix_facts, terminal_facts, terminal_readback
from .material import digest, material
from .public_verification import BUSINESS_OBSERVERS


def export_run(run, expected, out, with_reward=False):
    deadline = time.monotonic() + 110
    def remaining(limit):
        left = deadline - time.monotonic() - 10
        if left <= 0:
            raise ValueError("export readback budget exhausted")
        return min(limit, left)
    run, out = Path(run).absolute(), Path(out).absolute()
    if "," in str(run) or "," in str(out):
        raise ValueError("Docker bind paths must not contain commas")
    if run.resolve() != run or out.resolve() != out:
        raise ValueError("run/output must not traverse aliases")
    if not run.is_dir() or out.exists() or out.is_relative_to(run) or run.is_relative_to(out):
        raise ValueError("output must be new and outside the original run")
    if any(execution.ACTIVE.values()):
        raise ValueError("another environment action is active")
    raw = material(run, "run.json", expected)
    meta = json.loads(raw)
    if meta.get("feedback", {}).get("schema") == feedback_loop.BOUNDED_RESULT and not with_reward:
        raise ValueError("feedback v2 needs --reward to preserve its complete outcome materials")
    work = meta.get("work_id")
    if (meta.get("schema") != "cord-environment-run/v1" or not isinstance(work, str)
            or not re.fullmatch(r"work-[0-9a-f]{32}", work)
            or meta.get("identity", {}).get("work_id") != work):
        raise ValueError("not a bound formal environment run")
    files = {"run.json": raw}
    for key in ("allocation", "binding"):
        ref = meta["identity"][key]
        data = material(run, ref["path"], ref["sha256"])
        query = json.loads(data)
        reply = json.loads(query["stdout"])
        if (query.get("rc") != 0 or query.get("cancelled") or query.get("timed_out")
                or reply.get("work_id") != work or reply.get("workspace") != "/app"
                or reply.get("result") != "ready"):
            raise ValueError("original native identity binding differs")
        files[ref["path"]] = data
    cleanup = run / "cleanup.json"
    files["cleanup.json"] = material(run, "cleanup.json", material_digest(cleanup))
    if json.loads(files["cleanup.json"]) != meta.get("cleanup"):
        raise ValueError("cleanup differs from sealed run")
    for key in ("report", "start"):
        ref = meta.get("task_projection", {}).get(key)
        if ref:
            files[ref["path"]] = material(run, ref["path"], ref["sha256"])
    terminal = meta.get("terminal_state") if not meta.get("task_projection") else None
    if not meta.get("task_projection") and terminal is None:
        if meta.get("feedback", {}).get("cancelled") is not True:
            raise ValueError("sealed run lacks final native report")
        ref = meta["identity"]["initialization"]["start"]
        files[ref["path"]] = material(run, ref["path"], ref["sha256"])
    if meta.get("business"):
        proof = meta["business_evidence"]
        if (set(proof) != {"work_id", "contract", "files"} or proof["work_id"] != work
                or proof["contract"] not in BUSINESS_OBSERVERS):
            raise ValueError("business evidence identity differs")
        for name, sha in proof["files"].items():
            data = material(run, name, sha)
            if name in files and files[name] != data:
                raise ValueError("business evidence collides with native material")
            files[name] = data
    reward_names = set()
    if with_reward:
        ref = meta["inputs"]["feedback"]
        config_path = Path(ref["path"])
        files[reward.CONFIG] = material(config_path.parent, config_path.name, ref["sha256"])
        reward_names = reward.material_names(run, meta, json.loads(files[reward.CONFIG]))
        for name in reward_names:
            files[name] = material(run, name, material_digest(run / name))
    app, prefix = run / "app", run / "home/.cord-plg"
    if terminal is not None:
        if terminal_readback(meta)["facts"] != terminal_facts(app, prefix):
            raise ValueError("abnormal terminal facts differ or are not exportable")
    for path in (app, app / ".git", prefix):
        if not path.is_dir() or path.resolve() != path:
            raise ValueError("original world/prefix missing or aliased")
    if any(path.is_symlink() for path in prefix.rglob("*")):
        raise ValueError("sealed native prefix must not contain aliases")
    native = prefix / "bin/cord-plg-native"
    native_hash = meta["runtime"]["native_sha256"]
    material(run, str(native.relative_to(run)), native_hash)
    image = meta["runtime"]["agent_image_id"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image) or image != meta["inputs"]["agent_image_id"]:
        raise ValueError("original image identity differs")
    inspected = execution.run_group(["docker", "image", "inspect", image], cwd=run, timeout=remaining(15),
                                    env=clean_env())
    images = json.loads(inspected["stdout"]) if inspected["rc"] == 0 else []
    if (len(images) != 1 or images[0].get("Id") != image or images[0].get("Os") != "linux"
            or images[0].get("Architecture") != "amd64"):
        raise ValueError("original Linux amd64 image unavailable; no pull/build")
    # Include Git explicitly: material_digest intentionally omits nested .git.
    inputs = (app, app / ".git", prefix)
    before = [material_digest(path) for path in inputs]
    out.mkdir(parents=True, mode=0o700, exist_ok=False)
    for name, data in files.items():
        target = out / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        target.chmod(0o600 | ((run / name).stat().st_mode & 0o100 if name in reward_names else 0))
    # Native readers take file locks. Only this owned copy may receive locks
    # and rebuildable caches; task facts below must remain byte-identical.
    scratch = out / ".native-prefix"
    shutil.copytree(prefix, scratch)
    state_before = prefix_facts(scratch)
    args = ["--pull", "never", "--platform", "linux/amd64", "--network", "none", "--read-only",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--pids-limit", "64",
            "--tmpfs", "/tmp:rw,nosuid,nodev,size=16m", "-w", "/app",
            "--mount", f"type=bind,src={app},dst=/app,readonly",
            "--mount", f"type=bind,src={scratch},dst=/root/.cord-plg",
            "--mount", f"type=bind,src={out},dst=/cord-export",
            "-e", "HOME=/root", "-e", "GIT_OPTIONAL_LOCKS=0", "-e", "GIT_CONFIG_COUNT=1",
            "-e", "GIT_CONFIG_KEY_0=safe.directory", "-e", "GIT_CONFIG_VALUE_0=/app",
            "-e", "PATH=/usr/local/bin:/usr/bin:/bin"]
    args += ["--entrypoint", "/root/.cord-plg/bin/cord-plg-native", image,
             "--prefix", "/root/.cord-plg", "--mode", "json", "--work-id", work,
             "export-experience", "--out", "/cord-export/task.jsonl", "--with-text"]
    terminal_report = None
    if terminal is not None:
        # Same stopped facts, same private prefix, read-only native operation.
        report_args = args[:-4] + ["report"]
        report = execution.in_container(report_args, cwd=run, timeout=remaining(30), env=clean_env())
        (out / "terminal-report.json").write_text(json.dumps(report, indent=2) + "\n")
        (out / "terminal-report.json").chmod(0o600)
        value = json.loads(report["stdout"]) if report["rc"] == 0 else {}
        if (report.get("timed_out") or report.get("cancelled") or report.get("container_cleanup") != "pass"
                or value.get("command") != "task_report" or value.get("result") != "pass"
                or value.get("work_id") != work):
            raise ValueError("abnormal terminal report unavailable")
        terminal_report = {"path": "terminal-report.json", "sha256": material_digest(out / "terminal-report.json")}
    result = execution.in_container(args, cwd=run, timeout=remaining(60), env=clean_env())
    (out / "native-export.json").write_text(json.dumps(result, indent=2) + "\n")
    (out / "native-export.json").chmod(0o600)
    state_preserved = state_before == prefix_facts(scratch)
    if (before != [material_digest(path) for path in inputs]
            or raw != material(run, "run.json", expected)
            or any(data != material(run, name, digest(data)) for name, data in files.items() if name != reward.CONFIG)):
        raise ValueError("original material changed during export")
    if not state_preserved:
        raise ValueError("native query changed task facts in its private copy")
    if result["rc"] != 0 or result.get("container_cleanup") != "pass":
        raise ValueError("native export did not pass; retained native-export.json")
    reply = json.loads(result["stdout"])
    records = [json.loads(line) for line in (out / "task.jsonl").read_text().splitlines() if line.strip()]
    if (reply.get("command") != "experience_export" or reply.get("result") != "pass"
            or reply.get("trajectories") != 1 or reply.get("redaction") != "with-text"
            or len(records) != 1 or records[0].get("schema") != "cord-experience/task-v1"
            or records[0].get("task", {}).get("work_id") != work):
        raise ValueError("native output is not the selected task")
    shutil.rmtree(scratch)
    names = [*files, "native-export.json", "task.jsonl"]
    if terminal_report:
        names.append(terminal_report["path"])
    if with_reward:
        projection, required = reward.project(out, meta, records[0])
        if required != reward_names | {reward.CONFIG}:
            raise ValueError("reward material inventory changed")
        (out / "reward.json").write_text(json.dumps(projection, sort_keys=True) + "\n")
        (out / "reward.json").chmod(0o600)
        names.append("reward.json")
    manifest = {"schema": "cord-environment-export/v2" if with_reward else "cord-environment-export/v1", "run_sha256": expected,
                "work_id": work, "image_id": image, "native_sha256": native_hash, "state_preserved": state_preserved,
                "task_file": "task.jsonl", "files": {name: material_digest(out / name) for name in names}}
    if with_reward:
        manifest["reward_sha256"] = manifest["files"]["reward.json"]
    if terminal_report:
        manifest["terminal_report"] = terminal_report
    (out / "environment-export.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    (out / "environment-export.json").chmod(0o600)
    return {"result": "pass", "scope": "export only; original task verdict unchanged",
            "work_id": work, "manifest_sha256": material_digest(out / "environment-export.json"),
            "output": str(out)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--run-sha256", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--with-text", action="store_true", required=True,
                        help="explicitly include private event bodies and original run records")
    parser.add_argument("--reward", action="store_true",
                        help="include independently recheckable fixed-contract quality projection")
    args = parser.parse_args()
    try:
        print(json.dumps(export_run(args.run, args.run_sha256, args.out, args.reward), sort_keys=True))
        return 0
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(json.dumps({"result": "failed", "scope": "export", "reason": str(exc)}, sort_keys=True))
        return 3
