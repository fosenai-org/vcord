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


BINDING_ENV = "CORD_PLG_WORK_ID"


class QueryFailure(ValueError):
    def __init__(self, reason, reference):
        super().__init__(reason + "; see " + reference["path"])
        self.reference = reference

class ProjectionFailure(ValueError):
    """A refused round still retains its already sealed native query evidence."""
    def __init__(self, reason, projection):
        super().__init__(reason)
        self.projection = projection

def clean_env():
    env = dict(os.environ)
    for key in (BINDING_ENV, "CORD_PLG_PREFIX"):
        env.pop(key, None)
    return env

def sealed(directory, path):
    return {"path": str(path.relative_to(directory)),
            "sha256": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()}

def native_reply(raw):
    """Read one tool-call envelope without turning a native refusal into success."""
    replies = [json.loads(line) for line in raw["stdout"].splitlines() if line.strip()]
    if any(not isinstance(reply, dict) for reply in replies):
        raise ValueError("Cord MCP response is not an object")
    matches = [reply for reply in replies if reply.get("id") == 1]
    if len(matches) != 1 or type(matches[0].get("id")) is not int:
        raise ValueError("Cord MCP response missing or duplicated")
    reply = matches[0]
    if (reply.get("jsonrpc", "2.0") != "2.0"
            or ("result" in reply) == ("error" in reply)
            or not isinstance(reply.get("result", reply.get("error")), dict)):
        raise ValueError("Cord MCP response has an invalid envelope")
    return reply

def mcp_content(stdout):
    reply = native_reply({"stdout": stdout})
    result = reply.get("result", {})
    if "error" in reply or result.get("isError") or not isinstance(result.get("structuredContent"), dict):
        raise ValueError("Cord MCP returned no successful structured response")
    return result["structuredContent"]

def material_digest(path):
    """Bind owned material, including names/modes/symlinks; never follow links."""
    path = Path(path)
    if path.is_symlink():
        return "sha256:" + hashlib.sha256(b"symlink\0" + os.fsencode(os.readlink(path))).hexdigest()
    if path.is_file() and not path.is_symlink():
        return "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()
    if not path.is_dir():
        raise ValueError("material must be a regular file, directory, or symlink")
    digest = hashlib.sha256()
    for root, dirs, files in os.walk(path, followlinks=False):
        dirs[:] = sorted(d for d in dirs if d != ".git")
        for name in sorted(dirs + files):
            item = Path(root) / name
            if not (item.is_symlink() or stat.S_ISREG(item.lstat().st_mode) or stat.S_ISDIR(item.lstat().st_mode)):
                raise ValueError("special material file")
            raw = os.readlink(item).encode() if item.is_symlink() else (item.read_bytes() if item.is_file() else b"")
            digest.update(str(item.relative_to(path)).encode() + b"\0" + str(item.lstat().st_mode).encode() + b"\0" + hashlib.sha256(raw).digest())
    return "sha256:" + digest.hexdigest()

def app_files(app):
    """Snapshot project bytes without Git metadata or generated Python caches."""
    values = {}
    for path in sorted(app.rglob("*")):
        name = path.relative_to(app)
        if name.parts[0] == ".git" or "__pycache__" in name.parts or ".pytest_cache" in name.parts:
            continue
        if path.is_file() or path.is_symlink():
            values[str(name)] = material_digest(path)
    return values

def prefix_facts(prefix):
    """Task facts, allowing only existing native session-cache bytes to refresh."""
    facts = {}
    for path in [prefix, *sorted(prefix.rglob("*"))]:
        name, mode = path.relative_to(prefix), path.lstat().st_mode
        if not (stat.S_ISREG(mode) or stat.S_ISDIR(mode)):
            raise ValueError("native prefix contains an alias or special file")
        cache = (len(name.parts) == 3 and name.parts[0] == "sessions"
                 and name.parts[2] == ".validated-v1.json" and stat.S_ISREG(mode))
        facts[str(name)] = (mode, None if cache or stat.S_ISDIR(mode) else material_digest(path))
    return facts

def terminal_facts(app, prefix):
    """Seal the stopped world's facts; no native query, decision or mutation."""
    if any(not p.is_dir() or p.resolve() != p for p in (app, app / ".git", prefix)):
        raise ValueError("terminal world/prefix missing or aliased")
    raw = json.dumps(prefix_facts(prefix), sort_keys=True).encode()
    return {"prefix_sha256": "sha256:" + hashlib.sha256(raw).hexdigest(),
            "app_sha256": material_digest(app), "git_sha256": material_digest(app / ".git")}

def terminal_readback(meta):
    """Validate a stopped-run readback declaration, never a completion verdict."""
    terminal = meta.get("terminal_state")
    feedback = meta.get("feedback", {})
    if (not isinstance(terminal, dict) or set(terminal) != {"work_id", "cause", "facts"}
            or terminal["work_id"] != meta.get("work_id") or terminal["cause"] != "cancelled"
            or meta.get("task_projection") or meta.get("result") == "pass"
            or meta.get("cleanup", {}).get("result") != "pass"
            or feedback.get("cancelled") is not True or feedback.get("result") == "pass"
            or type(feedback.get("signal")) is not int or feedback["signal"] <= 0
            or not isinstance(terminal["facts"], dict)
            or set(terminal["facts"]) != {"prefix_sha256", "app_sha256", "git_sha256"}
            or any(not isinstance(v, str) or len(v) != 71 or not v.startswith("sha256:")
                   or any(c not in "0123456789abcdef" for c in v[7:]) for v in terminal["facts"].values())):
        raise ValueError("invalid abnormal terminal readback declaration")
    return terminal

def assemble_history(pages, work_id):
    """Decode native history transport only; never infer attribution or costs."""
    def require(ok):
        if not ok:
            raise ValueError("history pages are incomplete or inconsistent")
    require(bool(pages))
    first = pages[0]
    result = first.get("result")
    require(result == "pass" or (result == "none" and work_id is None and first.get("matched") == 0))
    require(all(v.get("work_id") == work_id and v.get("result") == result for v in pages))
    if "page" not in first:
        require(len(pages) == 1 and not first.get("fragments"))
        return first
    position, partial, fragment_meta = {"record": 0, "byte": 0}, b"", None
    records, outside, summary = [], [], None
    selected, snapshot = first["page"]["selected"], first["page"]["snapshot"]
    counts = (first["matched"], first["unassigned"]["matched"])
    def collection(index):
        return ("entries" if index < selected["entries"] else "unassigned"
                if index < selected["entries"] + selected["unassigned"] else "unassigned_summary")
    for number, value in enumerate(pages):
        page = value["page"]
        require(page["start"] == position and page["snapshot"] == snapshot
                and page["selected"] == selected
                and (value["matched"], value["unassigned"]["matched"]) == counts)
        index = position["record"]
        for kind, items in (("entries", value["entries"]), ("unassigned", value["unassigned"]["entries"])):
            for item in items:
                require(not partial and kind == collection(index))
                (records if kind == "entries" else outside).append(item)
                index += 1
        for part in value["fragments"]:
            meta = (part["collection"], part["record"], part["total_bytes"], part["sha256"])
            require(part["record"] == index and part["collection"] == collection(index)
                    and part["offset"] == len(partial) and isinstance(part["data"], str)
                    and bool(part["data"]) and (fragment_meta is None or meta == fragment_meta))
            fragment_meta = meta
            partial += part["data"].encode("utf-8")
            require(len(partial) <= part["total_bytes"])
            if len(partial) == part["total_bytes"]:
                require(hashlib.sha256(partial).hexdigest() == part["sha256"])
                item = json.loads(partial)
                if part["collection"] == "unassigned_summary":
                    require(summary is None); summary = item
                else:
                    (records if part["collection"] == "entries" else outside).append(item)
                index += 1
                partial, fragment_meta = b"", None
        if value["unassigned"]["summary_complete"]:
            require(not partial and summary is None and collection(index) == "unassigned_summary")
            summary = value["unassigned"]; index += 1
        position = {"record": index, "byte": len(partial)}
        require(page["end"] == position and page["end"] != page["start"]
                and (page["next_cursor"] is None) == (number == len(pages) - 1))
    require(not partial and summary is not None and len(records) == selected["entries"]
            and len(outside) == selected["unassigned"]
            and position["record"] == len(records) + len(outside) + 1)
    return {**{k: v for k, v in first.items() if k not in ("page", "fragments")},
            "entries": records, "shown": len(records),
            "unassigned": {**summary, "entries": outside, "shown": len(outside)},
            "transport": {"complete": True, "snapshot": snapshot, "pages": len(pages)}}

def history_material(directory, raw, work_id):
    """Check a derived archive against every sealed native page, or read legacy."""
    value = json.loads(raw["stdout"])
    if raw.get("schema") != "cord-history-assembly/v1":
        if "schema" in raw or "pages" in raw or "transport" in value:
            raise ValueError("history assembly schema missing or unsupported")
        if "page" in value:
            return assemble_history([value], work_id)
        return value
    pages, cursor = [], None
    for ref in raw["pages"]:
        path = directory / ref["path"]
        if not path.resolve().is_relative_to(directory.resolve()) or sealed(directory, path) != ref:
            raise ValueError("history page material differs")
        page = json.loads(path.read_text())
        args = page["argv"]
        expected = ["memory", "history", "--last", "10000"] + (["--cursor", cursor] if cursor else [])
        if (args[2:] != expected or page["work_id"] != work_id
                or page["rc"] != 0 or page.get("timed_out")):
            raise ValueError("history page request or response differs")
        data = json.loads(page["stdout"])
        pages.append(data); cursor = data["page"]["next_cursor"]
    if assemble_history(pages, work_id) != value:
        raise ValueError("history assembly differs from native pages")
    return value

class CordTask:
    def __init__(self, app, home, out, execute, container=None, verify_tiers_off=False):
        self.app, self.home, self.out = app, home, out
        self.execute, self.container, self.work_id = execute, container, None
        self.verify_tiers_off = verify_tiers_off

    def call(self, args, label, timeout=30):
        prefix = Path("/root/.cord-plg") if self.container else self.home / ".cord-plg"
        argv = [str(prefix / "bin/cord-plg"), "--json", *args]
        if self.container:
            result = self.container.run(self.app, self.home, argv, timeout=timeout,
                                        work_id=self.work_id)
        else:
            env = dict(clean_env(), HOME=str(self.home), CORD_PLG_PREFIX=str(prefix))
            if self.verify_tiers_off:
                env["CORD_PLG_VERIFY_TIERS"] = "0"
            if self.work_id:
                env[BINDING_ENV] = self.work_id
            result = self.execute(argv, cwd=self.app, env=env, timeout=timeout)
        path = self.out / "logs" / f"{label}.cord-query.json"
        # Keep failed queries and their cost as well as successful projections.
        path.write_text(json.dumps({"argv": argv, "work_id": self.work_id, **result}, indent=1))
        if result["rc"] != 0 or result.get("timed_out"):
            raise ValueError(f"Cord task query failed; see {path.name}")
        try:
            data = json.loads(result["stdout"])
        except ValueError as exc:
            raise ValueError(f"Cord task query was not JSON; see {path.name}") from exc
        if not isinstance(data, dict) or data.get("result") not in ("ready", "pass"):
            raise ValueError(f"Cord task query did not succeed; see {path.name}")
        if self.work_id and data.get("work_id") != self.work_id:
            raise ValueError(f"Cord task binding missing or different; see {path.name}")
        return data, sealed(self.out, path)

    def mcp(self, name, arguments, label, timeout, execute=None, transport=None):
        prefix = Path("/root/.cord-plg") if self.container else self.home / ".cord-plg"
        argv = [str(prefix / "bin/cord-plg"), "mcp"]
        arguments = {"workspace": "/app" if self.container else str(self.app), **arguments}
        messages = [{"jsonrpc": "2.0", "id": 0, "method": "initialize",
                     "params": {"protocolVersion": "2025-06-18"}},
                    {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                     "params": {"name": name, "arguments": arguments}}]
        payload = "".join(json.dumps(m) + "\n" for m in messages)
        # A Runner-owned observer may run native MCP outside the agent's
        # container. It must preserve /app, prefix and the allocated work_id;
        # the response attribution check below remains mandatory.
        started_ns = time.monotonic_ns()
        result = (transport(argv, timeout, payload) if transport else
                  self.container.run(self.app, self.home, argv, timeout=timeout,
                                    work_id=self.work_id, stdin=payload) if self.container
                  else execute(argv, timeout, payload) if execute else
                  self.execute(argv, cwd=self.app, timeout=timeout, stdin=payload,
                               env=dict(clean_env(), HOME=str(self.home), CORD_PLG_PREFIX=str(prefix),
                                        **({BINDING_ENV: self.work_id} if self.work_id else {}),
                                        **({"CORD_PLG_VERIFY_TIERS": "0"} if self.verify_tiers_off else {}))))
        ended_ns = time.monotonic_ns()
        path = self.out / "logs" / f"{label}.cord-mcp.json"
        path.write_text(json.dumps({"argv": argv, "arguments": arguments,
                                   "work_id": self.work_id, "started_ns": started_ns,
                                   "ended_ns": ended_ns, **result}, indent=1))
        reference = sealed(self.out, path)
        try:
            if result["rc"] != 0 or result.get("timed_out"):
                raise ValueError("Cord MCP transport failed")
            data = mcp_content(result["stdout"])
            recording = data.get("recording")
            selected = (recording.get("work_id") if isinstance(recording, dict) else None) if name == "verify" else data.get("work_id")
            if name == "memory_save" and arguments.get("task_operation", {}).get("kind") == "fork":
                if (data.get("result") != "pass" or data.get("task_operation") != "fork" or not isinstance(selected, str)
                        or not selected or selected == self.work_id):
                    raise ValueError("Cord fork returned no distinct child task")
                selected = data.get("parent_work_id")
            if selected != self.work_id:
                raise ValueError("Cord MCP response is not attributed to this task")
            return data, reference
        except (ValueError, KeyError, TypeError) as exc:
            raise QueryFailure(str(exc), reference) from exc

    def allocate(self):
        data, receipt = self.call(["start", "--new-task"], "task-allocation")
        work_id = data.get("work_id")
        if not isinstance(work_id, str) or not work_id:
            raise ValueError("Cord pack does not allocate explicit tasks")
        self.work_id = work_id
        # Do not supply --work-id here: this proves process inheritance actually
        # works, rather than hiding an old pack behind explicit query arguments.
        _, bound = self.call(["start"], "task-binding")
        return {"schema": "cord-runner-task/v1", "work_id": work_id,
                "allocation": receipt, "binding": bound,
                "scope": "one run across rounds; children require explicit fork bindings"}

    def fork(self, label, execute=None, transport=None):
        """Explicit native fork; the caller retains child.binding and runs the child."""
        if not self.work_id:
            raise ValueError("fork requires an allocated parent task")
        state, _ = self.mcp("memory_start", {"work_id": self.work_id}, label + ".parent", 30,
                            execute=execute, transport=transport)
        reply, receipt = self.mcp("memory_save", {"work_id": self.work_id, "task_operation": {
            "kind": "fork", "expected_parent": state["continuation"]["capsule_sha256"]}},
            label + ".fork", 30, execute=execute, transport=transport)
        child = CordTask(self.app, self.home, self.out, self.execute, self.container, self.verify_tiers_off)
        child.work_id = reply["work_id"]
        _, bound = child.call(["start"], label + ".child")
        child.binding = {"schema": "cord-runner-task/v1", "work_id": child.work_id,
                         "parent_work_id": self.work_id, "allocation": receipt, "binding": bound}
        return child

    def initialize(self, contract, execute=None):
        fields = {"objective": contract["objective"], "constraints": contract["constraints"],
                  "stage": "Declared task; implementation and verification pending",
                  "unresolved": [], "evidenceRefs": [], "next": "Implement the whole declared contract"}
        saved, saved_ref = self.mcp("memory_save", {"fields": fields, "phase": contract["initial_phase"]},
                                    "task-contract.save", 30, execute=execute)
        state, state_ref = self.mcp("memory_start", {}, "task-contract.start", 30, execute=execute)
        if saved.get("workflow", {}).get("refused") or state.get("workflow", {}).get("phase") != contract["initial_phase"]:
            raise ValueError("native runtime did not enter the declared task workflow")
        return {"contract": contract, "save": saved_ref, "start": state_ref, "state": state}

    def completion(self, contract, label, timeout, execute=None):
        deadline = time.monotonic() + timeout
        saved, save_ref = self.mcp("memory_save", {"phase": contract["completion_phase"],
                                  "stage_note": "Requesting current overall completion; the native workflow decides"},
                                  label + ".save", timeout, execute=execute)
        left = deadline - time.monotonic()
        if left <= 0:
            raise QueryFailure("native completion readback budget exhausted", save_ref)
        state, state_ref = self.mcp("memory_start", {}, label + ".start", left, execute=execute)
        item = {"save": saved, "save_raw": save_ref, "state": state, "state_raw": state_ref}
        item["accepted"] = completion_accepted(saved, state, contract)
        return item

    def before(self, name):
        _, start = self.call(["start"], name + ".start")
        history, before = self.call(["memory", "history"], name + ".before")
        return {"start": start, "before": before, "history_matched": history["matched"]}

    # E4 (2026-10-23): the supervisor's history read is paged (4 KiB pages, one
    # CLI process per page, 2-5 s each through the container). One 30 s deadline
    # shared by every page halted runs after ~10 pages (R1c r4, first-v3 Cord r3).
    # Each page now gets its own timeout, bounded by a total budget and, when the
    # caller passes one, the round's deadline. The paging trace is written on
    # success, timeout and failure alike; it is supervisor cost, not agent cost.
    HISTORY_PAGE_TIMEOUT_S = 30
    HISTORY_TOTAL_BUDGET_S = 300

    def after(self, name, before, require_activity, deadline=None):
        # Supervisor evidence only: retain early execution origins in bounded
        # trials instead of silently limiting cost attribution to the last 20.
        started = time.monotonic()
        paging = {"schema": "cord-history-paging/v1", "work_id": self.work_id,
                  "page_timeout_s": self.HISTORY_PAGE_TIMEOUT_S, "total_budget_s": self.HISTORY_TOTAL_BUDGET_S,
                  "deadline_bound": deadline is not None, "pages": [], "stop": None}
        trace = self.out / "logs" / f"{name}.history.paging.json"

        def budget():
            left = self.HISTORY_TOTAL_BUDGET_S - (time.monotonic() - started)
            if deadline is not None:
                left = min(left, deadline - time.monotonic())
            return min(self.HISTORY_PAGE_TIMEOUT_S, left)

        def record(ref):
            raw = json.loads((self.out / ref["path"]).read_text())
            paging["pages"].append({"path": ref["path"], "wall_s": raw.get("wall_s"), "timeout_s": raw.get("timeout_s")})

        try:
            history, history_ref = self.call(["memory", "history", "--last", "10000"], name + ".history",
                                             timeout=max(budget(), 0.001))
            record(history_ref)
            if "page" in history:
                pages, refs, seen = [history], [history_ref], set()
                while (cursor := pages[-1]["page"]["next_cursor"]) is not None:
                    remaining = budget()
                    if remaining <= 0:
                        paging["stop"] = "deadline reached" if deadline is not None and deadline - time.monotonic() <= 0 else "total budget exhausted"
                        raise ValueError(f"history transport {paging['stop']} after {len(pages)} page(s)")
                    if cursor in seen:
                        paging["stop"] = "cursor repeated"
                        raise ValueError("history transport cursor repeated")
                    seen.add(cursor)
                    data, ref = self.call(["memory", "history", "--last", "10000", "--cursor", cursor],
                                          name + f".history.page{len(pages)}", timeout=remaining)
                    record(ref)
                    pages.append(data); refs.append(ref)
                history = assemble_history(pages, self.work_id)
                path = self.out / "logs" / f"{name}.history.complete.json"
                path.write_text(json.dumps({"schema": "cord-history-assembly/v1", "work_id": self.work_id,
                                            "pages": refs, "rc": 0, "stdout": json.dumps(history)}, indent=1))
                history_ref = sealed(self.out, path)
            paging["stop"] = "complete"
        except Exception as exc:
            if paging["stop"] is None:
                paging["stop"] = f"query failed: {exc}"
            raise
        finally:
            paging["elapsed_s"] = round(time.monotonic() - started, 3)
            trace.write_text(json.dumps(paging, indent=1))
        report, report_ref = self.call(["memory", "report"], name + ".report")
        row = {"work_id": self.work_id, **before, "history": history_ref,
               "report": report_ref, "cost_scope": "cumulative task snapshot; do not sum rounds"}
        if require_activity and history.get("matched", 0) <= before["history_matched"]:
            raise ProjectionFailure("Cord task recorded no new round facts (default-task events do not count)", row)
        unassigned = report.get("unassigned", {})
        if unassigned.get("matched", 0):
            refused = refused_before_execution(unassigned)
            if refused is None:
                raise ProjectionFailure("Cord task has unassigned facts; see round report", row)
            row["refused_calls"] = refused
        return row

CORD_TOOLS = {"memory_save", "memory_start", "verify"}
SERVER_NAMES = ("vcord", "cord-memory", "cord_memory")


def cord_tool(name):
    """The Cord tool a host tool name stands for, under any name a host has listed the server as."""
    for server in SERVER_NAMES:
        if name.startswith(f"mcp__{server}__"):
            return name[len(f"mcp__{server}__"):]
    return None


def registered_server(prefix, *, historical=False):
    """Select a live installation's name, or interpret the names in an archived host transcript."""
    prefix = Path(prefix)
    try:
        state = json.loads((prefix / "loading-points.json").read_text())
        points = state["points"]
    except FileNotFoundError:
        state, points = {}, []
    recorded = [point for point in points if point.get("name") == "claude-code"]
    if recorded:
        if (len(recorded) != 1 or recorded[0].get("mcp_status") != "pass"
                or recorded[0].get("mcp_server") not in SERVER_NAMES):
            raise ValueError("the install did not register a Cord server")
        name = recorded[0]["mcp_server"]
        if historical:
            return name
    listed = json.loads((prefix.parent / ".claude.json").read_text())["mcpServers"]
    if not recorded:
        names = [name for name in SERVER_NAMES if name in listed]
        if len(names) != 1:
            raise ValueError("the host file names no single Cord server")
        name = names[0]
    if not historical:
        entry = listed.get(name)
        command = state.get("mcp_command", str(prefix / "bin/cord-plg"))
        expected = {"command": command, "args": ["mcp"]}
        if recorded and recorded[0].get("mcp_env") is not None:
            expected["env"] = recorded[0]["mcp_env"]
        if entry != expected and entry != dict(expected, type="stdio"):
            raise ValueError("the host entry does not run this installation as registered")
    return name


def refused_before_execution(unassigned):
    """The number of unassigned facts when every one is a Cord tool call the
    runtime refused for a mismatched task identity before doing anything
    (no execution, no verification cost); otherwise None. Such a call is the
    agent's mistake, recorded and counted, not a world fact of another task.
    Every matched entry must be shown, or nothing is excused."""
    entries = unassigned.get("entries") or []
    cost = unassigned.get("cost") or {}
    if len(entries) != unassigned.get("matched", 0) or cost.get("verification_runs", 0) \
            or cost.get("verification_time_ms", 0):
        return None
    for e in entries:
        name = str(e.get("name", ""))
        tool = cord_tool(name)
        if (e.get("kind") != "tool" or tool not in CORD_TOOLS or e.get("execution_recorded") is not False
                or e.get("attribution_error") != "work_id_conflict" or e.get("reason") != "work_id_conflict"):
            return None
    return len(entries)


def completion_accepted(saved, state, contract):
    """Transport projection of native completion; no receipt reduction here."""
    wf = saved.get("workflow") or {}
    return (wf.get("phase") == contract["completion_phase"] and not wf.get("refused")
            and not wf.get("blocking") and not saved.get("close_refused")
            and state.get("mode") == "closed")


def validate_completion(directory, item, work_id, contract):
    """Check sealed native replies, without deciding basis or eligibility again.

    Shared by artifact export and workshop readers; no workshop dependency.
    """
    from .material import material
    for key in ("save", "state"):
        ref = item[key + "_raw"]
        raw = json.loads(material(directory, ref["path"], ref["sha256"]))
        native = mcp_content(raw["stdout"])
        if (raw["rc"] != 0 or raw.get("timed_out") or raw.get("cancelled")
                or native != item[key] or native.get("work_id") != work_id):
            raise ValueError("native completion evidence differs")
        if key == "save" and raw["arguments"].get("phase") != contract["completion_phase"]:
            raise ValueError("native completion requested a different phase")
    if type(item["accepted"]) is not bool or item["accepted"] != completion_accepted(item["save"], item["state"], contract):
        raise ValueError("native completion projection differs")
