"""Bind a bench run to a task allocated by Cord's public CLI.

Only orchestration and sealed query copies live here. Rust owns selection,
attribution and the cumulative report; this module does not calculate costs.
"""
import hashlib
import json
import os
import stat
import time
from pathlib import Path


import _runtime
from cord_environment.cord_task import *


def validate_projection(directory, meta, row):
    """Validate sealed query transport; never re-derive Cord's verdict or costs."""
    binding = meta.get("cord_task")
    if not binding:  # Historical runs keep their recorded contract.
        if "cord_task" in row or "work_id" in row:
            raise ValueError("Cord round identity has no run binding")
        return
    work_id = binding["work_id"]
    initialization = binding.get("initialization")
    if initialization:
        from join import material
        ref = meta["feedback_config"]
        config = json.loads(material(directory, ref["path"], ref["sha256"]))
        contract = config["task_contract"]
        if initialization["contract"] != contract:
            raise ValueError("initial task contract differs from run configuration")
        for key in ("save", "start"):
            ref = initialization[key]
            raw = json.loads(material(directory, ref["path"], ref["sha256"]))
            native = mcp_content(raw["stdout"])
            if raw["rc"] != 0 or raw.get("timed_out") or native.get("work_id") != work_id:
                raise ValueError("initial task contract has invalid native evidence")
            if key == "save":
                fields = raw["arguments"]["fields"]
                if (fields["objective"] != contract["objective"] or fields["constraints"] != contract["constraints"]
                        or raw["arguments"]["phase"] != contract["initial_phase"] or native.get("workflow", {}).get("refused")):
                    raise ValueError("initial native save differs from declared objective/constraints")
            elif native != initialization["state"] or native.get("workflow", {}).get("phase") != contract["initial_phase"]:
                raise ValueError("initial workflow readback differs")
    projection = row.get("cord_task")
    if not isinstance(projection, dict):
        raise ValueError("Cord task projection was not retained; runner reason: "
                         + str(row.get("halt") or "not recorded"))
    if row.get("work_id") != work_id or projection.get("work_id") != work_id:
        raise ValueError("run/round Cord task identity differs")
    data = {}
    for key in ("start", "before", "history", "report"):
        ref = projection[key]
        path = directory / ref["path"]
        if not path.resolve().is_relative_to(directory.resolve()) or sealed(directory, path) != ref:
            raise ValueError("Cord query material digest/path differs")
        raw = json.loads(path.read_text())
        value = history_material(directory, raw, work_id) if key == "history" else json.loads(raw["stdout"])
        if raw["rc"] != 0 or raw.get("timed_out") or value.get("work_id") != work_id \
                or value.get("result") not in ("ready", "pass"):
            raise ValueError("Cord query failed or selected another task")
        data[key] = value
    if meta["agent"] == "claude" and data["history"]["matched"] <= data["before"]["matched"]:
        raise ValueError("Cord task recorded no new round facts")
    unassigned = data["report"].get("unassigned", {})
    if unassigned.get("matched", 0):
        refused = refused_before_execution(unassigned)
        if refused is None or row["cord_task"].get("refused_calls") != refused:
            raise ValueError("Cord task has unassigned facts")
