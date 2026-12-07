"""Opt-in independent final contract; native workflow owns completion.

This module validates declarations and evidence, never grants completion.
The final id stays managed but is never offered on the agent's public route.
Only the supervisor invokes the existing isolated observer/native verifier.
"""
import json
import re
from pathlib import Path

from . import review_obligation

IDENT = "final"
SPEC = "final-task/v0"
MARKER = " --cord-final-obligation "


def command(marker):
    review_obligation.command(marker)  # same frozen digest syntax
    return review_obligation.COMMAND + MARKER + marker[7:]


def valid_command(value, ident):
    return ident == IDENT and isinstance(value, str) and bool(re.fullmatch(
        re.escape(review_obligation.COMMAND + MARKER) + r"[a-f0-9]{64}", value))


def settings(config):
    value = config.get("final_verification")
    if value is None:
        if "final_verification" in config:
            raise ValueError("final verification must be an object")
        return None
    review = review_obligation.settings(config)
    if (not isinstance(value, dict) or set(value) != {"sha256", "timeout_s"}
            or not review or value.get("sha256") != review["sha256"]
            or type(value.get("timeout_s")) is not int or not 10 <= value["timeout_s"] <= 3600
            or not config.get("task_contract")
            or not {"cord-workflow.json", ".cord/verify.json"} <= set(config.get("materials", {}))):
        raise ValueError("final verification requires the same frozen review contract and bounded observer")
    command(value["sha256"])
    return value


def validate_declarations(config, app):
    value = settings(config)
    if value is None:
        return
    app = Path(app)
    workflow = json.loads((app / "cord-workflow.json").read_text())
    declared = json.loads((app / ".cord/verify.json").read_text())["commands"]
    expected = {"review": review_obligation.command(value["sha256"]), IDENT: command(value["sha256"])}
    if workflow not in ({"spec": SPEC}, {"spec": "current-requirements/v0"}):
        raise ValueError("final verification requires an installed final-task or current-requirements workflow")
    for ident, run in expected.items():
        if declared.get(ident) != {"run": run, "scope": "full"}:
            raise ValueError("final verification declaration differs: " + ident)


def validate_check(directory, item, public, work_id, contract, config, *, observer_validator):
    value = settings(config)
    if value is None:
        raise ValueError("independent final was not declared")
    observer_validator(directory, item, work_id, contract=contract,
                                verify_id=IDENT, verify_command=command(value["sha256"]))
    final_binding, public_binding = item["binding"], public["binding"]
    if (final_binding.get("final") is not True or public_binding.get("final") is not False
            or any(final_binding.get(k) != public_binding.get(k)
                   for k in ("run_id", "attempt_id", "round", "source_sha256", "contract", "work_id"))
            or any(final_binding.get(k) == public_binding.get(k) for k in ("network", "container"))
            or item["receipt"]["recording"]["execution_id"] == public["receipt"]["recording"]["execution_id"]
            or item["receipt"].get("basis") != public["receipt"].get("basis")):
        raise ValueError("independent final is not separately executed on the same current task/source")
    if item["receipt"].get("conditions_sha256") != public["receipt"].get("conditions_sha256"):
        raise ValueError("independent final and review used different task conditions")
