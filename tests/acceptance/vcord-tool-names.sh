#!/bin/sh
# The installed hooks know a Cord call by the tool's own name, whatever the host lists the server as:
# vcord now, cord-memory or cord_memory in a window opened before the rename. Under each of the
# three, a real start, save and verification reach the hooks the same way, and a refused save is
# still said at Stop. Each call is made over the installed MCP server and handed to the installed
# hook exactly as a host would.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/vcord-tool-names.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

cat >"$BOX/calls.py" <<'PY'
import json, pathlib, select, subprocess, sys
server, home, system_path, mode = sys.argv[1:5]
home = pathlib.Path(home); prefix = home / "prefix"; work = home / "work"; work.mkdir()
cli = str(prefix / "bin/cord-plg")
env = {"HOME": str(home), "PATH": f"{home}/.local/bin:{system_path}", "LANG": "C", "GIT_CONFIG_NOSYSTEM": "1"}
def run(*cmd, data=None):
    p = subprocess.run(list(cmd), env=env, cwd=work, input=data, text=True, capture_output=True, timeout=120)
    assert p.returncode == 0, (cmd, p.stdout[-300:], p.stderr[-300:])
    return p.stdout
run("git", "init", "-q")
run("git", "-c", "user.name=probe", "-c", "user.email=probe@example.invalid", "commit", "-q", "--allow-empty", "-m", "probe")
mcp = subprocess.Popen([cli, "mcp"], cwd=work, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                       stderr=subprocess.DEVNULL, text=True)
def send(message):
    mcp.stdin.write(json.dumps(message) + "\n"); mcp.stdin.flush()
def reply():
    assert select.select([mcp.stdout], [], [], 120)[0], "MCP reply timed out"
    return json.loads(mcp.stdout.readline())
send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05",
      "capabilities": {}, "clientInfo": {"name": "vcord-tool-names", "version": "1"}}}); reply()
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
number = 1
session = "names-" + server
def call(tool, **arguments):
    """One MCP call, then the same call handed to the installed hook as the host would."""
    global number; number += 1
    arguments = {"workspace": str(work), **arguments}
    send({"jsonrpc": "2.0", "id": number, "method": "tools/call", "params": {"name": tool, "arguments": arguments}})
    result = reply()["result"]
    run(cli, "hook", "post-tool", data=json.dumps({"session_id": session, "cwd": str(work),
        "tool_name": f"mcp__{server}__{tool}", "tool_use_id": f"{tool}-{number}", "tool_input": arguments,
        "tool_response": {"structuredContent": result.get("structuredContent", {}), "content": result.get("content", [])}}))
    return result.get("structuredContent", {})
run(cli, "--json", "memory", "save", data=json.dumps(dict(objective="names", constraints=[], stage="review",
                                                       unresolved=[], evidenceRefs=[], next="check")))
run(cli, "hook", "user-prompt", data=json.dumps({"session_id": session, "cwd": str(work), "prompt": "Continue the work."}))
started = call("memory_start")
if mode == "refused":
    saved = call("memory_save", unresolved_done=[{"index": 99, "evidence": {"locator": "nowhere"}}])
else:
    saved = call("memory_save", stage_note="names checked", next="nothing")
verified = call("verify", command="printf 'ok\\n'") if mode == "call" else {}
mcp.stdin.close(); mcp.wait(timeout=30)
stopped = run(cli, "hook", "stop", data=json.dumps({"session_id": session, "cwd": str(work), "stop_hook_active": False}))
events = [json.loads(line) for line in (prefix / "sessions" / session / "events.jsonl").read_text().splitlines()]
tools = [e for e in events if e.get("kind") == "tool"]
state = json.loads((prefix / "hook-state" / (session + ".json")).read_text())
print(json.dumps({
    "started": started.get("result"), "saved": saved.get("result"), "verified": verified.get("result"),
    "start_accepted": [e.get("start_accepted") for e in tools if e.get("start")],
    "save_accepted": [e.get("save_accepted") for e in tools if e.get("save")],
    "verification_bound": [e.get("reference_status") == "resolved" and not e.get("attribution_error")
                           for e in events if e.get("kind") == "verification_observation"
                           and str(e.get("name", "")).endswith("__verify")],
    "auto_saves": state.get("auto_saves", 0), "refusal_said": "refused" in stopped}))
PY
for server in vcord cord-memory cord_memory; do
  H=$BOX/$server; mkdir -p "$H/.local/bin"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
  env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$H/prefix" >/dev/null 2>&1
  python3 -S "$BOX/calls.py" "$server" "$H" "$SYSTEM_PATH" call >"$BOX/$server.call.json" 2>"$BOX/$server.call.err" || true
  check "a_start_under_${server}_is_accepted" python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["started"] == "ready" and d["start_accepted"] == [True], d' "$BOX/$server.call.json"
  check "a_save_under_${server}_is_accepted_and_stop_adds_none" python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["saved"] == "pass" and d["save_accepted"] == [True] and d["auto_saves"] == 0, d' "$BOX/$server.call.json"
  check "a_verification_under_${server}_is_bound_to_the_task" python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["verification_bound"] == [True], d' "$BOX/$server.call.json"
  H=$BOX/$server.refused; mkdir -p "$H/.local/bin"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
  env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$H/prefix" >/dev/null 2>&1
  python3 -S "$BOX/calls.py" "$server" "$H" "$SYSTEM_PATH" refused >"$BOX/$server.refused.json" 2>"$BOX/$server.refused.err" || true
  check "a_refused_save_under_${server}_is_said_at_stop" python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["saved"] == "failed" and d["refusal_said"], d' "$BOX/$server.refused.json"
done
check the_three_names_read_the_same python3 -S -c 'import json,sys; a=[json.load(open(p)) for p in sys.argv[1:]]; assert all(x == a[0] for x in a), a' "$BOX/vcord.call.json" "$BOX/cord-memory.call.json" "$BOX/cord_memory.call.json"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
