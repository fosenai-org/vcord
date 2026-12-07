#!/usr/bin/env python3
"""Installed save hints agree with native completion on the same task and basis.

Four states use public CLI/MCP calls, real verification receipts, and fresh
connections. Progress saves remain legal; no Python completion adjudicator is
introduced. Requires an existing pack and never builds or calls models.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import subprocess
import sys

spec = importlib.util.spec_from_file_location(
    "review", Path(__file__).with_name("workflow-review-obligation.py"))
review = importlib.util.module_from_spec(spec)
spec.loader.exec_module(review)
base = review.base
ROOT = Path(__file__).resolve().parents[2]
SOURCE_FILES = [
    "tests/acceptance/save-current-eligibility.py",
    "tests/acceptance/workflow-review-obligation.py",
    "tests/acceptance/workflow-required-verifications.py",
    "rust/src/checkpoint_prepare.rs",
    "rust/src/checkpoint_workflow.rs",
    "rust/src/start_projection.rs",
    "bin/workflows/final-task-v0.json",
]


class Acceptance(review.ReviewAcceptance):
    def inspect_progress(self, task, label, eligible, missing=()):
        before = self.start(task)
        value, error, _ = self.mcp(
            "memory_save", work_id=task, stage_note="Preserving progress: " + label)
        self.check(label + "_mcp_progress_saved", not error and value.get("result") == "pass", value)
        self.inspect_reply(value, task, label + "_mcp", eligible, missing)
        value = self.save(task, stage="Preserving progress: " + label)
        self.inspect_reply(value, task, label + "_cli", eligible, missing)
        after = self.start(task)
        self.check(label + "_ordinary_saves_do_not_change_qualification",
                   before["workflow"]["current_completion"]
                   == after["workflow"]["current_completion"], after)

    def inspect_reply(self, value, task, label, eligible, missing):
        workflow = value.get("workflow", {})
        completion = workflow.get("current_completion", {})
        capsule = self.capsule(value)
        self.check(label + "_saved_task_is_still_open",
                   capsule.get("work_id") == task and "closed" not in capsule
                   and workflow.get("phase") == "work" and workflow.get("refused") is None,
                   value)
        self.check(label + "_current_completion_is_native",
                   completion.get("authority") == "native_workflow_adjudicator"
                   and completion.get("eligible") is eligible
                   and completion.get("status") == ("pass" if eligible else "blocked"), completion)
        self.check(label + "_finish_hint_matches_qualification",
                   ("finish" in workflow.get("can_advance_to", [])) is eligible, workflow)
        for obligation in missing:
            self.check(label + "_names_unmet_" + obligation,
                       completion.get("verification_results", {}).get(obligation) != "pass"
                       and any(item.startswith("required_verification:" + obligation + ":")
                               for item in completion.get("blocking", [])), completion)
        resumed, error, _ = self.mcp("memory_start", work_id=task)
        self.check(label + "_new_connection_agrees",
                   not error and resumed.get("mode") == "resume"
                   and resumed.get("work_id") == task
                   and resumed.get("workflow", {}).get("current_completion") == completion,
                   resumed)

    def refuse_finish(self, task, label, missing):
        value = self.finish(task)
        workflow = value.get("workflow", {})
        self.check(label + "_actual_finish_is_refused",
                   workflow.get("phase") == "work" and workflow.get("refused") == "phase_blocked"
                   and "closed" not in self.capsule(value), value)
        self.check(label + "_refusal_keeps_native_current_reason",
                   workflow.get("current_completion", {}).get("eligible") is False
                   and all(any(item.startswith("required_verification:" + obligation + ":")
                               for item in workflow.get("blocking", []))
                           for obligation in missing), workflow)

    def execute(self):
        installed = self.run([self.pack / "install", "--json", "--prefix", self.prefix],
                             cwd=self.pack, timeout=180)
        value = json.loads(installed.stdout)
        self.check("empty_install_ready", installed.returncode == 0 and value.get("result") == "pass", value)
        self.check("installed_exact_pack_binary", base.sha(self.prefix / "bin/cord-plg-native")
                   == base.sha(self.pack / "bin/cord-plg-native"))
        self.check("installed_exact_final_spec", base.sha(self.prefix / "bin/workflows/final-task-v0.json")
                   == base.sha(ROOT / "bin/workflows/final-task-v0.json"))
        self.git("init", "-q")
        self.git("config", "user.name", "Cord save projection acceptance")
        self.git("config", "user.email", "acceptance@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.work / "old.txt").write_text("keep\n")
        (self.work / "new.txt").write_text("done\n")
        (self.work / "basis.txt").write_text("original\n")
        self.config.write_text(json.dumps({"commands": {
            "review": {"run": self.command + " && : fixed-review", "scope": "full"},
            "final": {"run": self.command + " && : fixed-final", "scope": "full"}}}) + "\n")
        self.git("add", ".")
        self.git("commit", "-qm", "fixed save qualification contract")

        missing_review = self.new_task("final-task/v0")
        receipt = self.receipt(missing_review, id="final")
        self.check("final_without_review_is_real_pass", receipt.get("exit_code") == 0, receipt)
        self.inspect_progress(missing_review, "missing_review", False, ("review",))
        self.refuse_finish(missing_review, "missing_review", ("review",))
        self.scenario("missing_review_does_not_advertise_finish")

        task = self.new_task("final-task/v0")
        self.check("different_tasks_do_not_share_completion", task != missing_review)
        receipt = self.receipt(task, id="review")
        self.check("review_without_own_final_is_real_pass", receipt.get("exit_code") == 0, receipt)
        self.inspect_progress(task, "missing_final", False, ("final",))
        self.refuse_finish(task, "missing_final", ("final",))
        self.scenario("missing_current_task_final_does_not_advertise_finish")

        self.receipt(task, id="final")
        qualified = self.start(task)
        self.check("receipts_qualify_before_basis_change",
                   qualified["workflow"]["current_completion"]["eligible"] is True, qualified)
        (self.work / "basis.txt").write_text("changed after both verifications\n")
        self.inspect_progress(task, "stale_receipts", False, ("review", "final"))
        self.refuse_finish(task, "stale_receipts", ("review", "final"))
        self.scenario("source_change_removes_stale_finish_hint")

        self.receipt(task, id="review")
        self.receipt(task, id="final")
        self.inspect_progress(task, "all_satisfied", True)
        completed = self.finish(task)
        self.check("current_conditions_allow_actual_finish",
                   completed["workflow"].get("terminal") is True
                   and completed["workflow"].get("refused") is None
                   and completed["workflow"]["current_completion"]["eligible"] is True
                   and self.capsule(completed).get("closed", {}).get("carry_over") is False, completed)
        resumed, error, _ = self.mcp("memory_start", work_id=task)
        self.check("new_connection_recovers_closed_current_qualification",
                   not error and resumed.get("work_id") == task and resumed.get("mode") == "closed"
                   and resumed["workflow"]["current_completion"]
                   == completed["workflow"]["current_completion"], resumed)
        self.scenario("all_conditions_advertise_finish_without_premature_close")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    run = Acceptance(args)
    error = None
    sources = {name: base.sha(ROOT / name) for name in SOURCE_FILES}
    (run.box / "source-frozen.json").write_text(json.dumps(sources, indent=2) + "\n")
    try:
        run.execute()
        if sources != {name: base.sha(ROOT / name) for name in SOURCE_FILES}:
            raise ValueError("implementation bytes changed during acceptance")
    except (base.Failure, ValueError, OSError, KeyError, subprocess.TimeoutExpired) as exc:
        error = str(exc)
    report = dict(result="failed" if error else "pass", error=error, model_calls=0,
                  scope="save/start/finish agreement on four installed native states; not isolation or model benefit",
                  native_sha256=base.sha(run.pack / "bin/cord-plg-native"),
                  source_sha256=sources, checks=len(run.checks), scenarios=run.scenarios)
    (run.box / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    return 1 if error else 0


if __name__ == "__main__":
    sys.exit(main())
