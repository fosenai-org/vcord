#!/usr/bin/env python3
"""Six installed report/start/save eligibility states, with history preserved.

Uses a disposable installed prefix and the ordinary public verification path.
No builds, models, network or changes to the user's installation.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import sys


spec = importlib.util.spec_from_file_location(
    "required_workflow", Path(__file__).with_name("workflow-required-verifications.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


class Acceptance(base.Acceptance):
    def report(self, wid):
        rc, report = self.call(["memory", "report"], wid=wid)
        self.check("report_available_" + str(len(self.checks)), rc == 0, report)
        return report

    def concordance(self, wid, label, eligible, reason=None):
        report = self.report(wid)
        current = report["result_part"]["current_completion"]
        start = self.start(wid)
        self.check(label + "_same_native_judgment", current.get("eligible") is eligible
                   and current == start["workflow"]["current_completion"], current)
        self.check(label + "_phase_projection_uses_same_inputs",
                   start["workflow"]["blocking"] == current["blocking"]
                   and (start["workflow"]["phase"] != "finish"
                        or start["workflow"]["terminal"] is eligible), start["workflow"])
        if reason is not None:
            self.check(label + "_reason", any(reason in r for r in current["blocking"]), current)
        saved, error, _ = self.mcp("memory_save", work_id=wid, stage_note=label, phase="finish")
        decision = saved.get("workflow", {})
        self.check(label + "_save_agrees", not error and bool(decision.get("terminal")
                   and not decision.get("refused")) is eligible, saved)
        return report

    def execute(self):
        installed = self.run([self.pack / "install", "--json", "--prefix", self.prefix],
                             cwd=self.pack, timeout=180)
        self.check("empty_install_ready", installed.returncode == 0
                   and json.loads(installed.stdout).get("result") == "pass")
        native = self.prefix / "bin/cord-plg-native"
        self.check("installed_exact_pack_binary", base.sha(native)
                   == base.sha(self.pack / "bin/cord-plg-native"))
        self.git("init", "-q")
        self.git("config", "user.name", "Cord acceptance")
        self.git("config", "user.email", "acceptance@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.work / "new.txt").write_text("done\n")
        (self.work / "old.txt").write_text("keep\n")
        # External test switch creates fail/pass on exactly the same basis.
        # It is fixture-owned, never supplied as fabricated verification evidence.
        declaration = {"commands": {
            "overall": {"run": self.command + ' && test ! -e "$HOME/fail-overall"', "scope": "full"},
            "other": {"run": 'test ! -e "$HOME/fail-other"', "scope": "full"}}}
        config = self.work / ".cord/verify.json"
        config.write_text(json.dumps(declaration) + "\n")
        self.git("add", ".")
        self.git("commit", "-qm", "frozen eligibility fixture")

        def task(workflow="verified-task/v0"):
            wid = self.call(["start", "--new-task"])[1]["work_id"]
            self.save(wid, phase="work", workflow_spec=workflow)
            return wid

        a = task()
        fail = self.home / "fail-overall"
        fail.touch()
        self.check("first_failure_is_real", self.receipt(a, id="overall")["exit_code"] != 0)
        fail.unlink()
        self.check("later_pass_is_real", self.receipt(a, id="overall")["exit_code"] == 0)
        history = self.concordance(a, "failed_then_current_pass", True)
        result = history["result_part"]
        self.check("history_retains_failure_despite_current_eligibility",
                   result["final_failed"] == 1 and result["final_verifications"] == 2
                   and result["verified_after_last_change"] is False
                   and history["cost"]["verification_runs"] == 2, history)
        text = self.run([self.cli, "--lang", "en", "--work-id", a, "memory", "report"]).stdout
        self.check("text_prioritizes_current_and_labels_history",
                   text.index("current completion eligibility: pass") < text.index("historical checks")
                   and "not current completion eligibility" in text)

        self.save(a, phase="work")
        fail.touch()
        self.check("new_failure_is_real", self.receipt(a, id="overall")["exit_code"] != 0)
        self.concordance(a, "pass_then_current_failure", False, "verification_failed")
        fail.unlink()
        self.receipt(a, id="overall")
        (self.work / "old.txt").write_text("changed after pass\n")
        self.concordance(a, "pass_then_source_change", False, "current_receipt_missing")
        (self.work / "old.txt").write_text("keep\n")

        b = task()
        self.concordance(b, "no_evidence_for_selected_task", False)
        original = config.read_text()
        config.write_text(original + " ")
        self.concordance(b, "unavailable_declaration", False, "declaration_unavailable")
        config.write_text(original)
        self.receipt(b, id="overall")
        self.save(b, unresolved=["review remaining responsibility"])
        self.concordance(b, "open_obligation_despite_pass", False, "unresolved_not_empty")

        # Fixture workflow asks for two declarations. It uses the same native
        # adjudicator and installed source resolution, not a test-side reducer.
        workflow = json.loads((self.prefix / "bin/workflows/verified-task-v0.json").read_text())
        workflow["id"] = "eligibility/v0"
        workflow["phases"][-1]["enter"]["required_verifications"] = ["overall", "other"]
        (self.prefix / "bin/workflows/eligibility-v0.json").write_text(json.dumps(workflow) + "\n")
        c = task("eligibility/v0")
        self.receipt(c, id="overall")
        self.concordance(c, "only_one_required_check_passed", False, "required_verification:other:")
        self.receipt(c, id="other")
        self.concordance(c, "all_required_checks_passed", True)

        # Generic workflow inputs must describe the prospective no-change save,
        # not replay conditions against the previous save's grandparent/files.
        custom = json.loads(json.dumps(workflow))
        custom["id"] = "eligibility-touched/v0"
        custom["phases"][0]["exit"] = {"touched_min": 2}
        custom["phases"][-1]["enter"] = {}
        (self.prefix / "bin/workflows/eligibility-touched-v0.json").write_text(json.dumps(custom) + "\n")
        (self.work / "old.txt").write_text("two touches before save\n")
        (self.work / "new.txt").write_text("two touches before save\n")
        touched = task(custom["id"])
        self.git("add", "old.txt", "new.txt")
        self.git("commit", "-qm", "advance parent head without another checkpoint")
        # Save the two touched paths, then leave only one current dirty path.
        self.save(touched)
        (self.work / "old.txt").write_text("one current touch\n")
        self.concordance(touched, "current_touched_set_not_previous_snapshot", False, "no_files_touched")

        custom["id"] = "eligibility-baseline/v0"
        custom["phases"][0]["exit"] = {"closed_with_evidence": True}
        (self.prefix / "bin/workflows/eligibility-baseline-v0.json").write_text(json.dumps(custom) + "\n")
        baseline = task(custom["id"])
        self.save(baseline, unresolved=["historical responsibility"])
        self.save(baseline, unresolved=[])
        self.concordance(baseline, "unchanged_fields_use_current_parent_not_grandparent", True)

        (self.work / "old.txt").write_text("keep\n")
        (self.work / "new.txt").write_text("done\n")
        handoff = task()
        self.receipt(handoff, id="overall")
        self.save(handoff, phase="finish", carry_over=True, unresolved=["explicitly handed over"])
        carried = self.start(handoff)["workflow"]
        self.check("terminal_handoff_is_not_ordinary_completion", carried["terminal"] is True
                   and carried["carry_over"] is True and carried["current_completion"]["eligible"] is False)
        shown = self.run(["/usr/bin/env", "CORD_PLG_WORK_ID=" + handoff,
                          self.cli, "--lang", "en", "workflow", "show"])
        self.check("workflow_text_distinguishes_handoff_from_finished", shown.returncode == 0
                   and "handoff recorded; no claim of objective success" in shown.stdout
                   and " · finished" not in shown.stdout)

        d = self.call(["start", "--new-task"])[1]["work_id"]
        self.save(d)
        ordinary = self.report(d)["result_part"]["current_completion"]
        self.check("no_workflow_is_not_applicable_not_pass", ordinary["status"] == "not_applicable"
                   and ordinary["eligible"] is None)
        self.check("tiers_remained_closed", self.env["CORD_PLG_VERIFY_TIERS"] == "0")
        return dict(native_sha256=base.sha(native), model_calls=0,
                    scope="installed native eligibility projections; history and costs retained")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    suite = Acceptance(parser.parse_args())
    result, detail = "inconclusive", {}
    try:
        detail = suite.execute()
        result = "pass"
    except base.Failure as error:
        result, detail = "failed", {"error": str(error)}
    except Exception as error:
        detail = {"error": f"{type(error).__name__}: {error}"}
    report = dict(result=result, checks=len(suite.checks),
                  passed=sum(c["result"] == "pass" for c in suite.checks), **detail)
    (suite.box / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({**report, "evidence": str(suite.box)}), flush=True)
    return 0 if result == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
