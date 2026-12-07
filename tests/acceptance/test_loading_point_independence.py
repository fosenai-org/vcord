#!/usr/bin/env python3
"""Independent installer projections; real helper, isolated host files, no model."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / "bin/lib/plg-loading-point-projection.sh"


class LoadingPointIndependence(unittest.TestCase):
    def setUp(self):
        retained = os.environ.get("CORD_LOADING_POINT_EVIDENCE")
        if retained:
            self.root = Path(retained) / self._testMethodName
            self.root.mkdir(parents=True, exist_ok=False)
        else:
            box = tempfile.TemporaryDirectory(prefix="cord-loading-points-")
            self.addCleanup(box.cleanup)
            self.root = Path(box.name)
        self.home = self.root / "home"
        self.host = self.home / ".test-agent"
        self.host.mkdir(parents=True)
        self.prefix = self.root / "prefix"
        self.prefix.mkdir()
        self.adapters = self.root / "adapters"
        self.adapters.mkdir()
        self.state = self.prefix / "loading-points.json"
        self.seq = 0
        self.descriptor = {
            "kind": "cord-plg-loading-point", "name": "test-agent",
            "home_dir": ".test-agent", "instruction_file": ".test-agent/RULES.md",
            "hook": {"file": ".test-agent/hooks.json", "format": "json-hooks"},
            "mcp": {"file": ".test-agent/mcp.json", "format": "json-mcp-servers",
                    "server": "vcord"},
        }
        (self.host / "RULES.md").write_text("user instruction\n")
        (self.host / "hooks.json").write_text('{"theme":"dark"}\n')

    def call(self, op, install_id="test-install"):
        args = [str(self.state)]
        if op == "apply":
            (self.adapters / "test.json").write_text(json.dumps(self.descriptor))
            args = [str(self.home), str(self.prefix), install_id,
                    str(self.adapters), str(self.state)]
        self.seq += 1
        result = subprocess.run(
            ["sh", "-c", '. "$1"; shift; op=$1; shift; "plg_loading_points_$op" "$@"',
             "loading-point-test", str(HELPER), op, *args],
            env=dict(os.environ, SCRIPT_DIR=str(ROOT / "bin")),
            text=True, capture_output=True, timeout=15,
        )
        (self.root / f"{self.seq:02d}-{op}.json").write_text(json.dumps({
            "returncode": result.returncode, "stdout": result.stdout, "stderr": result.stderr,
        }, indent=2))
        return result

    def status(self, name):
        rows = json.loads(self.state.read_text())["results"]
        return next(row for row in rows if row["name"] == name)["status"]

    def configured(self):
        mcp = self.descriptor["mcp"]
        path = self.home / mcp["file"]
        text = path.read_text()
        command = str(self.prefix / "bin/cord-plg")
        if mcp["format"] == "json-mcp-servers":
            entry = json.loads(text)[mcp.get("root_key", "mcpServers")][mcp["server"]]
            self.assertEqual(entry["command"], command)
            self.assertEqual(entry["args"], ["mcp"])
        else:
            self.assertEqual(text.count("[mcp_servers.vcord]"), 1)
            self.assertIn("command = " + json.dumps(command), text)
        self.assertEqual(self.status("test-agent-mcp"), "pass")

    def toml(self):
        self.descriptor["hook"] = {"file": ".test-agent/hooks.toml", "format": "toml-hooks"}
        self.descriptor["mcp"] = {"file": ".test-agent/mcp.toml", "format": "toml-mcp-servers",
                                  "server": "vcord"}
        (self.host / "hooks.toml").write_text('model = "user-model"\n')

    def test_01_json(self):
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.call("check").returncode, 0)
        self.assertEqual(self.status("test-agent-hook"), "pass")

    def test_02_toml(self):
        self.toml()
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.call("check").returncode, 0)

    def mcp_only(self):
        self.descriptor.pop("instruction_file")
        self.descriptor.pop("hook")
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.status("test-agent-instruction"), "not_applicable")
        self.assertEqual(self.status("test-agent-hook"), "not_applicable")
        self.assertEqual(self.call("check").returncode, 0)
        self.assertEqual(self.call("remove").returncode, 0)
        self.assertNotIn(str(self.prefix), (self.home / self.descriptor["mcp"]["file"]).read_text())

    def test_03_mcp_only_json(self):
        self.mcp_only()

    def test_04_mcp_only_toml(self):
        self.toml()
        self.mcp_only()

    def refused_hook(self):
        hook = self.home / self.descriptor["hook"]["file"]
        before = hook.read_bytes() if hook.is_file() else None
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.status("test-agent-hook"), "failed")
        self.assertNotEqual(self.call("check").returncode, 0)
        self.configured()
        self.call("remove")
        if before is not None:
            self.assertEqual(hook.read_bytes(), before)
        self.assertNotIn("cord-plg:begin", (self.host / "RULES.md").read_text())
        self.assertNotIn(str(self.prefix), (self.home / self.descriptor["mcp"]["file"]).read_text())

    def test_05_invalid_hook_json(self):
        (self.host / "hooks.json").write_text("{broken\n")
        self.refused_hook()

    def test_06_hook_symlink(self):
        target = self.root / "outside.json"
        target.write_text("outside\n")
        (self.host / "hooks.json").unlink()
        (self.host / "hooks.json").symlink_to(target)
        self.refused_hook()
        self.assertTrue((self.host / "hooks.json").is_symlink())

    def test_07_unknown_hook_format(self):
        self.descriptor["hook"]["format"] = "unsupported"
        self.refused_hook()

    def test_08_hook_write_failure(self):
        parent = self.host / "not-a-directory"
        parent.write_text("keep\n")
        self.descriptor["hook"]["file"] = ".test-agent/not-a-directory/hooks.json"
        self.refused_hook()
        self.assertEqual(parent.read_text(), "keep\n")

    def test_09_instruction_symlink(self):
        target = self.root / "outside.md"
        target.write_text("keep\n")
        (self.host / "RULES.md").unlink()
        (self.host / "RULES.md").symlink_to(target)
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.status("test-agent-instruction"), "failed")
        self.assertEqual(self.status("test-agent-hook"), "pass")
        self.call("remove")
        self.assertEqual(target.read_text(), "keep\n")

    def conflict(self, text):
        path = self.home / self.descriptor["mcp"]["file"]
        path.write_text(text)
        self.assertEqual(self.call("apply").returncode, 0)
        self.assertEqual(self.status("test-agent-mcp"), "failed")
        self.assertEqual(self.status("test-agent-hook"), "pass")
        self.assertNotEqual(self.call("check").returncode, 0)
        self.call("remove")
        self.assertEqual(path.read_text(), text)

    def test_10_json_mcp_conflict(self):
        self.conflict('{"mcpServers":{"vcord":{"command":"user-server"}}}\n')

    def test_11_toml_mcp_conflict(self):
        self.toml()
        self.conflict('[mcp_servers.vcord]\ncommand = "user-server"\n')

    def test_12_shared_invalid_file(self):
        self.descriptor["mcp"]["file"] = self.descriptor["hook"]["file"]
        text = "{invalid\n"
        (self.host / "hooks.json").write_text(text)
        self.assertEqual(self.call("apply").returncode, 0)
        for component in ("hook", "mcp"):
            self.assertEqual(self.status("test-agent-" + component), "failed")
        self.call("remove")
        self.assertEqual((self.host / "hooks.json").read_text(), text)

    def test_13_existing_permissions(self):
        self.toml()
        text = 'default_permissions = "user-profile"\n'
        path = self.host / "mcp.toml"
        path.write_text(text)
        self.descriptor["sandbox"] = {
            "file": ".test-agent/mcp.toml", "format": "toml-permission-profile",
            "profile": "cord-plg", "grant_dirs": ["workspace-checkpoints"],
        }
        self.assertEqual(self.call("apply").returncode, 0)
        self.configured()
        self.assertEqual(self.status("test-agent-sandbox"), "failed")
        self.call("remove")
        self.assertEqual(path.read_text(), text)

    def test_14_absent_host(self):
        self.descriptor["home_dir"] = ".absent"
        self.assertEqual(self.call("apply").returncode, 0)
        self.assertEqual(self.status("test-agent"), "not_applicable")
        self.assertFalse((self.home / ".absent").exists())
        self.assertEqual(self.call("check").returncode, 0)

    def test_15_legacy_record(self):
        self.call("apply")
        state = json.loads(self.state.read_text())
        for point in state["points"]:
            for key in list(point):
                if key.endswith("_owned") or key.startswith(("instruction_status", "instruction_detail", "hook_status", "hook_detail")):
                    point.pop(key)
        state["results"] = [r for r in state["results"] if not r["name"].endswith(("-hook", "-instruction"))]
        self.state.write_text(json.dumps(state))
        self.assertEqual(self.call("check").returncode, 0)
        self.configured()
        self.call("remove")
        self.assertEqual((self.host / "RULES.md").read_text(), "user instruction\n")

    def test_16_partial_repair_upgrade_and_remove(self):
        (self.host / "hooks.json").write_text("{broken\n")
        self.call("apply")
        self.configured()
        self.assertEqual(self.status("test-agent-hook"), "failed")
        (self.host / "hooks.json").write_text('{"theme":"dark"}\n')
        for _ in range(2):
            self.assertEqual(self.call("apply", "repaired-install").returncode, 0)
        self.assertEqual(self.call("check").returncode, 0)
        obj = json.loads((self.host / "hooks.json").read_text())
        for entries in obj["hooks"].values():
            self.assertEqual(len(entries), 1)
        self.assertEqual((self.host / "RULES.md").read_text().count("cord-plg:begin"), 1)
        # A later failed projection must retain ownership of the earlier entry.
        self.descriptor["hook"]["format"] = "unsupported"
        self.call("apply", "failed-upgrade")
        self.assertEqual(self.status("test-agent-hook"), "failed")
        self.configured()
        self.call("remove")
        obj = json.loads((self.host / "hooks.json").read_text())
        self.assertEqual(obj["theme"], "dark")
        self.assertNotIn(str(self.prefix), json.dumps(obj))
        self.assertEqual((self.host / "RULES.md").read_text(), "user instruction\n")


def installed(args):
    """Reuse the standalone harness; synthetic host descriptors, real MCP."""
    from types import SimpleNamespace
    sys.path.insert(0, str(ROOT / "tests/eval"))
    from standalone_pack import Harness, PROTOCOL, digest, parse_last_json

    args.evidence_dir.mkdir(parents=True, exist_ok=False)
    passed = 0
    for shape in ("json", "toml"):
        h = Harness(SimpleNamespace(native=args.native, legacy_native=None,
                    evidence_dir=args.evidence_dir / shape, timeout=60))
        for key in list(h.env):
            if key.startswith("CORD_"):
                h.env.pop(key)

        def require(name, condition, detail=""):
            if not h.check(name, condition, detail):
                raise AssertionError(name)

        def install(label):
            rc, out, err = h.call(label, [h.pack / "install", "--json", "--prefix", h.prefix])
            obj = parse_last_json(out)
            require(label, rc == 0 and isinstance(obj, dict) and obj.get("result") == "pass", err)
            return {p["name"]: p["status"] for p in obj["loading_points"]}

        def rpc(label, calls):
            requests = [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": PROTOCOL, "capabilities": {},
                    "clientInfo": {"name": "loading-point-acceptance", "version": "1"}}},
                {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            ] + [{"jsonrpc": "2.0", "id": i, "method": "tools/call",
                  "params": {"name": name, "arguments": {"workspace": str(h.workspace), **values}}}
                 for i, (name, values) in enumerate(calls, 3)]
            raw = ("\n".join(json.dumps(r) for r in requests) + "\n").encode()
            (h.calls_dir / (label + ".requests.jsonl")).write_bytes(raw)
            rc, out, err = h.call(label, command, cwd=h.workspace, stdin=raw)
            replies = {r["id"]: r for r in map(json.loads, out.splitlines()) if "id" in r}
            require(label + " clean EOF", rc == 0, err)
            require(label + " core tools", [t["name"] for t in replies[2]["result"]["tools"]]
                    == ["memory_start", "memory_save", "verify"])
            results = []
            for i, (name, _) in enumerate(calls, 3):
                reply = replies.get(i, {})
                result = reply.get("result", {})
                require(label + " " + name, "result" in reply and not result.get("isError")
                        and result.get("structuredContent", {}).get("result") in ("pass", "ready"), reply)
                results.append(result)
            return results

        completed = False
        try:
            require("pack", h.make_pack())
            host = h.home / ".test-agent"
            host.mkdir()
            config = host / ("mcp." + shape)
            user_config = '{"theme":"user"}\n' if shape == "json" else 'theme = "user"\n'
            config.write_text(user_config)
            descriptor = {
                "kind": "cord-plg-loading-point", "name": "test-agent", "home_dir": ".test-agent",
                "mcp": {"file": str(config.relative_to(h.home)),
                        "format": shape + "-mcp-servers", "server": "vcord"},
            }
            hook = host / "hooks.json"
            if shape == "json":
                hook.write_text("{broken\n")
                descriptor["hook"] = {"file": ".test-agent/hooks.json", "format": "json-hooks"}
            adapter = h.pack / "bin/adapters/loading-points/test-agent.json"
            adapter.write_text(json.dumps(descriptor))
            states = install("install")
            require("independent MCP registration", states["test-agent-mcp"] == "pass"
                    and states["test-agent-hook"] == ("failed" if shape == "json" else "not_applicable"), states)
            # Launch exactly the command written for the host, without developer-prefix overrides.
            if shape == "json":
                entry = json.loads(config.read_text())["mcpServers"]["vcord"]
                command = [entry["command"], *entry["args"]]
            else:
                import re
                text = config.read_text()
                command = [json.loads(re.search(r"^command = (.+)$", text, re.M)[1]),
                           *json.loads(re.search(r"^args = (.+)$", text, re.M)[1])]
            h.setup_workspace()
            start = rpc("new-task", [("memory_start", {"new_task": True})])[0]["structuredContent"]
            work_id = start["work_id"]
            require("explicit work identity", isinstance(work_id, str) and bool(work_id))
            fields = {"objective": "continue installed MCP work", "constraints": ["preserve user files"],
                      "unresolved": ["check the remaining requirement"], "next": "inspect the pending change"}
            rpc("save-verify", [("memory_save", {"work_id": work_id, "fields": fields}),
                                ("verify", {"work_id": work_id, "command": "test -f tracked.txt"})])
            view = rpc("new-connection", [("memory_start", {"work_id": work_id})])[0]
            sc = view["structuredContent"]
            require("restored identity", sc["work_id"] == work_id and sc.get("mode") == "resume", sc)
            text = sc["agent_view"]["text"]
            require("rendered view reaches content", any(c.get("text") == text for c in view["content"]))
            for key, value in fields.items():
                require("restore " + key, (value if isinstance(value, str) else value[0]) in text)
            if shape == "json":
                hook.write_text('{"theme":"user"}\n')
                states = install("repair-upgrade")
                require("hook repaired", states["test-agent-hook"] == "pass", states)
                descriptor["hook"]["format"] = "unsupported"
                adapter.write_text(json.dumps(descriptor))
                states = install("failed-hook-upgrade")
                require("failed upgrade keeps MCP", states["test-agent-hook"] == "failed"
                        and states["test-agent-mcp"] == "pass", states)
                state = json.loads((h.prefix / "loading-points.json").read_text())
                point = next(p for p in state["points"] if p["name"] == "test-agent")
                require("upgrade retains old hook ownership", point["hook_owned"]
                        and point["hook_format"] == "json-hooks", point)
            else:
                install("reinstall")
                require("no duplicate MCP", config.read_text().count("[mcp_servers.vcord]") == 1)
            resumed = rpc("after-upgrade", [("memory_start", {"work_id": work_id})])[0]["structuredContent"]
            require("upgrade preserves continuation", resumed["agent_view"]["text"] == text)
            rc, _, err = h.cli_call("uninstall", ["uninstall", "--prefix", str(h.prefix)])
            require("uninstall", rc == 0, err)
            require("uninstall preserves user config", str(h.prefix) not in config.read_text()
                    and "user" in config.read_text())
            if shape == "json":
                require("uninstall removes old owned hook", str(h.prefix) not in hook.read_text()
                        and json.loads(hook.read_text())["theme"] == "user")
            completed = True
            passed += 1
        finally:
            report = {"result": "pass" if completed and all(c["result"] == "pass" for c in h.checks) else "failed",
                      "native_sha256": digest(h.native), "calls": h.calls, "checks": h.checks}
            (h.root / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"installed_flows": passed, "required": 2, "evidence_dir": str(args.evidence_dir)}))


if __name__ == "__main__":
    if "--installed" in sys.argv:
        import argparse
        parser = argparse.ArgumentParser()
        parser.add_argument("--installed", action="store_true")
        parser.add_argument("--native", type=Path, required=True)
        parser.add_argument("--evidence-dir", type=Path, required=True)
        installed(parser.parse_args())
    else:
        unittest.main()
