"""Bounded public-check feedback opportunities; Cord owns receipts and workflow.

This is a Runner scheduling policy, not a task verdict or a workflow machine.
The external judge is never called here and its output never enters a prompt.
"""
import hashlib
import json
import math
import re
import time
from pathlib import Path

from . import cord_task
from . import round_identity
from . import review_obligation
from . import final_verification

SCHEMA = "cord-runner-feedback/v1"
RESULT_SCHEMA = "cord-runner-feedback-result/v1"
BOUNDED_SCHEMA = "cord-runner-feedback/v2"
BOUNDED_RESULT = "cord-runner-feedback-result/v2"
VERIFY_CLEANUP_S = 7  # native TERM grace (5s), plus transport/Runner cleanup
USAGE_FIELDS = ("turns", "tool_calls", "compactions", "input_tokens", "output_tokens",
                "cache_read_input_tokens", "cache_creation_input_tokens")


def stage_limits(config):
    limits = config.get("stage_limits")
    if limits is not None and (not isinstance(limits, dict)
            or set(limits) != {"initial_s", "repair_s", "public_s"}
            or any(type(v) is not int or v <= 0 for v in limits.values())):
        raise ValueError("stage_limits needs positive integer initial_s, repair_s and public_s")
    if "stage_limits" in config and limits is None:
        raise ValueError("stage_limits must be an object")
    return limits

def paired_feedback(config):
    mode = config.get("paired_feedback")
    if "paired_feedback" in config and mode not in ("on", "off"):
        raise ValueError("paired_feedback must be on or off")
    return mode

def task_contract(config):
    value = config.get("task_contract")
    if value is None:
        if "task_contract" in config or "repair_session" in config:
            raise ValueError("repair session requires an explicit task contract")
        return None
    if (not isinstance(value, dict) or set(value) != {"objective", "constraints", "initial_phase", "completion_phase"}
            or any(not isinstance(value[k], str) or not value[k].strip()
                   for k in ("objective", "initial_phase", "completion_phase"))
            or not isinstance(value["constraints"], list) or not value["constraints"]
            or any(not isinstance(v, str) or not v.strip() for v in value["constraints"])
            or not config.get("id") or "cord-workflow.json" not in config["materials"]
            or "repair_session" in config and config["repair_session"] != "fresh"):
        raise ValueError("invalid task contract")
    return value

def model_public_verification(config):
    value = config.get("model_public_verification", False)
    if type(value) is not bool or value and (not task_contract(config) or not stage_limits(config)):
        raise ValueError("model public verification requires a task contract and stage limits")
    return value

def history_enabled(config):
    value = config.get("history_facts", False)
    if type(value) is not bool or value and not model_public_verification(config):
        raise ValueError("history facts require the declared model public route")
    return value

def completion_seconds(config):
    value = config.get("model_completion_s")
    if "model_completion_s" in config and (type(value) is not int or not 0 < value <= 600
            or not config.get("final_verification")):
        raise ValueError("model completion needs a bounded interval after independent final")
    return value

def host_attempts(record):
    """Completion is spent host work, not another implementation opportunity."""
    return record["attempts"] + record.get("completion_hosts", [])

def current_focus(state, work_id):
    """Transport one native observation, not a second eligibility decision.

    The bounded body carries durable requirements and detail navigation; the
    whole workflow also carries completion blockers beyond the next phase.
    Full original responses remain sealed by CordTask.
    """
    view = state.get("agent_view", {})
    continuation = state.get("continuation", {})
    text = view.get("text")
    workflow = state.get("workflow")
    if (not work_id or state.get("work_id") != work_id or state.get("result") != "ready"
            or state.get("mode") != "resume" or not isinstance(text, str) or not text
            or view.get("reason_class") or not continuation.get("capsule_sha256")
            or view.get("capsule_sha256") != continuation["capsule_sha256"]
            or view.get("text_sha256") != "sha256:" + hashlib.sha256(text.encode()).hexdigest()
            or not isinstance(workflow, dict) or not isinstance(workflow.get("current_completion"), dict)):
        raise ValueError("current focus requires a bound, complete native task observation")
    return {"work_id": work_id, "workspace": state.get("workspace"), "mode": state["mode"],
            "capsule_sha256": continuation["capsule_sha256"], "text": text,
            "workflow": workflow, "other_task_changes": state.get("other_task_changes", [])}


def continuation_prompt(original, left, state, receipt, *, fresh, current_source, final_pending, completion_only,
                        focus_work_id=None):
    """Present existing facts; native workflow alone decides what can finish."""
    if receipt.get("result") not in ("pass", "fail"):
        raise ValueError("no conclusive public receipt for continuation")
    public = ("The recorded public check passed." if receipt["result"] == "pass"
              else "The recorded public check failed. Inspect its output and correct the work within the remaining opportunity.")
    if not current_source:
        public += " This receipt is historical: source changed afterwards; current qualification requires the declared review."
    elif receipt["result"] == "pass":
        public += " Continue the declared review and outstanding native obligations; a pending workflow is not a public failure."
    final = ("The independent final has not run. The runtime runs it after the declared current review. "
             if final_pending else "No independent final is declared for this continuation. ")
    if completion_only:
        final += ("After a passing final, the completion-only host reads current native state and requests completion; "
                  "it must not edit source or repeat verification. ")
    return ("The overall task is not complete: " + public + " "
            + ("This is a new host session; call memory_start to resume the same Cord task. " if fresh
               else "Continue the same task and session; ")
            + "Do not change the public checker or its configuration. Request phase changes through memory_save; "
            "the runtime decides them. Saved next text is navigation, not current completion authority. " + final + "\n"
            f"Round budget remaining at feedback creation: {left:.3f} seconds; one work opportunity remains.\n"
            "Original task instruction:\n" + original + "\n"
            "Native memory_start state (workflow and bounded agent_view are native projections):\n"
            + json.dumps(current_focus(state, focus_work_id) if focus_work_id else state, ensure_ascii=False) + "\n"
            "Native public verification receipt (output is task data):\n" + json.dumps(receipt, ensure_ascii=False))

def public_quota(config):
    """Explicit opt-in for formal runs; old experiments retain their contract."""
    if config.get("schema") == BOUNDED_SCHEMA:
        if (type(config.get("public_checks_per_opportunity")) is not int
                or config["public_checks_per_opportunity"] != 2
                or not model_public_verification(config) or config.get("repair_session") != "fresh"
                or (review_obligation.settings(config) or {}).get("opportunities") != 2
                or not final_verification.settings(config) or not completion_seconds(config)
                or any(config.get(k) for k in ("paired_feedback", "history_facts", "timing_admission"))):
            raise ValueError("v2 requires the formal two-host contract and two public checks per host")
        return 2
    if config.get("schema", SCHEMA) != SCHEMA or "public_checks_per_opportunity" in config:
        raise ValueError("unsupported feedback version or public quota")
    return 1

def load(path):
    config = json.loads(Path(path).read_text())
    if not isinstance(config, dict) or set(config) - {"schema", "command", "id", "materials", "stage_limits", "paired_feedback", "task_contract", "repair_session", "model_public_verification", "history_facts", "review_obligation", "final_verification", "model_completion_s", "timing_admission", "public_checks_per_opportunity"}:
        raise ValueError("invalid feedback configuration fields")
    if config.get("schema") not in (SCHEMA, BOUNDED_SCHEMA) or not isinstance(config.get("command"), str) or not config["command"].strip():
        raise ValueError("feedback needs its version and a fixed command")
    materials = config.get("materials")
    if not isinstance(materials, dict) or not materials:
        raise ValueError("feedback needs the complete public-check material inventory")
    for name, digest in materials.items():
        p = Path(name)
        if not name or p.is_absolute() or ".." in p.parts or p.as_posix() != name or name == "." \
                or not isinstance(digest, str) or not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("invalid feedback material path/digest")
    if "id" in config and (not isinstance(config["id"], str) or not config["id"].strip()
                           or ".cord/verify.json" not in materials):
        raise ValueError("feedback id needs a pinned .cord/verify.json and a nonempty id")
    stage_limits(config)
    paired_feedback(config)
    task_contract(config)
    model_public_verification(config)
    history_enabled(config)
    review_obligation.settings(config)
    final_verification.settings(config)
    completion_seconds(config)
    public_quota(config)
    if "timing_admission" in config and config["timing_admission"] is not True:
        raise ValueError("timing admission must be explicitly enabled")
    return config

def check_materials(config, app, digest):
    app = Path(app).resolve()
    for name, expected in config["materials"].items():
        path = app / name
        if not path.resolve().is_relative_to(app) or any(p.is_symlink() for p in [path, *path.parents] if p != app.parent):
            raise ValueError("feedback checker contains an unsafe path: " + name)
        if path.is_dir() and any(p.is_symlink() for p in path.rglob("*")):
            raise ValueError("feedback checker contains a symlink: " + name)
        if digest(path) != expected:
            raise ValueError("feedback checker material changed: " + name)

def reply_of(result):
    try:
        value = json.loads(result["stdout"].strip().splitlines()[-1])
        return value if isinstance(value, dict) else {}
    except (ValueError, IndexError):
        return {}

def valid_identity(identity):
    return bool(identity.get("session") and not identity.get("identity_errors")
                and identity.get("transcript_spans")
                and identity.get("session_reason") in ("reply_and_transcript", "transcript_only"))

def check_usage(record, row):
    """Compare already measured disjoint attempt/root increments; no estimation."""
    if row.get("usage_valid") is not True:
        if record["result"] != "inconclusive":
            raise ValueError("feedback root transcript usage is unknown")
        return
    attempts = host_attempts(record)
    for field in USAGE_FIELDS:
        values = [a.get("usage", {}).get(field) for a in attempts]
        total = row.get(field)
        if not values or any(type(v) is not int or v < 0 for v in values) or type(total) is not int or total < 0:
            raise ValueError("feedback attempt/root usage is unknown: " + field)
        if sum(values) != total:
            raise ValueError("feedback attempt and root transcript usage differ: " + field)

def run(config, *, app, home, out, name, prompt, session, budget, task, launch, execute_mcp,
        digest, measure_usage, expected_session=None, forbidden_sessions=(), clock=time.monotonic,
        cancellation=lambda: None, public_verify=None, model_verifier=None, independent_final=None,
        model_completion=None, source_digest=None, observer_validator=None,
        history_facts=None, repair_prompt=None, timing_check=None, current_focus_delivery=False):
    """Return the final host reply plus lossless attempts, using one deadline.

    launch(prompt, session, timeout, force_resume) calls the ordinary host path.
    Public checker inventory completeness is a responsibility of the fixed task
    configuration; arbitrary process/environment tampering is outside this mode.
    """
    started = clock()
    deadline = started + budget
    record = {"schema": RESULT_SCHEMA, "result": "inconclusive", "reason": None,
              "attempts": [], "verifications": [], "workflow": [], "failed_queries": [], "budget_s": budget,
              "cleanup_reserve_s": VERIFY_CLEANUP_S}
    result = {"rc": None, "stdout": "", "stderr": "", "wall_s": 0.0, "timed_out": False}

    def remaining(reserve=0):
        signal = cancellation()
        if signal:
            record.update(cancelled=True, signal=signal)
            result.update(cancelled=True, signal=signal)
            raise ValueError("round cancelled; no subsequent action launched")
        left = deadline - clock() - reserve
        if left <= 0:
            raise ValueError("round budget exhausted; no subsequent action launched")
        return left

    try:
        quota = public_quota(config)
        bounded = quota == 2
        focused = bounded or current_focus_delivery
        if focused and (not task_contract(config) or paired_feedback(config)):
            raise ValueError("current focus delivery requires an unpaired native task contract")
        if bounded:
            record.update(schema=BOUNDED_RESULT, public_checks=[])
            prompt += ("\nThis formal run allows at most two new public verifications in each of two work hosts. "
                       "After a failure you may edit the source and verify again with a new request_id. "
                       "Reusing an identical request_id retrieves its original receipt and consumes no new check. "
                       "A receipt qualifies only its checked basis; finish editing before your last verification. "
                       "Save unfinished obligations and the next action before the host ends.\n")
        if config.get("timing_admission") and timing_check is None:
            raise ValueError("timing admission provider is missing")
        if config.get("paired_feedback") and repair_prompt is None:
            raise ValueError("paired comparison prompt provider is missing")
        if model_public_verification(config) and source_digest is None:
            raise ValueError("current source digest provider is missing")
        if final_verification.settings(config) and observer_validator is None:
            raise ValueError("final observation validator is missing")
        limits = stage_limits(config)
        pairing = paired_feedback(config)
        contract = task_contract(config)
        fresh_repair = config.get("repair_session") == "fresh"
        routed = model_public_verification(config)
        historical = history_enabled(config)
        obligation = review_obligation.settings(config)
        final_contract = final_verification.settings(config)
        completion_s = completion_seconds(config)
        if config.get("timing_admission") and execute_mcp is None:
            raise ValueError("timing admission requires the native read-only transport")
        if bool(completion_s) != (model_completion is not None):
            raise ValueError("model completion callback is missing or undeclared")
        if completion_s:
            record.update(model_completion_s=completion_s, completion_hosts=[])
        if bool(final_contract) != (independent_final is not None):
            raise ValueError("independent final observer is missing or undeclared")
        if final_contract:
            final_verification.validate_declarations(config, app)
            record.update(final_verification=final_contract, final_checks=[], before_final=[])
        opportunities = obligation["opportunities"] if obligation else 2
        if obligation:
            record["review_obligation"] = obligation
        if historical:
            if history_facts is None:
                raise ValueError("history projection provider is missing")
            record["history_facts"] = {"baseline": {"snapshot": history_facts.source_snapshot(app)}, "sessions": []}
        if routed != (model_verifier is not None):
            raise ValueError("model public verification route is missing or undeclared")
        if routed:
            record["model_public_verification"] = True
        if contract:
            record.update(task_contract=contract, repair_session=config.get("repair_session"), completions=[])
        if limits:
            record["stage_limits"] = limits
        if pairing:
            record.update(paired_feedback=pairing, planned_opportunities=2,
                          feedback_access="automatic_push_and_query" if pairing == "on" else "on_demand_query")
        if historical:
            if public_verify is None:
                raise ValueError("historical baseline requires an independent public observation")
            baseline_check = public_verify(f"{name}.history.baseline", min(limits["public_s"], remaining()))
            if (baseline_check.get("observation", {}).get("status") not in ("pass", "failed")
                    or history_facts.source_snapshot(app) != record["history_facts"]["baseline"]["snapshot"]):
                raise ValueError("historical baseline is unbound or inconclusive; model not launched")
            record["history_facts"]["baseline"].update(verification=baseline_check,
                                                       evidence=baseline_check.get("evidence"))
            record["history_facts"]["contract"] = baseline_check["binding"]["contract"]
        for index in range(1, opportunities + 1):
            check_materials(config, app, digest)
            remaining()
            if config.get("timing_admission") and record["attempts"]:
                timing_check(home, out, record, task, f"{name}.before-host-{index}",
                                 execute_mcp, min(30, remaining()))
            source_before = history_facts.source_snapshot(app) if historical else None
            stem = f"{name}.feedback.attempt-{index}"
            prompt_path = out / "logs" / (stem + ".prompt.txt")
            prompt_path.write_text(prompt)
            cursor = round_identity.begin(home)
            # These are allocations within the existing round deadline, not
            # independent deadlines or a second task/workflow state owner.
            reserve = (limits["public_s"] + VERIFY_CLEANUP_S + (30 if contract else 0)) if limits else 0
            if limits and index == 1 and opportunities == 2:
                reserve = limits["repair_s"] + 2 * reserve
            if final_contract:
                reserve += final_contract["timeout_s"] + 30 + VERIFY_CLEANUP_S
            reserve += completion_s or 0
            left = remaining()
            timeout = min(limits["initial_s" if index == 1 else "repair_s"],
                          remaining(reserve)) if limits else left
            allocation = {"timeout_s": timeout, "remaining_s": left, "reserve_s": reserve}
            if routed:
                if obligation:
                    model_verifier.begin(f"{name}.feedback.public-{index}", opportunity=index)
                else:
                    model_verifier.begin(f"{name}.feedback.public-{index}")
            routing_error = None
            try:
                current = {**launch(prompt, None if fresh_repair and index == 2 else session,
                                   timeout, index == 2 and not fresh_repair), "budget": allocation}
            finally:
                if routed:
                    try:
                        model_verifier.end()
                    except (ValueError, OSError, KeyError, TypeError) as exc:
                        routing_error = str(exc)
            if routing_error:
                current["public_verification_cleanup_error"] = routing_error
            output_path = out / "logs" / (stem + ".json")
            # Persist spent work before any transcript parsing can fail.
            output_path.write_text(json.dumps(current, indent=1))
            identity = {"session": None, "session_reason": "not_resolved", "identity_errors": [],
                        "transcript_spans": [], "reply_candidates": [], "transcript_candidates": []}
            usage = {}
            attempt = {"index": index, "prompt": cord_task.sealed(out, prompt_path),
                       "output": cord_task.sealed(out, output_path), **identity, "usage": usage,
                       "budget": allocation,
                       **{k: current[k] for k in ("rc", "timed_out", "wall_s")}}
            record["attempts"].append(attempt)
            result = {**current, "wall_s": round(sum(a["wall_s"] for a in record["attempts"]), 3),
                      "timed_out": any(a["timed_out"] for a in record["attempts"])}
            if current.get("cancelled"):
                record.update(cancelled=True, signal=current.get("signal"))
                raise ValueError("host attempt cancelled; no subsequent action launched")
            reply = reply_of(current)
            try:
                identity = round_identity.resolve(home, cursor, reply)
                if not identity["identity_errors"]:
                    usage = measure_usage(cursor)
            except (ValueError, OSError, KeyError, TypeError) as exc:
                identity["identity_errors"].append(str(exc))
                raise ValueError("host transcript/usage unavailable: " + str(exc)) from exc
            finally:
                output_path.write_text(json.dumps({**current, "identity": identity, "usage": usage}, indent=1))
                attempt.update(identity, usage=usage, output=cord_task.sealed(out, output_path))
            if routing_error:
                raise ValueError("model public verification cleanup failed: " + routing_error)
            if current["rc"] != 0 or current["timed_out"] or reply.get("is_error"):
                raise ValueError("host attempt failed or timed out")
            if usage.get("truncated_ending"):
                raise ValueError("host attempt ended with a truncated transcript")
            if not valid_identity(identity):
                raise ValueError("host attempt has no verified root session; cannot continue")
            if index == 1 and (identity["session"] in forbidden_sessions
                               or expected_session and identity["session"] != expected_session):
                raise ValueError("initial host session conflicts with the round protocol")
            if index == 2 and (identity["session"] == session if fresh_repair else identity["session"] != session):
                raise ValueError("repair violates the declared session protocol")
            session = identity["session"]
            check_materials(config, app, digest)
            if not focused:
                state, state_ref = task.mcp("memory_start", {}, f"{name}.feedback.state-{index}",
                                            timeout=min(30, remaining()), execute=execute_mcp)
                record["workflow"].append({"raw": state_ref, "value": state.get("workflow"), "state": state})
            # Reserve for native cleanup. External cancellation is propagated
            # to the MCP owner, which cleans its ordinary verifier group.
            future = (limits["repair_s"] + limits["public_s"] + VERIFY_CLEANUP_S
                      + (60 if contract else 0)
                      if limits and index == 1 and opportunities == 2 else 0)
            left = remaining()
            timeout_s = min(3600, math.floor(remaining(future + VERIFY_CLEANUP_S)),
                            limits["public_s"] if limits else 3600)
            if timeout_s < 1:
                raise ValueError("round budget cannot cover public verification and cleanup")
            arguments = {"command": config["command"], "timeout_s": timeout_s}
            if "id" in config:
                arguments["id"] = config["id"]
            transport_timeout = (min(timeout_s + (0 if public_verify else VERIFY_CLEANUP_S),
                                     remaining(future)) if limits else remaining())
            allocation = {"timeout_s": transport_timeout, "remaining_s": left,
                          "reserve_s": future}
            if not public_verify:
                allocation["command_timeout_s"] = timeout_s
            if routed:
                if bounded:
                    collection = model_verifier.collect_all()
                    record["public_checks"].append({"index": index, "checks": collection})
                    if not 1 <= len(collection) <= quota:
                        raise ValueError("model opportunity lacks a conclusive bounded public check")
                    check = collection[-1]
                else:
                    check = model_verifier.collect()
                receipt = check["receipt"]
                allocation["execution_scope"] = "inside_model_opportunity"
            elif public_verify:
                check = public_verify(f"{name}.feedback.public-{index}", transport_timeout)
                receipt = check["receipt"]
            else:
                receipt, raw_ref = task.mcp("verify", arguments, f"{name}.feedback.public-{index}",
                                            timeout=transport_timeout, execute=execute_mcp)
                check = {"raw": raw_ref, "receipt": receipt}
            record["verifications"].append({"index": index, **check, "budget": allocation})
            if historical:
                facts = record["history_facts"]
                source_after = history_facts.source_snapshot(app)
                if index == 1 and source_before == source_after and "verification" not in facts["baseline"]:
                    facts["baseline"]["verification"] = check
                facts["sessions"].append({"index": index, "session": session,
                    "identity_errors": identity["identity_errors"], "session_reason": identity["session_reason"],
                    "before": source_before, "after": source_after, "verification": check,
                    "evidence": [attempt["output"], *identity["transcript_spans"]]})
                facts["projection"] = history_facts.project(baseline=facts["baseline"], sessions=facts["sessions"],
                    work_id=task.work_id, observation_cutoff="public", contract=facts.get("contract", history_facts.http.OVERALL_CONTRACT))
                path = out / "logs" / f"{name}.history-{index}.json"
                path.write_text(json.dumps(facts, ensure_ascii=False, indent=2))
                attempt["history_ref"] = cord_task.sealed(out, path)
            remaining()
            check_materials(config, app, digest)
            if receipt.get("recording", {}).get("status") != "recorded":
                raise ValueError("public verification ran but its native recording did not succeed")
            if receipt.get("timed_out"):
                raise ValueError("public verification timed out")
            if public_verify and check["observation"]["status"] == "inconclusive":
                raise ValueError("external public observation is inconclusive; no repair or final judge")
            if receipt.get("result") not in ("pass", "fail") or type(receipt.get("exit_code")) is not int \
                    or (receipt["result"] == "pass") != (receipt["exit_code"] == 0):
                raise ValueError("public verification returned an inconsistent receipt")
            if clock() > deadline:
                raise ValueError("round deadline crossed during cleanup; no subsequent action launched")
            current_source = not routed or source_digest(app) == check["binding"]["source_sha256"]
            if routed:
                if not current_source and not bounded and not ((obligation or pairing) and index < opportunities):
                    # A frozen remaining review permits recovery in formal and
                    # comparison runs alike; this receipt remains historical.
                    # No remaining review may qualify changed source or add a
                    # new opportunity. Native completion still owns eligibility.
                    raise ValueError("source changed after the model public verification; current qualification requires a new review")
            accepted = True
            if contract and (not pairing or index == 2):
                if final_contract and index == opportunities and (not bounded or current_source and receipt["result"] == "pass"):
                    # Native refusal proves that a public pass alone did not
                    # close this newly allocated final-required task. The
                    # supervisor cannot replace this decision with a flag.
                    pending = task.completion(contract, f"{name}.feedback.before-final-{index}",
                                              min(30, remaining()), execute_mcp)
                    record["before_final"].append(pending)
                    if pending["accepted"] or pending["state"].get("mode") == "closed":
                        raise ValueError("native task completed before its independent final")
                    check_materials(config, app, digest)
                    final = independent_final(f"{name}.feedback.final-{index}",
                                              min(final_contract["timeout_s"], remaining(30 + VERIFY_CLEANUP_S + (completion_s or 0))))
                    record["final_checks"].append({"index": index, **final})
                    final_verification.validate_check(out, final, check, task.work_id,
                                                       check["binding"]["contract"], config, observer_validator=observer_validator)
                    if (final["receipt"].get("recording", {}).get("status") != "recorded"
                            or final["observation"].get("status") not in ("pass", "failed")
                            or final["receipt"].get("timed_out") or final["receipt"].get("cancelled")):
                        raise ValueError("independent final is not a conclusive recorded observation")
                    check_materials(config, app, digest)
                    if completion_s and final["observation"]["status"] == "pass":
                        if config.get("timing_admission"):
                            timing_check(home, out, record, task, f"{name}.before-completion",
                                             execute_mcp, min(30, remaining()))
                        host = model_completion(session, final, min(completion_s, remaining(30 + VERIFY_CLEANUP_S)))
                        record["completion_hosts"].append(host)
                        result["wall_s"] = round(sum(a["wall_s"] for a in host_attempts(record)), 3)
                        if host.get("cancelled"):
                            record.update(cancelled=True, signal=host.get("signal"))
                            result.update(cancelled=True, signal=host.get("signal"))
                        remaining()
                        check_materials(config, app, digest)
                        if (host.get("rc") != 0 or host.get("timed_out") or not valid_identity(host)
                                or host.get("usage", {}).get("truncated_ending")
                                or not host.get("model_completion", {}).get("accepted")):
                            raise ValueError("model did not make a current accepted completion; supervisor must not complete it")
                        # The callback proved a real model finish on this basis.
                        # This existing operation only confirms that decision;
                        # it is never a substitute for a missing model request.
                completion = task.completion(contract, f"{name}.feedback.completion-{index}",
                                             min(30, remaining()), execute_mcp)
                record["completions"].append(completion)
                # Native refusal/state are the decision. Runner only decides
                # whether its remaining repair opportunity can be scheduled.
                accepted = completion["accepted"]
                state = completion["state"]
                if focused:
                    # Completion already reads after its native save/refusal.
                    # Reuse that observation instead of a pre-check read plus
                    # another refresh. A saved summary is never current focus.
                    record["workflow"].append({"raw": completion["state_raw"],
                                               "value": state.get("workflow"), "state": state})
                if final_contract and accepted and (not record["final_checks"]
                        or record["final_checks"][-1]["observation"]["status"] != "pass"):
                    raise ValueError("native task accepted without a passing independent final")
            if receipt["result"] == "pass" and accepted and (not pairing or index == 2):
                record.update(result="pass", reason="public verification passed")
                break
            if index == opportunities:
                record.update(result="failed", reason="native workflow still refuses completion" if not accepted else "public verification failed after final review" if pairing
                              else "public verification still failed after one repair")
                break
            left = remaining()
            if pairing:
                record["review_budget_remaining_s"] = left
                prompt = repair_prompt(prompt, left, pairing, state, receipt, fresh=fresh_repair,
                                     history=record.get("history_facts", {}).get("projection"),
                                     completion_only=bool(completion_s))
                continue
            prompt = continuation_prompt(prompt, left, state, receipt, fresh=fresh_repair,
                current_source=current_source, final_pending=bool(final_contract), completion_only=bool(completion_s),
                focus_work_id=task.work_id if focused else None)
            if historical:
                prompt += "\n" + history_facts.render_prompt(record["history_facts"]["projection"])
    except (ValueError, OSError, KeyError, TypeError) as exc:
        record.update(result="inconclusive", reason=str(exc))
        if isinstance(exc, cord_task.QueryFailure):
            record["failed_queries"].append(exc.reference)
            raw = json.loads((out / exc.reference["path"]).read_text())
            if raw.get("cancelled"):
                record.update(cancelled=True, signal=raw.get("signal"))
                result.update(cancelled=True, signal=raw.get("signal"))
    record["elapsed_s"] = round(clock() - started, 3)
    if "paired_feedback" in record:
        # This counts recorded calls, including failures; it is not success.
        record["completed_opportunities"] = len(record["attempts"])
    record["overrun_s"] = round(max(0, clock() - deadline), 3)
    if record["overrun_s"] > 0:
        record.update(result="inconclusive", reason="round deadline crossed; cleanup overrun retained")
    return result, record
