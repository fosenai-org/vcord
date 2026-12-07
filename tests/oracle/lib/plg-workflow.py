"""Workflow v0: the phase machine that turns a work process into memory.

Loaded by plg-workspace-checkpoint.sh next to the selection runtime. A spec
(bin/workflows/<id>.json) names the phases in order and, as data, what must
hold to leave one and enter the next. The adjudicator is a pure function over
the parent capsule, the new fields, the tool-computed touched files and the
requested phase. It never blocks a save: an illegal request leaves the phase
where it was and reports what is missing. No phase request → no workflow key.
"""

WORKFLOW_SPEC_DIR = "workflows"
WORKFLOW_SELECT_FILE = "cord-workflow.json"
WORKFLOW_DEFAULT = "coding/v0"
EXIT_KEYS = {"known", "known_nonempty", "evidence_min", "touched_min", "closed_with_evidence"}
ENTER_KEYS = {"unresolved_empty_or_carry_over"}


def workflow_spec_id(workspace):
    """Which spec this workspace uses: <root>/cord-workflow.json {"spec": "…"} or the default."""
    path = os.path.join(workspace, WORKFLOW_SELECT_FILE)
    if not os.path.isfile(path) or os.path.islink(path):
        return WORKFLOW_DEFAULT
    try:
        obj = json.loads(open(path, "rb").read().decode("utf-8"))
    except Exception:
        return None
    sid = obj.get("spec") if isinstance(obj, dict) else None
    return sid if isinstance(sid, str) and sid else None


def load_workflow_spec(prefix, spec_id):
    """Spec by id, validated; None when absent or malformed."""
    if not isinstance(spec_id, str) or "/" not in spec_id or ".." in spec_id:
        return None
    path = os.path.join(os.path.realpath(prefix), "bin", WORKFLOW_SPEC_DIR, spec_id.replace("/", "-") + ".json")
    if not os.path.isfile(path) or os.path.islink(path):
        return None
    try:
        spec = json.loads(open(path, "rb").read().decode("utf-8"))
    except Exception:
        return None
    if not isinstance(spec, dict) or spec.get("kind") != "cord-workflow-spec" or spec.get("id") != spec_id:
        return None
    phases = spec.get("phases")
    if not isinstance(phases, list) or not phases or len(phases) > 32:
        return None
    names = []
    for p in phases:
        if not isinstance(p, dict) or not isinstance(p.get("name"), str) or not p["name"] or p["name"] in names:
            return None
        if not set(p.get("exit", {})) <= EXIT_KEYS or not set(p.get("enter", {})) <= ENTER_KEYS:
            return None
        names.append(p["name"])
    return spec


def _known(fields, name):
    v = fields.get(name) or {}
    return v.get("state") == "known"


def _known_nonempty(fields, name):
    v = fields.get(name) or {}
    return v.get("state") == "known" and isinstance(v.get("value"), list) and len(v["value"]) > 0


def _count(fields, name):
    v = fields.get(name) or {}
    return len(v["value"]) if v.get("state") == "known" and isinstance(v.get("value"), list) else 0


def _items(fields, name):
    v = (fields or {}).get(name) or {}
    return [str(x) for x in v["value"]] if v.get("state") == "known" and isinstance(v.get("value"), list) else []


def workflow_baseline_fields(prefix, workflow, since_phase, parent_fields):
    """Obligations and evidence count as they stood when `since_phase` was left —
    the history entry carries that snapshot (the transitioning save's own
    fields), so closure is judged against the plan, not the last save. Falls
    back to the parent when there is no such history."""
    for h in reversed((workflow or {}).get("history") or []):
        if h.get("left") == since_phase and isinstance(h.get("unresolved"), list):
            return {"unresolved": {"state": "known", "value": list(h["unresolved"])},
                    "evidenceRefs": {"state": "known", "value": [None] * int(h.get("evidence") or 0)}}
    return parent_fields


def workflow_blocking(spec, phase_name, kind, fields, parent_fields, touched, carry_over, baseline=None):
    """What stops leaving (kind='exit') or entering (kind='enter') phase_name. Empty = allowed.
    `baseline` is a callable(since_phase) -> fields for closed_with_evidence."""
    phase = next((p for p in spec["phases"] if p["name"] == phase_name), None)
    if phase is None:
        return ["unknown_phase:" + str(phase_name)]
    cond = phase.get(kind, {})
    out = []
    for name in cond.get("known", []):
        if not _known(fields, name):
            out.append(name + "_unknown")
    for name in cond.get("known_nonempty", []):
        if not _known_nonempty(fields, name):
            out.append(name + "_empty")
    if cond.get("evidence_min") and _count(fields, "evidenceRefs") < cond["evidence_min"]:
        out.append("evidence_below_%d" % cond["evidence_min"])
    if cond.get("touched_min") and len(touched or []) < cond["touched_min"]:
        out.append("no_files_touched")
    cwe = cond.get("closed_with_evidence")
    if cwe:
        since = cwe.get("since") if isinstance(cwe, dict) else None
        base = baseline(since) if (since and baseline) else parent_fields
        gone = [x for x in _items(base, "unresolved") if x not in _items(fields, "unresolved")]
        grew = _count(fields, "evidenceRefs") > _count(base or {}, "evidenceRefs")
        if gone and not grew:
            out.append("%d_obligation(s)_closed_since_%s_without_evidence" % (len(gone), since or "previous"))
    if cond.get("unresolved_empty_or_carry_over") and _known_nonempty(fields, "unresolved") and not carry_over:
        out.append("unresolved_not_empty_use_carry_over")
    return out


def adjudicate_workflow(spec, parent_workflow, fields, parent_fields, touched, requested, carry_over, head, parent_sha=None, prefix=None):
    """Returns (workflow_or_None, report). workflow goes into the capsule; report into the result.

    Rules: no request and no inherited workflow → nothing. Forward by exactly one
    phase needs the current phase's exit and the next phase's enter to hold.
    Backward by any number is re-planning and always allowed. Skipping is refused.
    A refusal keeps the phase and lists what is missing."""
    names = [p["name"] for p in spec["phases"]]
    cur = parent_workflow.get("phase") if isinstance(parent_workflow, dict) else None
    if cur not in names:
        cur = None
    if requested is None and cur is None:
        return None, None
    base = dict(parent_workflow) if cur else {"spec": spec["id"], "phase": None, "entered_head": None}
    base["spec"] = spec["id"]
    base.pop("carry_over", None)
    history = list(base.get("history") or [])
    baseline = lambda since: workflow_baseline_fields(prefix, base, since, parent_fields)
    def advance(to):
        if cur:
            history.append({"left": cur, "from": parent_sha,
                            "unresolved": _items(fields, "unresolved")[:256], "evidence": _count(fields, "evidenceRefs")})
        base["phase"] = to
        base["entered_head"] = head
        if history:
            base["history"] = history[-64:]
    if carry_over:
        base["carry_over"] = True
    report = {"spec": spec["id"], "phase": cur, "requested": requested, "refused": None, "blocking": []}
    if requested is None or requested == cur:
        pass
    elif requested not in names:
        report["refused"] = "unknown_phase"
    else:
        ci = names.index(cur) if cur else -1
        ri = names.index(requested)
        if ri < ci:
            advance(requested)
        elif ri == ci + 1:
            blocking = []
            if cur:
                blocking += workflow_blocking(spec, cur, "exit", fields, parent_fields, touched, carry_over, baseline)
            blocking += workflow_blocking(spec, requested, "enter", fields, parent_fields, touched, carry_over, baseline)
            if blocking:
                report["refused"] = "phase_blocked"
                report["blocking"] = blocking
            else:
                advance(requested)
        else:
            report["refused"] = "phase_skip"
            report["blocking"] = ["next_allowed:" + names[ci + 1]] if ci + 1 < len(names) else ["terminal"]
    if base.get("phase") is None:
        return None, report
    report["phase"] = base["phase"]
    nxt = names.index(base["phase"]) + 1
    report["can_advance_to"] = [names[nxt]] if nxt < len(names) else []
    report["terminal"] = bool(next(p for p in spec["phases"] if p["name"] == base["phase"]).get("terminal"))
    return base, report


def valid_workflow(obj):
    if not isinstance(obj, dict) or not {"spec", "phase", "entered_head"} <= set(obj) or not set(obj) <= {"spec", "phase", "entered_head", "carry_over", "history"}:
        return False
    hist = obj.get("history", [])
    if not isinstance(hist, list) or len(hist) > 64:
        return False
    for h in hist:
        if not isinstance(h, dict) or set(h) != {"left", "from", "unresolved", "evidence"} or not isinstance(h["left"], str):
            return False
        if h["from"] is not None and not isinstance(h["from"], str):
            return False
        if not isinstance(h["unresolved"], list) or len(h["unresolved"]) > 256 or any(not isinstance(x, str) for x in h["unresolved"]):
            return False
        if not isinstance(h["evidence"], int) or h["evidence"] < 0:
            return False
    if not isinstance(obj["spec"], str) or not isinstance(obj["phase"], str) or not obj["phase"]:
        return False
    if obj["entered_head"] is not None and not isinstance(obj["entered_head"], str):
        return False
    if "carry_over" in obj and obj["carry_over"] is not True:
        return False
    return True
