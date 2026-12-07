#!/usr/bin/env python3
"""Six installed-native recovery controls; no models, Docker or global writes.

The managed-route pair lives in public-verification-managed.py because its
read-only mount boundary requires Linux. Follow returned calls on a new MCP
connection; a helpful sentence alone never satisfies a recovery control.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import sys


spec = importlib.util.spec_from_file_location(
    "required_workflow", Path(__file__).with_name("workflow-required-verifications.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


class RecoveryAcceptance(base.Acceptance):
    def __init__(self, args):
        super().__init__(args)
        self.scenarios = []

    def scenario(self, name):
        self.scenarios.append(dict(name=name, result="pass"))
        (self.box / "scenarios.json").write_text(json.dumps(self.scenarios, indent=2) + "\n")

    def mcp(self, name, *, bound=None, **arguments):
        previous = self.env.get("CORD_PLG_WORK_ID")
        if bound is not None:
            self.env["CORD_PLG_WORK_ID"] = bound
        try:
            # Each call launches a distinct native MCP process.
            return super().mcp(name, **arguments)
        finally:
            if previous is None:
                self.env.pop("CORD_PLG_WORK_ID", None)
            else:
                self.env["CORD_PLG_WORK_ID"] = previous

    def rows(self):
        path = self.prefix / "ledger/projections.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def executions(self):
        # Audit only this disposable fixture's original records, never mutate
        # the journal or infer success from our own completion messages.
        result = {}
        for path in (self.prefix / "sessions").glob("*/events.jsonl"):
            for line in path.read_text().splitlines():
                event = json.loads(line)
                native = event.get("cord_verification", {})
                if native.get("role") == "execution":
                    ident = native.get("execution_id")
                    self.check("unique_native_execution_" + str(len(self.checks)),
                               bool(ident) and ident not in result, event)
                    result[ident] = event
        return result

    def conserved(self, before_rows, before_executions, label, *, no_new_execution=False):
        rows, executions = self.rows(), self.executions()
        self.check(label + "_retains_all_previous_ledger_rows", rows[:len(before_rows)] == before_rows)
        self.check(label + "_retains_execution_facts_and_costs",
                   all(executions.get(key) == value for key, value in before_executions.items()))
        if no_new_execution:
            self.check(label + "_does_not_fabricate_verification", executions == before_executions)

    def next_call(self, value, wid, name, ident=None):
        recovery = value.get("recovery", {})
        call = recovery.get("next_call", {})
        arguments = call.get("arguments", {})
        self.check("actionable_recovery_" + str(len(self.checks)),
                   call.get("name") == name and arguments.get("workspace") == str(self.work)
                   and arguments.get("work_id") == wid
                   and (ident is None or arguments.get("id") == ident), recovery)
        self.check("recovery_does_not_replace_task_or_skip_obligations_" + str(len(self.checks)),
                   not any(key in arguments for key in ("new_task", "phase", "fields", "carry_over"))
                   and (name != "memory_start" or not arguments.get("fresh")),
                   arguments)
        return call

    def follow(self, call, *, bound=None):
        arguments = dict(call["arguments"])
        # workspace is supplied by the shared MCP fixture and checked above.
        arguments.pop("workspace")
        return self.mcp(call["name"], bound=bound, **arguments)

    def selected_digest(self, wid):
        value, error, _ = self.mcp("memory_start", work_id=wid)
        self.check("fresh_task_read_" + str(len(self.checks)), not error, value)
        return value.get("continuation", value).get("capsule_sha256")

    def history_contains(self, wid, kind, needles, label):
        value, error, result = self.mcp("memory_start", work_id=wid,
                                       history=dict(kind=kind, last=100))
        text = json.dumps(result)
        self.check(label, not error and all(needle in text for needle in needles), value)

    def prepare(self):
        installed = self.run([self.pack / "install", "--json", "--prefix", self.prefix],
                             cwd=self.pack, timeout=180)
        value = json.loads(installed.stdout)
        self.check("empty_install_ready", installed.returncode == 0 and value.get("result") == "pass", value)
        native = self.prefix / "bin/cord-plg-native"
        self.check("installed_exact_pack_binary", base.sha(native) == base.sha(self.pack / "bin/cord-plg-native"))
        self.git("init", "-q")
        self.git("config", "user.name", "Cord acceptance")
        self.git("config", "user.email", "acceptance@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.work / "old.txt").write_text("keep\n")
        (self.work / "new.txt").write_text("done\n")
        (self.work / ".cord/verify.json").write_text(json.dumps({"commands": {
            "overall": self.command,
            "review": self.command + " && : frozen-recovery-review",
        }}) + "\n")
        self.git("add", ".")
        self.git("commit", "-qm", "frozen recovery contract")
        tasks = []
        for label in ("bound task", "other task"):
            rc, allocated = self.call(["start", "--new-task"])
            self.check("allocate_" + label, rc == 0 and bool(allocated.get("work_id")), allocated)
            wid = allocated["work_id"]
            self.save(wid, objective=label, phase="work", workflow_spec="reviewed-task/v0")
            tasks.append(wid)
        self.check("two_independent_task_identities", tasks[0] != tasks[1])
        return tasks

    def execute(self):
        task, other = self.prepare()
        diagnostic = self.receipt(task, id="overall")
        self.check("prior_real_execution_and_cost_exist", diagnostic.get("exit_code") == 0
                   and isinstance(diagnostic.get("duration_ms"), int))
        seed_rows, seed_executions = self.rows(), self.executions()
        self.check("one_real_execution_seed", len(seed_executions) == 1)
        before = {wid: self.selected_digest(wid) for wid in (task, other)}
        self.check("both_task_snapshots_observed", all(before.values()))

        marker = self.box / "wrong-task-command-ran"
        rejected, error, _ = self.mcp("verify", bound=task, work_id=other,
                                      command="touch " + shlex.quote(str(marker)), timeout_s=5)
        self.check("identity_conflict_refuses_before_execution", error and not marker.exists()
                   and rejected.get("recording", {}).get("status") == "recorded", rejected)
        rows = self.rows()[len(seed_rows):]
        conflicts = [row for row in rows if row.get("kind") == "refusal"
                     and row.get("reason") == "work_id_binding_conflict"]
        self.check("identity_refusal_recorded_once_under_bound_task", len(conflicts) == 1
                   and conflicts[0].get("work_id") == task
                   and conflicts[0].get("command_executed") is False
                   and isinstance(conflicts[0].get("duration_ms"), int), conflicts)
        action = self.next_call(rejected, task, "memory_start")
        self.conserved(seed_rows, seed_executions, "identity_refusal", no_new_execution=True)
        wrong_save, error, _ = self.mcp("memory_save", bound=task, work_id=other,
                                       stage_note="must never enter the other task")
        self.check("identity_conflict_cannot_save_either_task", error
                   and all(self.selected_digest(wid) == before[wid] for wid in (task, other)), wrong_save)
        # Deliberately make only this fixture's refusal sink unavailable. The
        # refusal must remain a refusal without falsely claiming persistence.
        ledger = self.prefix / "ledger/projections.jsonl"
        preserved = self.box / "ledger-before-recording-fault.jsonl"
        sentinel = self.box / "refusal-sink-sentinel"
        sentinel.write_text("must remain untouched\n")
        ledger.rename(preserved)
        ledger.symlink_to(sentinel)
        try:
            unavailable, error, _ = self.mcp("verify", bound=task, work_id=other,
                                             command="touch " + shlex.quote(str(marker)), timeout_s=5)
            self.check("unavailable_refusal_sink_is_explicit_without_executing", error
                       and unavailable.get("recording", {}).get("status") == "failed"
                       and not marker.exists() and sentinel.read_text() == "must remain untouched\n", unavailable)
        finally:
            ledger.unlink()
            preserved.rename(ledger)
        self.scenario("identity_wrong_request_refused_without_wrong_task_effect")

        recovered, error, _ = self.follow(action, bound=task)
        self.check("identity_recovery_reads_bound_task_on_new_connection", not error
                   and recovered.get("work_id") == task
                   and recovered.get("mode") == "resume", recovered)
        self.history_contains(task, "refusal", ["work_id_binding_conflict"],
                              "identity_refusal_is_publicly_queryable_after_reconnect")
        other_history, error, body = self.mcp("memory_start", work_id=other,
                                             history=dict(kind="refusal", last=100))
        self.check("other_task_does_not_inherit_bound_refusals", not error
                   and "work_id_binding_conflict" not in json.dumps(body), other_history)
        self.scenario("identity_legal_recovery_uses_existing_bound_task")

        rows_before, executions_before = self.rows(), self.executions()
        missing, error, _ = self.mcp("memory_save", work_id=task, phase="finish",
                                     stage_note="request finish without current review")
        wf = missing.get("workflow", {})
        self.check("missing_review_saves_attempt_but_refuses_finish", not error
                   and wf.get("phase") == "work" and wf.get("refused") == "phase_blocked"
                   and any(reason.startswith("required_verification:review:") for reason in wf.get("blocking", []))
                   and "closed" not in self.capsule(missing), missing)
        phase_rows = self.rows()[len(rows_before):]
        self.check("missing_review_refusal_retained_with_saved_attempt", any(
            row.get("work_id") == task and row.get("workflow", {}).get("refused") == "phase_blocked"
            for row in phase_rows), phase_rows)
        action = self.next_call(missing, task, "verify", "review")
        self.conserved(rows_before, executions_before, "missing_review", no_new_execution=True)
        self.scenario("missing_review_rejects_completion_despite_overall_pass")

        reviewed, error, _ = self.follow(action)
        self.check("legal_review_actually_executes_current_contract", not error
                   and reviewed.get("id") == "review" and reviewed.get("exit_code") == 0
                   and reviewed.get("recording", {}).get("status") == "recorded"
                   and reviewed["recording"].get("work_id") == task and bool(reviewed.get("basis")), reviewed)
        finished, error, _ = self.mcp("memory_save", work_id=task, phase="finish",
                                      stage_note="finish after current review")
        self.check("legal_recovery_allows_native_finish", not error
                   and finished.get("workflow", {}).get("phase") == "finish"
                   and finished["workflow"].get("refused") is None
                   and self.capsule(finished).get("closed", {}).get("carry_over") is False, finished)
        state, error, _ = self.mcp("memory_start", work_id=task)
        self.check("new_connection_confirms_current_completion", not error and state.get("mode") == "closed"
                   and state.get("work_id") == task
                   and state["workflow"]["verification_results"]["review"] == "pass", state)
        self.scenario("current_review_recovers_to_durable_completion")

        closed_digest = self.selected_digest(task)
        rows_before, executions_before = self.rows(), self.executions()
        closed, error, _ = self.mcp("memory_save", work_id=task,
                                    stage_note="must not overwrite a closed task",
                                    unresolved_add=["must not create new responsibility implicitly"])
        self.check("closed_task_ordinary_save_refused", error
                   and closed.get("reason_class", closed.get("reason")) == "work_closed", closed)
        closed_rows = [row for row in self.rows()[len(rows_before):] if row.get("kind") == "refusal"]
        self.check("closed_refusal_is_retained_once", len(closed_rows) == 1
                   and closed_rows[0].get("reason") == "work_closed"
                   and closed_rows[0].get("work_id") == task, closed_rows)
        self.check("closed_refusal_did_not_reopen_or_replace_task", self.selected_digest(task) == closed_digest
                   and self.selected_digest(other) == before[other])
        action = self.next_call(closed, task, "memory_start")
        self.conserved(rows_before, executions_before, "closed_save", no_new_execution=True)
        self.scenario("closed_save_refused_without_reopen_or_new_task")

        recovered, error, _ = self.follow(action)
        self.check("closed_task_recovery_only_reads_existing_result", not error
                   and recovered.get("mode") == "closed" and recovered.get("work_id") == task
                   and self.selected_digest(task) == closed_digest, recovered)
        self.history_contains(task, "refusal", ["work_id_binding_conflict", "work_closed"],
                              "all_outright_refusals_survive_legal_recovery")
        self.conserved(seed_rows, seed_executions, "final_recovery")
        self.check("only_seed_and_requested_review_executed", len(self.executions()) == 2)
        self.check("tiers_stay_disabled", self.env["CORD_PLG_VERIFY_TIERS"] == "0")
        self.scenario("closed_recovery_reads_durable_result_and_original_costs")
        return dict(native_sha256=base.sha(self.prefix / "bin/cord-plg-native"),
                    scenarios=self.scenarios, model_calls=0,
                    scope="six local controls; managed route pair requires separate Linux suite")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    suite = RecoveryAcceptance(parser.parse_args())
    result, detail = "inconclusive", {}
    try:
        detail = suite.execute()
        result = "pass"
    except base.Failure as error:
        result, detail = "failed", dict(error=str(error))
    except Exception as error:
        detail = dict(error=f"{type(error).__name__}: {error}")
    report = dict(result=result, checks=len(suite.checks),
                  passed=sum(row["result"] == "pass" for row in suite.checks),
                  scenarios=suite.scenarios, **{k: v for k, v in detail.items() if k != "scenarios"})
    (suite.box / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({**report, "evidence": str(suite.box)}), flush=True)
    return 0 if result == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
