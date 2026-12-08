"""Report-language checks through the installed CLI, MCP and display hook."""
import hashlib
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]


class ReportLanguage(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        box = tempfile.TemporaryDirectory()
        cls.addClassCleanup(box.cleanup)
        cls.root = Path(box.name).resolve()
        cls.pack = cls.root / "pack"
        native = Path(os.environ["PLG_TEST_NATIVE_DIR"]) / "cord-plg-native"
        subprocess.run(["sh", ROOT / "scripts/make-private-pack.sh", "--out", cls.pack,
                        "--native", native], check=True, stdout=subprocess.DEVNULL)

    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir=self.root)
        self.addCleanup(directory.cleanup)
        home = Path(directory.name)
        self.work = home / "work"
        self.work.mkdir()
        self.prefix = home / ".vcord"
        self.env = {"HOME": str(home), "LANG": "C", "GIT_CONFIG_NOSYSTEM": "1",
                    "PATH": f"{home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin"}
        (home / ".local/bin").mkdir(parents=True)
        self.call(["git", "init", "-q"])
        self.call(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                   "commit", "--allow-empty", "-qm", "base"])
        self.call([self.pack / "install"])
        self.fields = dict(objective="Summarize the task named「發布」", stage="準備完畢",
                           unresolved=["Check 文件"], next="檢查輸出", constraints=[], evidenceRefs=[])

    def call(self, args, stdin=None, host=None):
        env = self.env if host is None else dict(self.env, CORD_PLG_HOST=host)
        result = subprocess.run(args, input=stdin, text=True, capture_output=True,
                                env=env, cwd=self.work, timeout=90)
        self.assertEqual(result.returncode, 0, (args, result.stdout, result.stderr))
        return result.stdout

    def mcp(self, name, **args):
        messages = [dict(id=0, method="initialize", params={}),
                    dict(id=1, method="tools/call",
                         params=dict(name=name, arguments=dict(workspace=str(self.work), **args)))]
        lines = "".join(json.dumps(dict(jsonrpc="2.0", **m)) + "\n" for m in messages)
        output = self.call(["vcord", "mcp"], lines, "codex")
        return next(r["result"] for r in map(json.loads, output.splitlines()) if r.get("id") == 1)

    def report(self, **args):
        receipt = self.mcp("memory_save", report=True, **args)
        self.assertFalse(receipt.get("isError"), receipt)
        return receipt["structuredContent"]["user_report"]

    def preference(self, *value):
        return self.call(["vcord", "config", "report-language", *value]).strip()

    def test_terminal_preference_and_upgrade(self):
        self.assertEqual(self.preference(), "auto")
        empty = self.call(["vcord", "--lang", "zh", "memory", "report"])
        self.assertIn("尚未保存任务", empty)
        self.assertFalse(self.mcp("memory_save", fields=self.fields).get("isError"))
        def view(*options):
            return self.call(["vcord", *options, "memory", "report"])
        self.assertIn("task report", view())
        machine = json.loads(view("--json"))
        self.call([self.pack / "install", "--lang", "en"])
        self.assertEqual(self.preference("zh"), "zh")
        self.call([self.pack / "install"])
        settings = json.loads((self.prefix / "ui.json").read_text())
        self.assertEqual((settings["lang"], settings["report_language"]), ("en", "zh"))
        self.assertIn("任务报告", view())
        self.assertIn("task report", view("--lang", "en"))
        self.assertEqual(self.preference(), "zh")
        self.assertEqual(json.loads(view("--lang", "zh", "--json")), machine)
        self.assertEqual(self.preference("auto"), "auto")
        self.assertIn("task report", view())

    def test_one_time_language_and_retrieval(self):
        work = self.mcp("memory_start", new_task=True)["structuredContent"]["work_id"]
        self.preference("zh")
        first = self.report(work_id=work, fields=self.fields, report_language="en")
        self.assertIn("**Cord report: task update**", first["text"])
        for raw in ("「發布」", "準備完畢", "檢查輸出"):
            self.assertIn(raw, first["text"])
        self.assertEqual(self.preference(), "zh")
        other = self.mcp("memory_start", new_task=True)["structuredContent"]["work_id"]
        other_fields = dict(self.fields, objective="A separate task")
        other_report = self.report(work_id=other, fields=other_fields)
        self.assertIn("**Cord report：任务进展**", other_report["text"])
        self.assertIn("A separate task", other_report["text"])
        self.assertNotIn("「發布」", other_report["text"])
        second = self.report(work_id=work, stage_note="繼續")
        self.assertIn("**Cord report：任务进展**", second["text"])
        replay = json.loads(self.call(["vcord", *shlex.split(first["retrieve"])[1:]]))
        self.assertEqual(replay["text"], first["text"])
        digest = hashlib.sha256(replay["text"].encode()).hexdigest()
        self.assertIn(digest, first["retrieve"])
        self.assertNotEqual(first["retrieve"], second["retrieve"])
        def head():
            report = self.call(["vcord", "--json", "memory", "report", "--work-id", work])
            return json.loads(report)["work"]["capsule_sha256"]
        before = head()
        for invalid in ({"report_language": "en"}, {"report": True, "report_language": "auto"}):
            rejected = self.mcp("memory_save", work_id=work, stage_note="invalid", **invalid)
            self.assertTrue(rejected.get("isError"), rejected)
            self.assertEqual(rejected["structuredContent"]["reason_class"], "invalid_arguments")
            self.assertEqual(head(), before)

    def test_display_marker_uses_prompt_or_stored_preference(self):
        sid = "report-language-fixture"
        def hook(command, **payload):
            data = dict(session_id=sid, cwd=str(self.work), **payload)
            return self.call(["vcord", *command], json.dumps(data), "claude-code")
        hook(["start", "--hook"], hook_event_name="SessionStart", source="startup")
        hook(["hook", "user-prompt"], hook_event_name="UserPromptSubmit",
             prompt="Summarize the task named「發布」")
        saved = self.mcp("memory_save", fields=self.fields)
        self.assertFalse(saved.get("isError"), saved)
        hook(["hook", "post-tool"], hook_event_name="PostToolUse",
             tool_name="mcp__vcord__memory_save", tool_use_id="save-report",
             tool_input={"fields": self.fields}, tool_response=saved["content"][0]["text"])
        def show(message):
            out = hook(["hook", "message-display"], hook_event_name="MessageDisplay",
                       turn_id=message, message_id=message, index=0, final=True, delta="Cord report:")
            return json.loads(out)["hookSpecificOutput"]["displayContent"]
        english = show("english")
        self.assertIn("**Cord report: task update**", english)
        self.assertIn("「發布」", english)
        self.preference("zh")
        self.assertIn("**Cord report：任务进展**", show("chinese"))
        self.assertEqual(show("english"), english)
        self.preference("auto")
        for message, prompt, title in (
            ("mixed", "合并 PR", "**Cord report：任务进展**"),
            ("equal", "查 CI", "**Cord report：任务进展**"),
            ("document", "review 一下 SECURITY.md", "**Cord report: task update**"),
        ):
            with self.subTest(prompt=prompt):
                hook(["hook", "user-prompt"], hook_event_name="UserPromptSubmit", prompt=prompt)
                self.assertIn(title, show(message))


if __name__ == "__main__":
    result = unittest.TestResult()
    unittest.defaultTestLoader.loadTestsFromTestCase(ReportLanguage).run(result)
    for case, trace in result.errors + result.failures:
        print(f"{case}:\n{trace}", file=sys.stderr)
    failures = len(result.errors) + len(result.failures)
    print(f"summary pass={max(0, result.testsRun - failures)} failed={failures}")
    sys.exit(0 if result.wasSuccessful() and result.testsRun > 0 else 1)
