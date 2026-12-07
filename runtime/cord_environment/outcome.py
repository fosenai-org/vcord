"""Portable host observations for feedback v2; never a native task reducer."""
import json
from pathlib import Path

from . import cord_task, feedback_loop, public_verification, review_obligation
from .material import material

SDK = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")


def references(value):
    if isinstance(value, dict):
        if {"path", "sha256"} <= set(value):
            yield value
        else:
            for child in value.values():
                yield from references(child)
    elif isinstance(value, list):
        for child in value:
            yield from references(child)


def material_names(root, run):
    names = set()
    for ref in references([run["feedback"], run.get("host_log"), run.get("host_outputs")]):
        transcript = {"start", "end"} <= set(ref)
        base = Path(root) / "home" if transcript else Path(root)
        material(base, ref["path"], ref["sha256"], ref.get("start"), ref.get("end"))
        names.add(str(Path("home") / ref["path"]) if transcript else ref["path"])
    return names


def public_checks(root, run, config, observer):
    feedback = run["feedback"]
    if feedback.get("schema") != feedback_loop.BOUNDED_RESULT:
        raise ValueError("bounded feedback result version differs")
    groups, selected = feedback["public_checks"], feedback["verifications"]
    if ([g["index"] for g in groups] != list(range(1, len(groups) + 1))
            or len(groups) > len(feedback["attempts"]) or len(selected) != len(groups)):
        raise ValueError("bounded check collection inventory differs")
    all_checks, seen = [], set()
    for group, current in zip(groups, selected):
        checks, index = group["checks"], group["index"]
        if (not 1 <= len(checks) <= 2 or current.get("index") != index
                or {k: v for k, v in current.items() if k not in ("index", "budget")} != checks[-1]):
            raise ValueError("bounded current check is not the last execution")
        ident, command = review_obligation.opportunity(config, index)
        for sequence, check in enumerate(checks, 1):
            ref = check["public_request"]
            route = json.loads(material(root, ref["route"]["path"], ref["route"]["sha256"]))
            journal = json.loads(material(root, ref["journal"]["path"], ref["journal"]["sha256"]))
            if (ref["request_id"] in seen or journal.get("sequence") != sequence
                    or route["contract_sha256"] != public_verification.hashed({"contract": observer.OVERALL_CONTRACT, "feedback": config})
                    or route["id"] != ident or route["command"] != command):
                raise ValueError("bounded request sequence or contract differs")
            seen.add(ref["request_id"])
            public_verification.validate_delivery(root, check, run["work_id"], route)
            observer.validate_check(root, check, run["work_id"], observer.OVERALL_CONTRACT,
                                    verify_id=ident, verify_command=command)
            all_checks.append(check)
    if feedback["result"] != "inconclusive":
        hosts, completions = feedback["attempts"], feedback["completions"]
        if len(groups) != 2 or len(hosts) != 2 or hosts[0]["session"] == hosts[1]["session"]:
            raise ValueError("bounded outcome lacks two fresh work hosts")
        if len(completions) != 2:
            raise ValueError("bounded outcome lacks native completion decisions")
        for decision in completions:
            cord_task.validate_completion(root, decision, run["work_id"], config["task_contract"])
        if (completions[-1]["accepted"] != (feedback["result"] == "pass")
                or len(feedback.get("completion_hosts", [])) != int(feedback["result"] == "pass")
                or feedback["result"] != run["result"]):
            raise ValueError("bounded outcome disagrees with native completion")
    return all_checks


def usage(root, run):
    """Read disjoint raw host outputs and proxy byte spans, including failed runs.

    Counts cover this proxy only. SDK token categories stay separate; native
    cost, test T and provider billing are neither inferred nor added to them.
    """
    log = run.get("host_log")
    data = material(root, log["path"], log["sha256"]) if log else b""
    hosts = feedback_loop.host_attempts(run["feedback"])
    launched = run.get("host_outputs")
    if launched is not None:
        if len(launched) < len(hosts) or len(launched) > 3:
            raise ValueError("launched host inventory differs")
        hosts = [{**(hosts[i] if i < len(hosts) else {}), "output": ref}
                 for i, ref in enumerate(launched)]
    complete = bool(hosts and log and run["cleanup"]["result"] == "pass")
    cursor, known, spans, totals = 0, 0, [], {k: 0 for k in SDK}
    estimates, seen = [], set()
    for host in hosts:
        ref = host.get("output", host.get("raw"))
        key = (ref["path"], ref["sha256"])
        if key in seen:
            raise ValueError("duplicate host output cannot be counted twice")
        seen.add(key)
        raw = json.loads(material(root, ref["path"], ref["sha256"]))
        span = raw.get("proxy_span", {})
        start, end = span.get("start"), span.get("end")
        valid = type(start) is int and type(end) is int and start == cursor and 0 <= start <= end <= len(data)
        chunk = data[start:end] if valid else b""
        rows = []
        try:
            whole = chunk[:chunk.rfind(b"\n") + 1]
            rows = [json.loads(line) for line in whole.splitlines() if line.strip()]
            if any(not isinstance(row, dict) for row in rows):
                raise ValueError("invalid proxy record")
        except ValueError:
            valid = False
        inference = [r for r in rows if r.get("method") == "POST" and r.get("path", "").split("?")[0] == "/v1/messages"]
        count = len(inference)
        known += count
        reply = feedback_loop.reply_of(raw)
        ended = (raw.get("rc") == 0 and not raw.get("timed_out") and not raw.get("cancelled")
                 and not reply.get("is_error") and reply.get("session_id") == host.get("session")
                 and not host.get("usage", {}).get("truncated_ending"))
        # Hosts also issue unrelated probes (for example HEAD /api/hello).
        # A denied probe is retained, but cannot invalidate a complete inference log.
        complete &= valid and ended and chunk.endswith(b"\n") and all(r.get("result") == "ok" for r in inference)
        cursor = end if valid else cursor
        sdk = reply.get("usage", {})
        for key in SDK:
            value = sdk.get(key)
            totals[key] = (totals[key] + value if totals[key] is not None
                           and type(value) is int and value >= 0 else None)
        estimates.append(reply.get("total_cost_usd"))
        spans.append({"host_output": ref, "proxy_bytes": span, "known_requests": count, "sdk": sdk})
    complete &= cursor == len(data)
    return {"hosts": len(hosts), "requests": known if complete else None, "known_requests": known,
            "request_count_complete": bool(complete), "sdk": totals, "spans": spans,
            "client_estimates_usd": estimates, "provider_billing_usd": None, "test_time_s": None,
            "scope": "disjoint host/proxy observations; SDK categories are not additive total tokens"}
