"""Check the user-facing language through the shipped archive and installed commands."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TAG = "v0.0.0-ui"


class PublicCLI(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.box = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.box.cleanup)
        cls.release = Path(cls.box.name) / "release"
        native = Path(os.environ["PLG_TEST_NATIVE_DIR"]) / "cord-plg-native"
        subprocess.run(["sh", ROOT / "scripts/make-release.sh", "--version", TAG,
                        "--out", cls.release, "--native", native], check=True,
                       stdout=subprocess.DEVNULL)

    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir=self.box.name)
        self.addCleanup(directory.cleanup)
        self.home = Path(directory.name).resolve()
        self.bin = self.home / ".local/bin"
        self.bin.mkdir(parents=True, mode=0o700)
        self.work = self.home / "work"
        self.work.mkdir()
        subprocess.run(["git", "init", "-q", self.work], check=True)
        subprocess.run(["git", "-C", self.work, "-c", "user.name=T",
                        "-c", "user.email=t@example.invalid", "commit", "-q",
                        "--allow-empty", "-m", "first"], check=True)
        self.ui = self.home / ".vcord/ui.json"

    def call(self, args, *, locale=None, ok=True, cwd=None, stderr=False):
        env = {"HOME": str(self.home), "PATH": str(self.bin) + os.pathsep + "/usr/bin:/bin:/usr/sbin:/sbin",
               "GIT_CONFIG_NOSYSTEM": "1"}
        env.update(locale or {})
        result = subprocess.run(args, cwd=cwd or self.work, env=env, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=90)
        self.assertEqual(result.returncode == 0, ok, (args, result.stdout, result.stderr))
        return result.stderr if stderr else result.stdout

    def install(self, *args, locale=None):
        return self.call(["sh", self.release / "install.sh", TAG, *args], locale=locale)

    def test_default_archive_and_locale(self):
        with tarfile.open(next(self.release.glob("*.tar.gz"))) as archive:
            self.assertFalse(any(p.name.endswith("/ui.json") for p in archive))
        self.assertIn("Next: vcord start", self.install(locale={"LANG": "en_US.UTF-8"}))
        self.assertFalse(self.ui.exists())
        for variables, chinese in [
            ({}, False), ({"LANG": "POSIX"}, False), ({"LANG": "az_ZH"}, False),
            ({"LANG": "zh-Hant"}, True), ({"LC_ALL": "C", "LANG": "zh_CN"}, False),
            ({"LC_ALL": "", "LC_MESSAGES": "zh_TW.UTF-8", "LANG": "en_US"}, True),
        ]:
            with self.subTest(locale=variables):
                text = self.call(["vcord", "doctor"], locale=variables)
                self.assertIn("✓ vcord 仍处于就绪状态" if chinese else "✓ vcord is still ready", text)
                self.assertIn("下一步：vcord start" if chinese else "Next: vcord start", text)
        self.assertIn("vcord 已就绪", self.call(["vcord", "start"], locale={"LANG": "zh"}))
        self.assertIn("vcord is ready", self.call(["vcord", "start"]))
        self.assertIn("Usage: vcord", self.call(["vcord", "help"]))
        self.assertIn("安装时保存偏好", self.call(["vcord", "--lang", "zh", "help"]))
        self.assertIn("vcord --json start", self.call(["vcord", "start"], cwd=self.home, ok=False))
        self.assertFalse(self.ui.exists())

    def test_explicit_and_upgrade(self):
        self.assertIn("已选择" if sys.platform == "darwin" else "使用本地安装包",
                      self.install(locale={"LANG": "zh_CN"}))
        self.assertFalse(self.ui.exists())
        self.assertIn("Next: vcord start", self.install("--lang", "en", locale={"LANG": "zh"}))
        self.assertEqual(json.loads(self.ui.read_text())["lang"], "en")
        self.assertIn("Next: vcord start", self.install(locale={"LANG": "zh"}))
        self.assertIn("vcord 已安装", self.call(["vcord", "--lang", "zh", "status"]))
        self.assertEqual(json.loads(self.ui.read_text())["lang"], "en")
        self.assertIn("已移除", self.call(["vcord", "--lang", "zh", "uninstall"]))

    def test_explicit_package_language(self):
        native = Path(os.environ["PLG_TEST_NATIVE_DIR"]) / "cord-plg-native"
        for lang, locale in [("zh", "C"), ("en", "zh_CN.UTF-8")]:
            with self.subTest(lang=lang), tempfile.TemporaryDirectory(dir=self.home) as directory:
                pack = Path(directory) / "pack"
                subprocess.run(["sh", ROOT / "scripts/make-private-pack.sh", "--out", pack,
                                "--native", native, "--lang", lang], check=True, stdout=subprocess.DEVNULL)
                result = self.call([pack / "install", "--json"], locale={"LANG": locale})
                self.assertEqual(json.loads(result)["next"], "cord-plg start")
                self.assertEqual(json.loads(self.ui.read_text())["lang"], lang)
                self.assertIn("vcord 仍处于就绪状态" if lang == "zh" else "vcord is still ready",
                              self.call(["vcord", "doctor"], locale={"LANG": locale}))
                self.call(["vcord", "uninstall"])

    def test_failure_alias_and_machine_receipts(self):
        bootstrap = ["sh", self.release / "install.sh", "not/a/tag"]
        self.assertIn("bad tag", self.call(bootstrap, ok=False, stderr=True))
        self.assertIn("发行标签无效", self.call(bootstrap + ["--lang", "zh"], ok=False, stderr=True))
        self.install("--lang", "zh")
        cli = ["vcord", "--lang", "en"]
        self.assertIn("Next: vcord help", self.call([*cli, "--bad-option"], ok=False))
        self.assertIn("下一步：vcord help", self.call(["vcord", "--bad-option"], ok=False))
        self.assertIn("cord-plg start", self.call(["cord-plg", "status"]))
        def receipt(command, lang, *args, ok=True):
            return json.loads(self.call([command, "--lang", lang, "--json", *args], ok=ok))
        for args, ok in [(["status"], True), (["--bad-option"], False)]:
            new = receipt("vcord", "zh", *args, ok=ok)
            self.assertEqual(new, receipt("vcord", "en", *args, ok=ok))
            legacy = receipt("cord-plg", "en", *args, ok=ok)
            self.assertEqual(new.pop("next"), "vcord " + ("start" if ok else "help"))
            self.assertEqual(legacy.pop("next"), "cord-plg " + ("start" if ok else "help"))
            self.assertEqual(new, legacy)


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(PublicCLI)
    result = unittest.TestResult()
    suite.run(result)
    for case, trace in result.errors + result.failures:
        print(f"{case}:\n{trace}", file=sys.stderr)
    failed = len(result.errors) + len(result.failures)
    print(f"summary pass={max(0, result.testsRun - failed)} failed={failed}", flush=True)
    sys.exit(0 if result.wasSuccessful() else 1)
