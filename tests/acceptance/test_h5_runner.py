"""Regression checks for the runner's count-independent completion predicate."""
from pathlib import Path
import subprocess
import tempfile
import unittest
import importlib.util
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / "tests/acceptance/lib/summary.sh"
spec = importlib.util.spec_from_file_location("results", HELPER.with_name("results.py"))
results = importlib.util.module_from_spec(spec)
spec.loader.exec_module(results)


class SummaryTests(unittest.TestCase):
    def test_python_terminal_report_is_bound_to_its_own_count(self):
        good = "Ran 1 test in 0.01s\n\nOK\n"
        self.assertTrue(results.python_result_ok(good))
        for tail in ("Ran 0 tests in 0.01s\n\nOK\n", "failed later\n",
                     "Ran 1 test in 0.01s\n\nOK (skipped=1)\n", "\n"):
            self.assertFalse(results.python_result_ok(good + tail))
        self.assertFalse(results.python_result_ok("OK\n"))
        self.assertTrue(results.python_result_ok("summary pass=2 failed=0\n"))

    def test_installed_empty_unknown_inconsistent_or_malformed_never_pass(self):
        good = {"result": "pass", "checks": [{"result": "pass"}]}
        self.assertTrue(results.installed_result_ok(good))
        for bad in ({}, None, {**good, "checks": []}, {**good, "checks": [None]},
                    {**good, "checks": [{"result": "inconclusive"}]},
                    {**good, "checks": [{"result": "failed"}]},
                    {**good, "failed": 1}, {**good, "inconclusive": 1},
                    {**good, "counts": {"pass": 1, "failed": 1, "inconclusive": 0}},
                    {**good, "counts": {"pass": 0, "failed": 0, "inconclusive": 0}}):
            self.assertFalse(results.installed_result_ok(bad))
        self.assertTrue(results.installed_result_ok({**good, "counts": {"pass": 1, "failed": 0, "inconclusive": 0}}))

    def test_only_named_darwin_platform_skip_is_allowed_off_darwin(self):
        raw = ("test_local_evidence_darwin_alias (__main__.GCInventory.test_local_evidence_darwin_alias)"
               " ... skipped 'Darwin /private/tmp alias not available in this fixture'\n"
               "\nRan 13 tests in 1.0s\n\nOK (skipped=1)\n")
        with patch.object(results.sys, "platform", "linux"):
            self.assertTrue(results.python_result_ok(raw, allow_darwin_skip=True))
            self.assertTrue(results.python_result_ok(raw.replace(
                "GCInventory.test_local_evidence_darwin_alias)", "GCInventory)"), allow_darwin_skip=True))
            self.assertFalse(results.python_result_ok(raw))
            self.assertFalse(results.python_result_ok(raw.replace('GCInventory', 'Other'), allow_darwin_skip=True))
            self.assertFalse(results.python_result_ok(raw.replace('Ran 13', 'Ran 1'), allow_darwin_skip=True))
        with patch.object(results.sys, "platform", "darwin"):
            self.assertFalse(results.python_result_ok(raw, allow_darwin_skip=True))

    def check_output(self, output, *, code=0, mode="plain"):
        with tempfile.TemporaryDirectory(prefix="h5-summary-") as box:
            child = Path(box, "child.sh")
            log = Path(box, "child.log")
            # Generated offline fixture, not a product command.
            child.write_text("#!/bin/sh\ncat <<'H5_OUTPUT'\n" + output
                             + "H5_OUTPUT\nexit " + str(code) + "\n")
            result = subprocess.run(
                ["sh", "-c", '. "$1"; sh "$2" >"$3" && acceptance_summary_ok "$3" "$4"',
                 "h5", str(HELPER), str(child), str(log), mode],
                capture_output=True, text=True, timeout=10)
            return result.returncode == 0

    def test_positive_counts_can_change_without_parent_pin(self):
        for count in (1, 2, 25, 26, 1001):
            with self.subTest(count=count):
                self.assertTrue(self.check_output(f"summary pass={count} failed=0\n"))
        self.assertTrue(self.check_output("summary  pass=3 failed=0\n"))

    def test_nonzero_child_never_passes_even_with_success_summary(self):
        for code in (1, 2, 127):
            with self.subTest(code=code):
                self.assertFalse(self.check_output("summary pass=25 failed=0\n", code=code))

    def test_empty_zero_malformed_and_nonterminal_results_fail(self):
        for output in ("", "OK\n", "summary pass=0 failed=0\n",
                       "summary pass=25 failed=1\n", "summary pass=25 failed=00\n",
                       "summary pass=-1 failed=0\n", "summary pass=2.5 failed=0\n",
                       "summary pass=25 failed=0\nfailed late assertion\n",
                       "summary pass=25 failed=0\n\n",
                       "prefix summary pass=25 failed=0\n",
                       "summary pass=25 failed=0 ignored\n"):
            with self.subTest(output=output):
                self.assertFalse(self.check_output(output))

    def test_nested_helper_success_does_not_hide_final_failure(self):
        self.assertFalse(self.check_output("summary pass=25 failed=0\nsummary pass=2 failed=1\n"))
        self.assertTrue(self.check_output("summary pass=25 failed=0\nsummary pass=2 failed=0\n"))

    def test_platform_report_is_explicit_not_a_count_pin(self):
        for flag in ("pass", "not_run"):
            self.assertTrue(self.check_output(f"summary pass=99 failed=0 bsd_flags={flag}\n", mode="bsd_flags"))
        for flag in ("failed", "unknown", "pass trailing"):
            self.assertFalse(self.check_output(f"summary pass=99 failed=0 bsd_flags={flag}\n", mode="bsd_flags"))
        self.assertFalse(self.check_output("summary pass=99 failed=0\n", mode="bsd_flags"))
        self.assertFalse(self.check_output("summary pass=99 failed=0 bsd_flags=pass\n"))
        self.assertFalse(self.check_output("summary pass=99 failed=0\n", mode="typo"))


if __name__ == "__main__":
    unittest.main()
