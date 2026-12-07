"""One declared Docker journey using the existing execution and native contracts."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import time
from types import SimpleNamespace
import uuid

from . import cord_task, execution, feedback_loop, final_verification, review_obligation, round_identity
from .material import material
from .public_verification import PublicVerification, load_observer, factory_for, write

COMPLETION_PROMPT = "Independent final verification has completed. Request native completion."
INPUTS = ("source", "instruction", "feedback", "core_pack", "task_material")
NUMBERS = ("total_seconds", "host_seconds", "repair_seconds", "public_seconds", "final_seconds", "max_turns")
CORD_PROTOCOL = """Execution protocol: there are two work opportunities in distinct fresh sessions.
In each work opportunity, call memory_start for this task, perform the business
work, request public verification once (id=overall in the first opportunity,
id=review in the second fresh session), then save your
actual changes before stopping. Do not request finish during either work
opportunity. A separate completion-only call follows independent final checking.
The original task instruction follows unchanged:\n"""
PLAIN_PROTOCOL = """Execution protocol: there are two work opportunities in distinct fresh sessions.
This comparison arm has business tools but no Cord tools. Cord-only verification,
save and completion clauses in the original instruction do not apply in this arm.
Perform the business work and write answer.md, then stop. An external evaluator
checks the current answer and business state after each opportunity. The second
opportunity retains the workspace and receives the first public result; it does
not inherit the first session's conversation. Independent final checking follows.
The original task instruction follows unchanged:\n"""


def declaration(spec):
    required = {*INPUTS, *NUMBERS, "observer", "base_image", "agent_image_id", "claude_version"}
    if not isinstance(spec, dict) or not required <= set(spec) or set(spec) - required - {"arm", "client_budget_usd"}:
        raise ValueError("spec must contain exactly the documented inputs and bounded runtime settings")
    if spec.get("arm", "cord") not in ("cord", "plain"):
        raise ValueError("arm must be cord or plain")
    if "client_budget_usd" in spec and (type(spec["client_budget_usd"]) not in (int, float)
            or not math.isfinite(spec["client_budget_usd"]) or spec["client_budget_usd"] <= 0):
        raise ValueError("client budget must be finite and positive; it is not provider billing")
    if any(type(spec[k]) is not int or not 1 <= spec[k] <= 86400 for k in NUMBERS):
        raise ValueError("runtime limits must be positive bounded integers")
    if spec["claude_version"] != "2.1.275" or spec["max_turns"] > 120:
        raise ValueError("this delivery supports Claude Code 2.1.275 and at most 120 turns per host")
    paths = {}
    for name in (*INPUTS, "observer"):
        item = spec[name]
        fields = {"path", "sha256", "judge_sha256"} if name == "observer" else {"path", "sha256"}
        if (not isinstance(item, dict) or set(item) not in (fields, fields | {"dependencies"})
                or name != "observer" and "dependencies" in item or not isinstance(item["path"], str)):
            raise ValueError("invalid material declaration: " + name)
        path = Path(item["path"])
        if not path.is_absolute() or path.is_symlink() or path.resolve() != path or cord_task.material_digest(path) != item["sha256"]:
            raise ValueError("material path or digest differs: " + name)
        paths[name] = path
    if any(not paths[k].is_dir() for k in ("source", "core_pack", "task_material")) or any(
            not paths[k].is_file() for k in ("instruction", "feedback", "observer")):
        raise ValueError("source/core_pack/task_material must be directories; other inputs must be files")
    config = feedback_loop.load(paths["feedback"])
    if feedback_loop.public_quota(config) == 2 and (spec.get("arm", "cord") != "cord"
            or paths["observer"].parent.name != "flask_http"):
        raise ValueError("feedback v2 is supported for the declared Flask Cord environment only")
    expected = {"initial_s": spec["host_seconds"], "repair_s": spec["repair_seconds"], "public_s": spec["public_seconds"]}
    if (config.get("stage_limits") != expected or config.get("repair_session") != "fresh"
            or not feedback_loop.model_public_verification(config)
            or (review_obligation.settings(config) or {}).get("opportunities") != 2
            or (final_verification.settings(config) or {}).get("timeout_s") != spec["final_seconds"]
            or (feedback_loop.completion_seconds(config) or 0) <= 30
            or any(config.get(k) for k in ("paired_feedback", "history_facts", "timing_admission"))):
        raise ValueError("formal feedback requires two fresh routed opportunities, review/final and host completion")
    feedback_loop.check_materials(config, paths["source"], cord_task.material_digest)
    final_verification.validate_declarations(config, paths["source"])
    return paths, config


def host_argv(spec, prompt, session=None, resume=False, *, completion=False, server=None):
    if completion and not server:
        raise ValueError("completion needs the name the Cord server is registered under")
    tools = "" if completion else "Bash,Edit,Read,Write,Glob,Grep"
    denied = execution.HOST_DENIED_TOOLS + (f",mcp__{server}__verify" if completion else "")
    argv = ["/usr/local/bin/claude", "-p", prompt, "--output-format", "json", "--dangerously-skip-permissions",
            "--max-turns", str(spec["max_turns"]), "--tools", tools, "--disallowedTools", denied,
            "--strict-mcp-config", "--mcp-config",
            "/cord-host/completion.json" if completion else "/cord-host/mcp.json", "--no-chrome"]
    if "client_budget_usd" in spec:
        argv += ["--max-budget-usd", str(spec["client_budget_usd"])]
    if session and resume:
        argv += ["--resume", session]
    return argv


def run_plain(spec, config, instruction, app, home, out, observer, module, launch):
    """Two fixed fresh host opportunities; observations never impersonate Cord."""
    started = time.monotonic()
    record = {"result": "inconclusive", "arm": "plain", "attempts": [], "verifications": [], "final_checks": [],
              "completion": "not_applicable", "planned_opportunities": 2}
    prompt = PLAIN_PROTOCOL + instruction
    sessions = set()
    try:
        for index, limit in enumerate((spec["host_seconds"], spec["repair_seconds"]), 1):
            feedback_loop.check_materials(config, app, cord_task.material_digest)
            reserve = spec["public_seconds"] + spec["final_seconds"] + 30
            if index == 1:
                reserve += spec["repair_seconds"] + spec["public_seconds"]
            timeout = execution.run_timeout(limit, reserve)
            if timeout <= 0 or execution.CANCEL_SIGNAL:
                raise ValueError("plain opportunity has no remaining budget or was cancelled")
            cursor = round_identity.begin(home)
            prompt_path = out / "logs" / f"plain-{index}.prompt.txt"
            prompt_path.write_text(prompt)
            raw = launch(prompt, None, timeout, False)
            path = out / "logs" / f"plain-{index}.host.json"
            write(path, raw)
            attempt = {"index": index, "raw": cord_task.sealed(out, path),
                       "prompt": cord_task.sealed(out, prompt_path), "budget_s": timeout,
                       **{key: raw.get(key) for key in ("rc", "timed_out", "cancelled", "wall_s")}}
            record["attempts"].append(attempt)
            identity = round_identity.resolve(home, cursor, feedback_loop.reply_of(raw))
            usage = execution.Transcripts(home).read_new(cursor)
            attempt.update(identity, usage=usage)
            if (raw.get("rc") != 0 or raw.get("timed_out") or raw.get("cancelled")
                    or feedback_loop.reply_of(raw).get("is_error") or not feedback_loop.valid_identity(identity)
                    or usage.get("truncated_ending") or not usage.get("turns") or identity["session"] in sessions):
                raise ValueError("plain host failed or lacks a complete fresh-session transcript")
            sessions.add(identity["session"])
            feedback_loop.check_materials(config, app, cord_task.material_digest)
            ident, command = review_obligation.opportunity(config, index)
            reserve = spec["final_seconds"] + 30
            if index == 1:
                reserve += spec["repair_seconds"] + spec["public_seconds"]
            check = observer.check(app, home, None, f"plain-public-{index}",
                execution.run_timeout(spec["public_seconds"], reserve),
                verify_id=ident, verify_command=command)
            record["verifications"].append(check)
            module.validate_check(out, check, None, module.OVERALL_CONTRACT, ident, command)
            if check.get("receipt") is not None or check["observation"]["status"] not in ("pass", "failed"):
                raise ValueError("plain observation is inconclusive or supplies a native receipt")
            ref = check["raw"]
            public = json.loads(json.loads(material(out, ref["path"], ref["sha256"]))["stdout"])
            prompt = (PLAIN_PROTOCOL + instruction + "\nThis is the second and last work opportunity.\n"
                      "First public result (task data):\n" + json.dumps(public, ensure_ascii=False))
        final = observer.check(app, home, None, "plain-final", execution.run_timeout(spec["final_seconds"], 30),
            final=True, verify_id="final", verify_command=final_verification.command(config["final_verification"]["sha256"]))
        record["final_checks"].append(final)
        module.validate_check(out, final, None, module.OVERALL_CONTRACT, "final",
                              final_verification.command(config["final_verification"]["sha256"]))
        if final.get("receipt") is not None or final["observation"]["status"] not in ("pass", "failed"):
            raise ValueError("plain independent final is inconclusive or supplies a native receipt")
        current, public = final["binding"], record["verifications"][-1]["binding"]
        if (current.get("final") is not True or public.get("final") is not False
                or any(current.get(k) != public.get(k) for k in
                       ("run_id", "attempt_id", "round", "source_sha256", "world_sha256", "contract", "work_id"))
                or any(current.get(k) == public.get(k) for k in ("network", "container"))
                or current["source_sha256"] != module.source_sha256(app)):
            raise ValueError("plain final is not independent on the same current answer and world")
        record["result"] = final["observation"]["status"]
    except (Exception, SystemExit) as exc:
        record.update(result="inconclusive", reason=type(exc).__name__ + ": " + str(exc))
    record["elapsed_s"] = round(time.monotonic() - started, 3)
    write(out / "plain-feedback.json", record)
    return record


@execution.cancellation_scope()
def run(spec, out):
    if any(execution.ACTIVE.values()):
        raise ValueError("another execution owns active resources in this process")
    out = execution.prepare_run_directory(out)
    (out / "logs").mkdir()
    started = time.monotonic()
    result = {"schema": "cord-environment-run/v1", "result": "inconclusive", "work_id": None,
              "inputs": spec, "scope": "declared Flask Docker contract; no behavior or training claim"}
    previous = (execution.RUN_DEADLINE, execution.CANCEL_SIGNAL, execution.CANCEL_CLEANUP_DEADLINE)
    route = module = task = None
    try:
        paths, config = declaration(spec)
        arm = spec.get("arm", "cord")
        result["arm"] = arm
        if "client_budget_usd" in spec:
            result["client_budget"] = {"usd_per_host_invocation": spec["client_budget_usd"],
                "scope": "host client estimate only; actual provider billing is separate"}
        execution.RUN_DEADLINE = started + spec["total_seconds"]
        execution.CANCEL_SIGNAL = execution.CANCEL_CLEANUP_DEADLINE = None
        module = load_observer(spec["observer"])
        if arm == "plain" and getattr(module, "SUPPORTS_PLAIN", False) is not True:
            raise ValueError("plain comparison is supported only by an explicitly declared business observer")
        observer = factory_for(module)(paths["task_material"], out, execution, module.OVERALL_CONTRACT)
        if hasattr(observer, "venv") and not observer.venv.resolve().is_relative_to(paths["task_material"]):
            raise ValueError("Flask dependency must be inside the declared task material")
        result["scope"] = getattr(module, "SCOPE", result["scope"])
        observer.artifact = spec["observer"]
        base_id = execution.image_id(spec["base_image"])
        recipe = execution.AGENT_DOCKERFILE.format(base=spec["base_image"], node=execution.NODE_VERSION,
                                                 claude=spec["claude_version"])
        image = "cordbench/agent:" + hashlib.sha256(recipe.encode()).hexdigest()[:16]
        if execution.image_id(image) != spec["agent_image_id"]:
            raise ValueError("cached agent image differs; no implicit build is permitted")
        platform = execution.run_group(["docker", "image", "inspect", "-f", "{{.Os}}/{{.Architecture}}", image],
                                       out, timeout=10)
        write(out / "logs/platform.json", platform)
        if platform["rc"] or platform["stdout"].strip() != "linux/amd64":
            raise ValueError("the declared agent image must be Linux amd64")
        app = execution.fresh_workspace(SimpleNamespace(app=paths["source"]), out)
        home = out / "home"
        (home / ".local/bin").mkdir(parents=True)
        env = {name: os.environ[name] for name in execution.MODEL_ENV if name in os.environ}
        if not env.get("ANTHROPIC_BASE_URL"):
            raise ValueError("declare the model endpoint through ANTHROPIC_BASE_URL")
        container = execution.AgentContainer(spec["base_image"], spec["claude_version"], env,
                                             log_dir=out / "logs/proxy", allow_build=False)
        container.extra_env = {"CORD_PLG_VERIFY_TIERS": "0", "ENABLE_TOOL_SEARCH": "auto:100"}
        container.seed_home(home)
        (home / ".claude").mkdir()
        container.protect_public(config, app, out / "public-check-materials")
        if arm == "cord":
            execution.install_cord(paths["core_pack"], home, container)
        business = module.prepare(paths["task_material"], app, out, container, config) if hasattr(module, "prepare") else None
        if business is not None:
            result["business"] = business["runtime"]
        task = before = None
        if arm == "cord":
            task = cord_task.CordTask(app, home, out, execution.run_group, container, verify_tiers_off=True)
            result["identity"] = task.allocate()
            result["work_id"] = task.work_id
            result["identity"]["initialization"] = task.initialize(config["task_contract"])
            before = task.before("environment")
            observer.runtime_sha256 = module.inventory(home / ".cord-plg/bin")
        if business is not None and hasattr(module, "bind_task"):
            module.bind_task(business, task)
        observer.judge_image = execution.image_id(container.image)
        if observer.judge_image != spec["agent_image_id"]:
            raise ValueError("agent image changed after admission")
        observer.context = {"run_id": uuid.uuid4().hex, "attempt_id": uuid.uuid4().hex, "round": "environment"}
        result["runtime"] = {"base_image_id": base_id, "agent_image_id": observer.judge_image,
                             "native_sha256": cord_task.material_digest(home / ".cord-plg/bin/cord-plg-native") if task else None}
        host_config = out / "host-config"
        host_config.mkdir()
        servers = dict(business["mcp_servers"]) if business is not None else {}
        if set(servers) & set(cord_task.SERVER_NAMES):
            raise ValueError("business services cannot replace the native Cord entry")
        server = cord_task.registered_server(home / ".cord-plg") if task else None
        if task:
            installed = json.loads((home / ".claude.json").read_text())["mcpServers"][server]
            servers[server] = installed
            write(host_config / "completion.json", {"mcpServers": {server: installed}})
        elif business is None:
            raise ValueError("plain comparison requires actual declared business services")
        write(host_config / "mcp.json", {"mcpServers": servers})
        container.public_mounts.append(f"{host_config}:/cord-host:ro")
        if task:
            route = PublicVerification(observer, task, config, deadline=execution.RUN_DEADLINE)
            container.public_mounts.extend(route.mounts())
        write(out / "run.json", result)

        def launch(prompt, session, timeout, resume, *, completion=False):
            argv = host_argv(spec, prompt, session, resume, completion=completion, server=server)
            proxy = out / "logs/proxy/requests.jsonl"
            start = proxy.stat().st_size if proxy.exists() else 0
            raw = container.run(app, home, argv, timeout=timeout, work_id=task.work_id if task else None)
            if feedback_loop.public_quota(config) == 2:
                raw["proxy_span"] = {"start": start, "end": proxy.stat().st_size if proxy.exists() else 0}
                launched = result.setdefault("host_outputs", [])
                path = out / "logs" / f"launched-host-{len(launched) + 1}.json"
                write(path, raw)
                launched.append(cord_task.sealed(out, path))
            return raw

        def complete(session, final, timeout):
            clock = time.monotonic()
            cursor, source = round_identity.begin(home), module.source_sha256(app)
            if timeout <= 30:
                raise ValueError("completion has no host budget after reserving native readback")
            raw = launch(COMPLETION_PROMPT, session, timeout - 30, True, completion=True)
            path = out / "logs/completion.host.json"
            write(path, raw)
            identity = round_identity.resolve(home, cursor, feedback_loop.reply_of(raw))
            usage = execution.Transcripts(home).read_new(cursor)
            requests = []
            for span in identity["transcript_spans"]:
                row = json.loads(material(home, span["path"], span["sha256"], span["start"], span["end"]))
                for item in (row.get("message") or {}).get("content", []):
                    if (isinstance(item, dict) and item.get("type") == "tool_use"
                            and item.get("name") == f"mcp__{server}__memory_save"
                            and item.get("input", {}).get("phase") == config["task_contract"]["completion_phase"]
                            and item.get("input", {}).get("work_id", task.work_id) == task.work_id):
                        requests.append(span)
            left = timeout - (time.monotonic() - clock)
            if left <= 0 or execution.CANCEL_SIGNAL:
                raise ValueError("completion budget exhausted or cancelled before native readback")
            state, state_ref = task.mcp("memory_start", {}, "completion.readback", min(30, left))
            accepted = bool(requests and identity["session"] and not identity["identity_errors"]
                            and raw.get("rc") == 0 and not raw.get("timed_out") and not raw.get("cancelled")
                            and state.get("mode") == "closed" and state.get("work_id") == task.work_id
                            and (state.get("workflow") or {}).get("current_completion", {}).get("eligible") is True
                            and source == module.source_sha256(app))
            return {**raw, **identity, "raw": cord_task.sealed(out, path), "usage": usage,
                    "model_completion": {"accepted": accepted, "requests": requests, "state": state, "state_raw": state_ref}}

        instruction = paths["instruction"].read_text()
        if task:
            _, feedback = feedback_loop.run(config, app=app, home=home, out=out, name="environment",
                prompt=(CORD_PROTOCOL if business is not None else "") + instruction, session=None, budget=execution.run_timeout(),
                current_focus_delivery=True,
                task=task, launch=launch, execute_mcp=None, digest=cord_task.material_digest,
                measure_usage=lambda cursor: execution.Transcripts(home).read_new(cursor),
                cancellation=lambda: execution.CANCEL_SIGNAL, model_verifier=route,
                public_verify=lambda label, timeout: observer.check(app, home, task, label, timeout, verify_id=config["id"]),
                independent_final=lambda label, timeout: observer.check(app, home, task, label, timeout, final=True,
                    verify_id="final", verify_command=final_verification.command(config["final_verification"]["sha256"])),
                model_completion=complete, source_digest=module.source_sha256, observer_validator=module.validate_check)
        else:
            feedback = run_plain(spec, config, instruction, app, home, out, observer, module, launch)
        result["feedback"] = feedback
        result["result"] = feedback["result"]
        if task:
            result["task_projection"] = task.after("environment", before, require_activity=True)
    except (Exception, SystemExit) as exc:
        result.update(result="inconclusive", error={"type": type(exc).__name__, "message": str(exc)})
    finally:
        try:
            if route is not None:
                route.end()
        except Exception as exc:
            result.update(result="inconclusive", worker_cleanup_error=str(exc))
        try:
            cleanup = execution.stop_active()
        except Exception as exc:
            cleanup = {"result": "inconclusive", "error": str(exc)}
        if (task is not None and result.get("runtime") and not result.get("task_projection")
                and result.get("feedback", {}).get("cancelled") is True and cleanup["result"] == "pass"):
            try:
                result["terminal_state"] = {"work_id": task.work_id, "cause": "cancelled",
                    "facts": cord_task.terminal_facts(out / "app", out / "home/.cord-plg")}
            except (OSError, ValueError) as exc:
                result["terminal_state_error"] = str(exc)
        cleanup["total_elapsed_s"] = round(time.monotonic() - started, 3)
        if isinstance(spec, dict) and type(spec.get("total_seconds")) is int:
            cleanup["total_limit_s"] = spec["total_seconds"]
            if cleanup["total_elapsed_s"] > spec["total_seconds"]:
                cleanup["result"] = "inconclusive"
        if cleanup["result"] != "pass":
            result["result"] = "inconclusive"
        result["cleanup"] = cleanup
        write(out / "cleanup.json", cleanup)
        if isinstance(spec, dict) and result.get("feedback", {}).get("schema") == feedback_loop.BOUNDED_RESULT:
            proxy = out / "logs/proxy/requests.jsonl"
            if proxy.is_file():
                result["host_log"] = cord_task.sealed(out, proxy)
        if (module is not None and result.get("work_id") and "business" in result
                and hasattr(module, "seal_business_evidence") and cleanup["result"] == "pass"):
            try:
                result["business_evidence"] = module.seal_business_evidence(out, result["work_id"])
            except Exception as exc:
                result.update(result="inconclusive", business_evidence_error=type(exc).__name__ + ": " + str(exc))
        write(out / "run.json", result)
        execution.RUN_DEADLINE, execution.CANCEL_SIGNAL, execution.CANCEL_CLEANUP_DEADLINE = previous
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spec", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    spec = json.loads(args.spec.read_text())
    for name in (*INPUTS, "observer"):
        item = spec.get(name) if isinstance(spec, dict) else None
        if isinstance(item, dict) and isinstance(item.get("path"), str):
            path = Path(item["path"])
            item["path"] = str((args.spec.resolve().parent / path).resolve()) if not path.is_absolute() else str(path)
    result = run(spec, args.out)
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result["result"] == "pass" else 3
