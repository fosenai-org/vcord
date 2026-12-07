#!/usr/bin/env python3
"""Cord PLG — the write side that does not depend on the model (2026-09-17).

Two hooks a host runs on its own events; both read the host's JSON on stdin and
answer with the host's JSON on stdout (Claude Code's hook contract; grok's is
the same shape). Neither ever blocks the user's work and neither writes the
five fields — only the agent can say what it knows. What they do:

  hook post-tool   after every tool call. Appends the event to the session and
                   saves at state boundaries: a verification ran, or the set of
                   touched files grew (coalesced). The save is derived from the
                   session (`memory save --auto`); one line of context is handed
                   to the model only at a verification boundary after it has been
                   silent for a while. A hard kill then leaves facts, not nothing.
  hook stop        when the model wants to stop. If tools were used since the
                   last agent save, refuses once ("save the five fields, then
                   stop"); the second attempt (stop_hook_active) always passes.
  hook pre-compact before the host summarises the transcript: auto-save facts,
                   one line of context.
  hook session-start (called by `start --hook` with the host payload) opens the
                   session object and marks this workspace's earlier sessions
                   that never ended as killed.

State: <prefix>/hook-state/<session>.json — counts only. Outside a Git
workspace (or a dataset basis) both hooks are silent no-ops. Every failure is
swallowed into silence: a hook that could break the host is worse than none.
"""
import json
import os
import re
import subprocess
import sys
import time

PREFIX = os.environ.get("CORD_PLG_PREFIX") or ""
CLI = os.environ.get("CORD_PLG_HOOK_CLI") or ""

# the session object (S1): every host event is appended to <prefix>/sessions/<id>/
_SESSION = {}
def session():
    if not _SESSION:
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "plg-session.py")
        ns = {"__name__": "cord_plg_session"}
        try:
            with open(path, "rb") as fh:
                exec(compile(fh.read(), path, "exec"), ns)
        except Exception:
            ns = {}
        _SESSION.update(ns or {"_missing": True})
    return _SESSION


def ses(fn, *a, **kw):
    """Call a session function; never let the session record break a hook."""
    f = session().get(fn)
    if not f:
        return None
    try:
        return f(*a, **kw)
    except Exception:
        return None
# H2 (守恒律, 2026-09-18): a derived save happens exactly when a fact appeared
#   that could not be re-derived later — a verification's outcome (its output is
#   gone once the call returns), a stop, a compaction; a kill is folded at the
#   next start. Files touched are never a reason to save: the session log has
#   the event and the worktree has the content, and both are read at the next
#   start. No cadence, no coalescing window, no constants.
AGENT_SAVE_TOOLS = ("memory_save", "loop_score", "loop_select", "loop_propose", "loop_init")


def read_event():
    """The host's payload on stdin — read without ever blocking the host: a tty,
    a stdin nobody writes to, or a caller that forgot to close it must not hang
    a hook (or `start --hook`). Bounded wait, then whatever arrived."""
    try:
        if sys.stdin is None or sys.stdin.isatty():
            return {}
        import select
        chunks = []
        deadline = time.time() + float(os.environ.get("CORD_PLG_HOOK_STDIN_WAIT") or "0.5")
        fd = sys.stdin.fileno()
        while True:
            remaining = deadline - time.time()
            if remaining <= 0:
                break
            r, _, _ = select.select([fd], [], [], remaining)
            if not r:
                break
            data = os.read(fd, 65536)
            if not data:
                break
            chunks.append(data)
            if len(b"".join(chunks)) > 4 * 1024 * 1024:
                break
        raw = b"".join(chunks).decode("utf-8", "replace")
        return json.loads(raw) if raw.strip() else {}
    except Exception:
        return {}


def state_path(session):
    d = os.path.join(PREFIX, "hook-state")
    try:
        os.makedirs(d, mode=0o700, exist_ok=True)
    except OSError:
        return None
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", session or "default")[:80]
    return os.path.join(d, safe + ".json")


def load_state(p):
    try:
        return json.load(open(p, encoding="utf-8"))
    except Exception:
        return {"calls": 0, "since_agent_save": 0, "auto_saves": 0, "stop_refused": 0}


def save_state(p, st):
    try:
        tmp = p + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(st, f)
        os.replace(tmp, p)
    except OSError:
        pass


def is_workspace(cwd):
    if not cwd or not os.path.isdir(cwd):
        return False
    if os.path.isfile(os.path.join(cwd, "cord-basis.json")):
        return True
    try:
        r = subprocess.run(["git", "-C", cwd, "rev-parse", "--is-inside-work-tree"], capture_output=True, text=True, timeout=10)
        return r.returncode == 0 and r.stdout.strip() == "true"
    except Exception:
        return False


def agent_saved(ev):
    """Did this tool call save memory on the agent's behalf?"""
    name = str(ev.get("tool_name") or "")
    if any(name.endswith(t) for t in AGENT_SAVE_TOOLS):
        return True
    if name == "Bash":
        cmd = str((ev.get("tool_input") or {}).get("command") or "")
        return bool(re.search(r"cord-plg\s+(--json\s+)?(memory\s+save|checkpoint\s+create|memory\s+close|loop\s+(score|select|propose|init))", cmd))
    return False


def auto_save(cwd, note, session_id=None):
    env = dict(os.environ)
    env["CORD_PLG_PREFIX"] = PREFIX
    env["CORD_PLG_AUTO_SAVE_NOTE"] = note
    if session_id:
        env["CORD_PLG_SESSION_ID"] = str(session_id)
    env["CORD_PLG_LEDGER_ORIGIN"] = "hook_auto_save"
    try:
        r = subprocess.run([CLI, "--json", "memory", "save", "--auto"], cwd=cwd, capture_output=True, text=True, timeout=60, env=env, stdin=subprocess.DEVNULL)
        o = json.loads(r.stdout.strip().splitlines()[-1]) if r.stdout.strip() else {}
        return o.get("result") == "pass", o
    except Exception:
        return False, {}


def post_tool(ev):
    cwd = ev.get("cwd") or os.getcwd()
    if not is_workspace(cwd):
        return None
    p = state_path(ev.get("session_id"))
    if not p:
        return None
    st = load_state(p)
    st["calls"] = st.get("calls", 0) + 1
    tev = ses("tool_event", ev, cwd) or {"kind": "tool", "name": str(ev.get("tool_name") or "")}
    ses("record_with_receipt", PREFIX, ev.get("session_id"), tev, ev.get("tool_response"))
    if agent_saved(ev) and ses("_accepted_event_save_digest", tev, ev.get("tool_response")):
        st["since_agent_save"] = 0
        st["verifications_since_agent_save"] = 0
        st["last_agent_save_at"] = time.time()
        save_state(p, st)
        return None
    st["since_agent_save"] = st.get("since_agent_save", 0) + 1
    verification = None
    if tev.get("command"):
        rules = ses("load_verifiers", PREFIX) or []
        verification = ses("classify_verification", tev, rules)
    out = None
    if verification:
        note = "verification ran: %s%s" % (verification["outcome"], (" (" + verification["summary"] + ")") if verification.get("summary") else "")
        ok, o = auto_save(cwd, note, ev.get("session_id"))
        if ok:
            st["auto_saves"] = st.get("auto_saves", 0) + 1
            st["last_auto_save"] = o.get("capsule_sha256")
            st["boundaries"] = st.get("boundaries", {}); st["boundaries"]["verification"] = st["boundaries"].get("verification", 0) + 1
        # the nudge is a derived fact too: a verification boundary already went by
        # without the agent declaring anything, and here is another one
        prior = st.get("verifications_since_agent_save", 0)
        st["verifications_since_agent_save"] = prior + 1
        if prior >= 1:
            out = {"hookSpecificOutput": {"hookEventName": ev.get("hook_event_name") or "PostToolUse",
                   "additionalContext": ("cord-plg: %s; the tool recorded it. That is verification %d since your last memory save (%d tool calls) — "
                                         "when you reach a stopping point, memory_save only what changed (stage_note / unresolved_add / unresolved_done with evidence / next); the rest is inherited."
                                         % (note, prior + 1, st["since_agent_save"]))}}
    save_state(p, st)
    return out


def stop(ev):
    cwd = ev.get("cwd") or os.getcwd()
    if not is_workspace(cwd):
        return None
    p = state_path(ev.get("session_id"))
    if not p:
        return None
    st = load_state(p)
    ses("record_event", PREFIX, ev.get("session_id"), {"kind": "stop_requested", "second": bool(ev.get("stop_hook_active"))})
    if ev.get("stop_hook_active") or st.get("stop_refused", 0) >= 1:
        # second attempt: never hold a session hostage
        ses("end_session", PREFIX, ev.get("session_id"), "stopped")
        return None
    if st.get("since_agent_save", 0) <= 0:
        ses("end_session", PREFIX, ev.get("session_id"), "stopped")
        return None
    ok, o = auto_save(cwd, "at stop, %d tool calls since the last agent save" % st["since_agent_save"], ev.get("session_id"))
    st["stop_refused"] = 1
    if ok:
        st["auto_saves"] = st.get("auto_saves", 0) + 1
    save_state(p, st)
    return {"decision": "block",
            "reason": ("cord-plg: %d tool calls since your last memory save. The tool saved what it saw (files, what ran, what verification said) but not what you know. "
                       "memory_save what changed — stage_note, unresolved_add, unresolved_done (with evidence), next; unchanged fields are inherited — then stop."
                       % st["since_agent_save"])}


def pre_compact(ev):
    """The transcript is about to be summarised: save the facts first, then ask once."""
    cwd = ev.get("cwd") or os.getcwd()
    if not is_workspace(cwd):
        return None
    p = state_path(ev.get("session_id"))
    st = load_state(p) if p else {}
    ses("record_event", PREFIX, ev.get("session_id"), {"kind": "compact", "trigger": ev.get("trigger")})
    ok, o = auto_save(cwd, "before compaction, %d tool calls since the last agent save" % st.get("since_agent_save", 0), ev.get("session_id"))
    if p:
        if ok:
            st["auto_saves"] = st.get("auto_saves", 0) + 1
        save_state(p, st)
    return {"hookSpecificOutput": {"hookEventName": "PreCompact",
            "additionalContext": "cord-plg: the transcript is being compacted; the tool auto-saved facts. After compaction, memory_start returns the continuation — call memory_save with what changed before you rely on the summary."}}


def session_start(ev):
    """Open the session object; notice sessions of this workspace that never ended."""
    cwd = ev.get("cwd") or os.getcwd()
    sid = ev.get("session_id")
    if not sid or not is_workspace(cwd):
        return None
    ses("open_session", PREFIX, sid, os.path.realpath(cwd), os.environ.get("CORD_PLG_HOST") or "claude-code", ev.get("source"))
    notice = ses("sweep_killed", PREFIX, os.path.realpath(cwd), sid, detailed=True) or {}
    killed = notice.get("killed_noticed", [])
    pending = notice.get("ended_pending", [])
    # a killed session's facts are folded into memory now, from its record:
    # what it ran and what verification said survive the kill without anyone
    # having been there to save.
    for k in killed:
        d = ses("derive", PREFIX, k)
        if d and d.get("tool_calls"):
            auto_save(cwd, "session %s was killed; facts folded at the next start" % k, k)
    for k in pending:
        d = ses("derive", PREFIX, k)
        if d and d.get("tool_calls"):
            auto_save(cwd, "ended session %s had unpublished facts; folded at the next start" % k, k)
    p = state_path(sid)
    if p:
        st = load_state(p)
        st["killed_noticed"] = killed
        st["ended_pending"] = pending
        save_state(p, st)
    return None


def main():
    sub = sys.argv[1] if len(sys.argv) > 1 else ""
    ev = read_event()
    try:
        out = {"post-tool": post_tool, "stop": stop, "pre-compact": pre_compact, "session-start": session_start}.get(sub, lambda _: None)(ev)
    except Exception:
        out = None
    if out:
        sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
