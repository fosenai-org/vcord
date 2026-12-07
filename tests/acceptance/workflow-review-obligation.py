#!/usr/bin/env python3
"""Installed native acceptance of the opt-in, frozen review obligation.

Reuse the public CLI/MCP fixture and its complete call log. This tests native
completion decisions, not the trusted environment's control of review access.
One task has one immutable declared review contract; dynamic reissuance on the
same task and unchanged contract is deliberately outside this acceptance.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import time

spec = importlib.util.spec_from_file_location(
    "required_workflow", Path(__file__).with_name("workflow-required-verifications.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


class ReviewAcceptance(base.Acceptance):
    def __init__(self, args):
        super().__init__(args)
        self.scenarios = []
        self.config = self.work / ".cord/verify.json"
        self.marker = "review-obligation-a"
        self.delay = self.box / "trusted-review-delay"
        self.started = self.box / "trusted-review-started"

    def scenario(self, name):
        self.scenarios.append(dict(name=name, result="pass"))
        (self.box / "scenarios.json").write_text(json.dumps(self.scenarios, indent=2) + "\n")

    def blocked(self, value, name, reason=None):
        workflow = value.get("workflow", {})
        self.check(name, workflow.get("phase") == "work"
                   and workflow.get("refused") == "phase_blocked"
                   and any(item.startswith("required_verification:review:" + (reason or ""))
                           for item in workflow.get("blocking", []))
                   and "closed" not in self.capsule(value), value)

    def finish(self, wid):
        value, error, _ = self.mcp("memory_save", work_id=wid, phase="finish",
                                  stage_note="Requesting completion under the declared review contract")
        self.check("finish_request_saved_" + str(len(self.checks)), not error
                   and value.get("result") == "pass", value)
        return value

    def new_task(self, workflow="reviewed-task/v0"):
        wid = self.call(["start", "--new-task"])[1]["work_id"]
        self.save(wid, phase="work", workflow_spec=workflow)
        return wid

    def declare(self):
        # Distinct id and committed command identify the frozen obligation.
        # `review` checks the whole contract; `overall` is an earlier diagnostic.
        self.config.write_text(json.dumps({"commands": {
            "overall": self.command,
            "prior_review": self.command + " && : prior-review-obligation",
            "review": ("if test -f " + shlex.quote(str(self.delay))
                       + "; then printf '%s\\n' \"$$\" > " + shlex.quote(str(self.started))
                       + "; sleep 30; fi; "
                       + self.command + " && : " + self.marker),
        }}) + "\n")

    def cancelled_review(self, task):
        """Cancel only this spawned MCP owner after its real verifier starts."""
        self.started.unlink(missing_ok=True)
        self.delay.write_text("controlled owner cancellation outside the workspace\n")
        arguments = dict(workspace=str(self.work), work_id=task, id="review",
                         fresh=True, timeout_s=30)
        messages = [dict(jsonrpc="2.0", id=0, method="initialize",
                         params={"protocolVersion": "2025-06-18"}),
                    dict(jsonrpc="2.0", id=1, method="tools/call",
                         params=dict(name="verify", arguments=arguments))]
        payload = "".join(json.dumps(item) + "\n" for item in messages)
        argv = [str(self.cli), "mcp"]
        began = time.monotonic()
        row = dict(argv=argv, cwd=str(self.work), input=payload)
        process = subprocess.Popen(argv, cwd=self.work, env=self.env, text=True,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   start_new_session=True)
        verifier = None
        try:
            process.stdin.write(payload)
            process.stdin.flush()
            deadline = time.monotonic() + 10
            while not self.started.is_file() and process.poll() is None and time.monotonic() < deadline:
                time.sleep(.025)
            self.check("review_command_actually_running_before_owner_cancel", self.started.is_file()
                       and process.poll() is None)
            verifier = int(self.started.read_text().strip())
            self.check("cancel_fixture_identifies_only_its_owned_verifier_group",
                       verifier > 1 and verifier != process.pid and os.getpgid(verifier) == verifier)
            row["cancellation"] = dict(owner_pid=process.pid, verifier_group=verifier, signal="SIGTERM")
            process.send_signal(signal.SIGTERM)
            stdout, stderr = process.communicate(timeout=15)
            row.update(exit_code=process.returncode, stdout=stdout, stderr=stderr)
            replies = [json.loads(line) for line in stdout.splitlines() if line.strip()]
            reply = next((item for item in replies if item.get("id") == 1), {})
            value = reply.get("result", {}).get("structuredContent", {})
            self.check("cancelled_review_retains_distinct_native_result",
                       value.get("cancelled") is True and value.get("timed_out") is False
                       and value.get("signal") == signal.SIGTERM and value.get("exit_code") != 0
                       and value.get("recording", {}).get("status") == "recorded"
                       and value["recording"].get("work_id") == task, value)
            try:
                os.killpg(verifier, 0)
                remaining = True
            except ProcessLookupError:
                remaining = False
            self.check("native_cancel_reaped_the_owned_verifier_group", not remaining)
            verifier = None  # Already reaped; never signal a potentially recycled PID.
        finally:
            # Emergency fixture cleanup does not turn a failed control green.
            # These PIDs came only from this process and its start marker;
            # never scan, signal or kill unrelated host processes.
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate(timeout=5)
                row.update(exit_code=process.returncode, stdout=stdout, stderr=stderr,
                           emergency_owner_cleanup=True)
            if verifier is not None:
                try:
                    os.killpg(verifier, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            self.delay.unlink(missing_ok=True)
            row["elapsed_s"] = time.monotonic() - began
            with (self.box / "calls.jsonl").open("a") as stream:
                stream.write(json.dumps(row) + "\n")

    def execute(self):
        installed = self.run([self.pack / "install", "--json", "--prefix", self.prefix],
                             cwd=self.pack, timeout=180)
        value = json.loads(installed.stdout)
        self.check("empty_install_ready", installed.returncode == 0
                   and value.get("result") == "pass", value)
        native = self.prefix / "bin/cord-plg-native"
        bundled = self.prefix / "bin/workflows/reviewed-task-v0.json"
        self.check("installed_exact_pack_binary", native.is_file()
                   and base.sha(native) == base.sha(self.pack / "bin/cord-plg-native"))
        self.check("review_workflow_packaged_and_installed", bundled.is_file()
                   and base.sha(bundled) == base.sha(self.pack / "bin/workflows/reviewed-task-v0.json"))
        self.git("init", "-q")
        self.git("config", "user.name", "Cord acceptance")
        self.git("config", "user.email", "acceptance@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.work / "new.txt").write_text("done\n")
        (self.work / "old.txt").write_text("keep\n")
        self.declare()
        self.git("add", ".")
        self.git("commit", "-qm", "one frozen review obligation")
        task = self.new_task()

        diagnostic = self.receipt(task, id="overall")
        self.check("first_diagnostic_passes", diagnostic.get("exit_code") == 0)
        self.blocked(self.finish(task), "overall_pass_does_not_discharge_review")
        state = self.start(task)
        self.check("current_qualification_names_missing_review", state.get("mode") == "resume"
                   and state["workflow"]["verification_results"]["review"] == "current_receipt_missing")
        self.scenario("diagnostic_pass_cannot_complete_unperformed_review")

        claimed, error, _ = self.mcp("memory_save", work_id=task, phase="finish",
                                    fields={"unresolved": [], "evidenceRefs": [{"locator": "review-complete"}]})
        self.check("unsupported_review_claim_is_saved_as_claim", not error)
        self.blocked(claimed, "model_claim_and_empty_todo_cannot_discharge_review")
        fake_phase, error, _ = self.mcp("memory_save", work_id=task, phase="review",
                                       stage_note="Claiming review by phase label only")
        self.check("review_phase_label_is_not_evidence", not error
                   and fake_phase["workflow"].get("refused") == "unknown_phase"
                   and "closed" not in self.capsule(fake_phase))
        direct_rc, direct = self.call(["memory", "close"], wid=task)
        self.check("direct_close_cannot_omit_review", direct_rc != 0
                   and direct.get("saved") is True and "closed" not in self.capsule(direct))
        closed = self.save(task, closed=True)
        self.check("raw_closed_flag_cannot_omit_review", closed.get("close_refused") is True
                   and "closed" not in self.capsule(closed))
        self.scenario("claims_phase_labels_and_close_entrypoints_cannot_bypass")

        prior = self.receipt(task, id="prior_review")
        self.check("different_obligation_pass_is_real", prior.get("exit_code") == 0)
        self.blocked(self.finish(task), "same_task_same_basis_other_obligation_rejected")
        old = self.receipt(task, id="review")
        self.check("original_review_succeeds", old.get("exit_code") == 0)
        self.marker = "review-obligation-b"
        self.declare()
        self.check("uncommitted_review_contract_change_refused",
                   self.start(task)["workflow"]["verification_results"]["review"] == "declaration_unavailable")
        self.git("add", ".cord/verify.json")
        self.git("commit", "-qm", "fixture owner declares a different obligation")
        self.blocked(self.finish(task), "revised_committed_obligation_rejects_old_review")
        self.scenario("different_obligation_or_revised_contract_cannot_reuse_old_review")

        other = self.new_task()
        self.check("different_explicit_task", other != task)
        receipt = self.receipt(other, id="review")
        self.check("other_task_review_succeeds", receipt.get("exit_code") == 0)
        self.blocked(self.finish(task), "another_task_review_rejected", "task_mismatch")
        self.scenario("different_task_receipt_cannot_complete_selected_task")

        self.receipt(task, id="review")
        (self.work / "old.txt").write_text("regressed after review\n")
        self.blocked(self.finish(task), "source_change_invalidates_review", "current_receipt_missing")
        again = self.start(task)
        self.check("changed_basis_remains_blocked_after_reconnect", again.get("mode") == "resume"
                   and again["workflow"]["verification_results"]["review"] == "current_receipt_missing")
        self.scenario("source_change_invalidates_completion_and_survives_reconnect")

        failed = self.receipt(task, id="review")
        self.check("review_preserves_actual_failure", failed.get("exit_code") != 0)
        self.blocked(self.finish(task), "failed_review_cannot_finish", "verification_failed")
        resumed, error, _ = self.mcp("memory_start", work_id=task)
        self.check("new_connection_preserves_same_task_failure", not error
                   and resumed.get("work_id") == task and resumed.get("mode") == "resume"
                   and resumed["workflow"]["verification_results"]["review"] == "verification_failed")
        saved, error, _ = self.mcp("memory_save", work_id=task, stage_note="repairing preserved failure")
        self.check("failure_does_not_forbid_legal_progress_save", not error
                   and saved.get("workflow", {}).get("refused") is None)
        self.delay.write_text("controlled verifier timeout outside the workspace\n")
        timed, error, _ = self.mcp("verify", work_id=task, id="review", fresh=True, timeout_s=1)
        self.check("timed_out_review_retains_native_observation", not error
                   and timed.get("timed_out") is True
                   and timed.get("recording", {}).get("status") == "recorded")
        self.delay.unlink()
        self.blocked(self.finish(task), "timed_out_review_cannot_finish", "verification_failed")
        timeout_state, error, _ = self.mcp("memory_start", work_id=task)
        self.check("timeout_preserved_after_new_connection", not error
                   and timeout_state.get("mode") == "resume"
                   and timeout_state["workflow"]["verification_results"]["review"] == "verification_failed")
        self.cancelled_review(task)
        self.blocked(self.finish(task), "cancelled_review_cannot_finish", "verification_failed")
        cancelled_state, error, _ = self.mcp("memory_start", work_id=task)
        self.check("cancelled_obligation_survives_a_new_mcp_connection", not error
                   and cancelled_state.get("mode") == "resume"
                   and cancelled_state.get("work_id") == task
                   and cancelled_state["workflow"]["verification_results"]["review"] == "verification_failed")
        self.scenario("failed_timed_out_or_cancelled_review_preserves_obligation_and_allows_progress")

        (self.work / "old.txt").write_text("keep\n")
        valid = self.receipt(task, id="review")
        reused, error, _ = self.mcp("verify", work_id=task, id="review", timeout_s=10)
        self.check("same_obligation_same_basis_success_may_be_reused", not error
                   and reused.get("reused") is True
                   and reused["recording"]["execution_id"] == valid["recording"]["execution_id"])
        before = (self.work / "old.txt").read_bytes(), (self.work / "new.txt").read_bytes()
        finished = self.finish(task)
        self.check("current_full_review_allows_finish_without_extra_source_edit",
                   finished["workflow"].get("refused") is None
                   and finished["workflow"].get("phase") == "finish"
                   and self.capsule(finished).get("closed", {}).get("carry_over") is False
                   and before == ((self.work / "old.txt").read_bytes(), (self.work / "new.txt").read_bytes()))
        restored, error, _ = self.mcp("memory_start", work_id=task)
        self.check("completed_task_survives_new_connection", not error
                   and restored.get("mode") == "closed" and restored.get("work_id") == task)
        repeated = self.finish(task)
        self.check("repeated_finish_preserves_valid_completion", repeated["workflow"].get("refused") is None
                   and self.capsule(repeated).get("closed", {}).get("carry_over") is False)
        self.scenario("current_review_can_finish_and_same_obligation_reuse_does_not_execute_again")

        ordinary = self.new_task("verified-task/v0")
        self.receipt(ordinary, id="overall")
        ordinary_finish = self.finish(ordinary)
        self.check("ordinary_opt_out_needs_no_review", ordinary_finish["workflow"].get("refused") is None
                   and ordinary_finish["workflow"].get("phase") == "finish"
                   and "review" not in ordinary_finish["workflow"].get("verification_results", {}))
        self.check("tiers_remained_off", self.env["CORD_PLG_VERIFY_TIERS"] == "0")
        self.scenario("ordinary_tasks_keep_existing_completion_cost")
        return dict(native_sha256=base.sha(native), workflow_sha256=base.sha(bundled), model_calls=0,
                    scenarios=self.scenarios,
                    scope="native decision boundary; trusted review-access timing is separately tested",
                    limits=["Not dynamic review reissuance under one unchanged task contract",
                            "Not proof of semantic review quality or hostile-container isolation"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    suite = ReviewAcceptance(parser.parse_args())
    result, detail = "inconclusive", {}
    try:
        detail, result = suite.execute(), "pass"
    except base.Failure as error:
        detail, result = {"error": str(error)}, "failed"
    except Exception as error:
        detail = {"error": f"{type(error).__name__}: {error}"}
    report = dict(result=result, checks=len(suite.checks),
                  passed=sum(row["result"] == "pass" for row in suite.checks), **detail)
    (suite.box / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({**report, "evidence": str(suite.box)}), flush=True)
    return 0 if result == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
