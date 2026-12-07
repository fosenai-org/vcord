"""A window opened before the rename, across the upgrade that renames the host registration.

The host keeps an MCP connection it started from the entry it had (cord-memory); the upgrade moves
that entry to vcord. The old connection keeps serving the same task with its report scope going on.
A window opened after starts the server from the vcord entry exactly as the host would, gets the same
server, and can read the earlier report without changing anything.
"""
import hashlib
import json
from pathlib import Path
import select
import subprocess
import sys

home, prefix, pack, system_path = (Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4])
work = home / "work"; work.mkdir()
env = {"HOME": str(home), "PATH": f"{home}/.local/bin:{system_path}", "LANG": "C", "GIT_CONFIG_NOSYSTEM": "1"}
results = []


def check(name, ok, detail=""):
    results.append(bool(ok))
    print(("ok " if ok else "not ok ") + name + ("" if ok else "  # " + str(detail)[:300]), flush=True)


def run(*cmd, data=None):
    p = subprocess.run([str(c) for c in cmd], env=env, cwd=work, input=data, text=True, capture_output=True, timeout=300)
    return p.returncode, p.stdout, p.stderr


class Connection:
    def __init__(self, command, args, extra=None):
        self.p = subprocess.Popen([command, *args], cwd=work, env={**env, **(extra or {})}, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.n = 0
        self.hello = self.rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                                             "clientInfo": {"name": "rename-window", "version": "1"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        self.p.stdin.flush()

    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        assert select.select([self.p.stdout], [], [], 120)[0], "MCP reply timed out"
        return json.loads(self.p.stdout.readline())

    def call(self, name, **arguments):
        reply = self.rpc("tools/call", {"name": name, "arguments": {"workspace": str(work), **arguments}})
        return reply.get("result", {}).get("structuredContent", {})

    def close(self):
        self.p.stdin.close(); self.p.wait(timeout=30)


def registered(key):
    return json.loads((home / ".claude.json").read_text())["mcpServers"].get(key)


run("git", "init", "-q")
run("git", "-c", "user.name=probe", "-c", "user.email=probe@example.invalid", "commit", "-q", "--allow-empty", "-m", "probe")

# Before: the entry an install made under the earlier name, and a window connected through it.
earlier = registered("cord-memory")
check("before_the_upgrade_the_host_lists_the_earlier_name", earlier is not None and registered("vcord") is None, list(
    json.loads((home / ".claude.json").read_text())["mcpServers"]))
old = Connection(earlier["command"], earlier["args"], earlier.get("env"))
work_id = old.call("memory_start", new_task=True).get("work_id")
first = old.call("memory_save", work_id=work_id, stage_note="before the upgrade", report=True)
report = first.get("user_report", {})
check("the_old_window_saves_before_the_upgrade", first.get("result") == "pass" and isinstance(work_id, str) and work_id
      and isinstance(report.get("text_sha256"), str) and isinstance(report.get("retrieve"), str), first)

code, out, err = run(pack / "install", "--verbose", "--prefix", prefix)
check("the_upgrade_moves_the_host_entry_to_vcord", code == 0 and registered("vcord") is not None
      and registered("cord-memory") is None, (code, err[-300:]))

after = old.call("memory_save", work_id=work_id, stage_note="after the upgrade", report=True)
continued = after.get("user_report", {})
check("the_old_window_keeps_its_task_across_the_upgrade", after.get("result") == "pass" and after.get("work_id") == work_id, after)
check("and_its_report_scope_goes_on", continued.get("connection_id") == report.get("connection_id")
      and continued.get("scope", {}).get("previous", {}).get("report_sha256") == report.get("text_sha256"), continued)
old.close()

# After: a window opened now starts the server from the vcord entry, as the host does.
entry = registered("vcord")
new = Connection(entry["command"], entry["args"], entry.get("env"))
check("the_vcord_entry_starts_the_same_server", new.hello.get("result", {}).get("serverInfo", {}).get("name") == "cord-memory", new.hello)
tools = {t["name"] for t in new.rpc("tools/list", {}).get("result", {}).get("tools", [])}
check("with_the_same_tools", {"memory_start", "memory_save", "verify"} <= tools, tools)
resumed = new.call("memory_start", work_id=work_id)
check("a_new_window_selects_the_task_again_and_finds_it", resumed.get("result") == "ready" and resumed.get("work_id") == work_id, resumed)
new.close()

store = prefix / "sessions"
before_bytes = hashlib.sha256(b"".join(p.read_bytes() for p in sorted(store.rglob("*")) if p.is_file())).hexdigest()
import shlex
retrieve = shlex.split(report.get("retrieve", ""))
code, out, err = run(prefix / "bin/cord-plg", *retrieve[1:]) if retrieve[:1] == ["cord-plg"] else (None, "", "no retrieve line")
again = json.loads(out.strip().splitlines()[-1]) if out.strip() else {}
after_bytes = hashlib.sha256(b"".join(p.read_bytes() for p in sorted(store.rglob("*")) if p.is_file())).hexdigest()
check("the_earlier_report_reads_back_unchanged", code == 0 and again.get("result") == "pass" and again.get("read_only") is True
      and again.get("report_id") == report["text_sha256"], (code, out[-300:], err[-300:]))
check("and_reading_it_writes_nothing", before_bytes == after_bytes)
sys.exit(0 if all(results) else 1)
