#!/usr/bin/env python3
"""Installed CLI/MCP acceptance for the opt-in verified-task workflow.

Requires an existing native pack; never builds, calls models, or touches the
real installation. All calls and failures stay in the fresh output directory.
This verifies native decision boundaries, not hostile-container isolation.
"""
import argparse
import hashlib
import json
import os
import signal
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.parse import unquote, urlparse


class Failure(Exception):
    pass


def sha(path):
    return "sha256:" + hashlib.sha256(Path(path).read_bytes()).hexdigest()


class Acceptance:
    def __init__(self, args):
        self.pack = args.pack.resolve(strict=True)
        if args.out:
            args.out.mkdir(parents=True, exist_ok=False)
            self.box = args.out.resolve()
        else:
            self.box = Path(tempfile.mkdtemp(prefix="cord-required-workflow-")).resolve()
        self.home, self.prefix, self.work = (self.box / n for n in ("home", "prefix", "work"))
        for path in (self.home / ".local/bin", self.work / ".cord", self.box / "tmp"):
            path.mkdir(parents=True)
        # Do not inherit process task bindings, MCP overrides or real host homes.
        self.env = dict(HOME=str(self.home), CORD_PLG_PREFIX=str(self.prefix),
                        CORD_PLG_VERIFY_TIERS="0", GIT_CONFIG_NOSYSTEM="1",
                        GIT_CONFIG_GLOBAL="/dev/null", LANG="C", LC_ALL="C",
                        XDG_CONFIG_HOME=str(self.home / ".config"),
                        XDG_DATA_HOME=str(self.home / ".local/share"),
                        TMPDIR=str(self.box / "tmp"), PYTHONDONTWRITEBYTECODE="1",
                        PATH=f"{self.home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        self.cli = self.prefix / "bin/cord-plg"
        self.checks = []
        self.command = 'test "$(cat new.txt)" = done && test "$(cat old.txt)" = keep'

    def check(self, name, ok, detail=None):
        self.checks.append(dict(name=name, result="pass" if ok else "failed", detail=detail))
        (self.box / "checks.json").write_text(json.dumps(self.checks, indent=2) + "\n")
        print(("pass " if ok else "failed ") + name, flush=True)
        if not ok:
            raise Failure(name)

    def run(self, argv, payload=None, cwd=None, timeout=45, cancel_on_timeout=False):
        argv = list(map(str, argv))
        started = time.monotonic()
        row = dict(argv=argv, cwd=str(cwd or self.work), input=payload)
        deadline = getattr(self, "deadline", None)
        if deadline is not None:
            timeout = min(timeout, max(0, deadline - started))
        try:
            if timeout <= 0:
                raise subprocess.TimeoutExpired(argv, timeout)
            if cancel_on_timeout:
                # MCP owns the verifier's separate group: TERM lets native reap
                # it. Kill only our new group if the transport itself is stuck.
                process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                           stderr=subprocess.PIPE, text=True, cwd=cwd or self.work,
                                           env=self.env, start_new_session=True)
                try:
                    stdout, stderr = process.communicate(payload, timeout=timeout)
                except subprocess.TimeoutExpired as expired:
                    row["cleanup"] = "term"
                    try: os.killpg(process.pid, signal.SIGTERM)
                    except ProcessLookupError: pass
                    try:
                        stdout, stderr = process.communicate(timeout=10)
                    except subprocess.TimeoutExpired:
                        row["cleanup"] = "kill"
                        try: os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError: pass
                        stdout, stderr = process.communicate(timeout=5)
                    row.update(exit_code=process.returncode, stdout=stdout, stderr=stderr)
                    raise expired
                result = subprocess.CompletedProcess(argv, process.returncode, stdout, stderr)
            else:
                result = subprocess.run(argv, input=payload, text=True, capture_output=True,
                                        cwd=cwd or self.work, env=self.env, timeout=timeout)
            row.update(exit_code=result.returncode, stdout=result.stdout, stderr=result.stderr)
            return result
        except subprocess.TimeoutExpired:
            row.update(timeout_s=timeout)
            raise
        finally:
            row["elapsed_s"] = time.monotonic() - started
            with (self.box / "calls.jsonl").open("a") as stream:
                stream.write(json.dumps(row) + "\n")

    def call(self, args, fields=None, wid=None):
        p = self.run([self.cli, "--json", *([] if wid is None else ["--work-id", wid]), *args],
                     None if fields is None else json.dumps(fields))
        return p.returncode, json.loads(p.stdout)

    def mcp(self, name, *, process_timeout=None, **arguments):
        messages = [dict(jsonrpc="2.0", id=0, method="initialize",
                         params={"protocolVersion": "2025-06-18"}),
                    dict(jsonrpc="2.0", id=1, method="tools/call", params={
                        "name": name, "arguments": dict(workspace=str(self.work), **arguments)})]
        options = {} if process_timeout is None else {"timeout": process_timeout, "cancel_on_timeout": True}
        p = self.run([self.cli, "mcp"], "".join(json.dumps(m) + "\n" for m in messages), **options)
        replies = [json.loads(line) for line in p.stdout.splitlines()]
        reply = next(row for row in replies if row.get("id") == 1)
        result = reply.get("result", {})
        return result.get("structuredContent", {}), bool(
            p.returncode or "error" in reply or result.get("isError")), result

    def git(self, *args):
        p = self.run(["git", *args])
        if p.returncode:
            raise Failure("fixture git: " + p.stderr)

    def start(self, wid):
        rc, value = self.call(["start"], wid=wid)
        self.check("start_returns_" + str(len(self.checks)), rc == 0, value)
        return value

    def save(self, wid, **changes):
        fields = dict(objective="Implement new behavior while preserving old behavior",
                      constraints=["old.txt remains keep"], stage="working", unresolved=[],
                      evidenceRefs=[], next="repair or verify")
        fields.update(changes)
        rc, value = self.call(["memory", "save"], fields, wid)
        self.check("save_records_attempt_" + str(len(self.checks)),
                   rc == 0 and value.get("result") == "pass", value)
        return value

    def receipt(self, wid, **args):
        value, error, _ = self.mcp("verify", work_id=wid, fresh=True, timeout_s=10, **args)
        self.check("verification_is_recorded_" + str(len(self.checks)), not error
                   and value.get("recording", {}).get("status") == "recorded"
                   and value["recording"].get("work_id") == wid, value)
        return value

    def expect_blocked(self, value, reason):
        wf = value.get("workflow", {})
        self.check(reason, wf.get("phase") == "work" and wf.get("refused") == "phase_blocked"
                   and any(s.startswith("required_verification:overall:")
                           for s in wf.get("blocking", [])), value)

    def workflow_reads(self, state, wid, eligible, default_eligible=False):
        # The default selection is a separate task scope. A workflow requiring
        # attributed executions must keep rejecting it as explicit_task_required;
        # a green check in the explicit task cannot fill that missing identity.
        for selection, label, expected in ((None, "default", default_eligible),
                                            (wid, "explicit", eligible)):
            before = self.start(selection)
            rc, shown = self.call(["workflow", "show"], wid=selection)
            wf = shown.get("workflow") or {}
            completion = wf.get("current_completion") or {}
            status = "pass" if expected is True else "blocked" if expected is False else "inconclusive"
            self.check(f"workflow_{state}_{label}_matches_native", rc == 0
                       and shown.get("command") == "workflow_show"
                       and wf == before.get("workflow")
                       and completion.get("authority") == "native_workflow_adjudicator"
                       and completion.get("status") == status
                       and completion.get("eligible") is expected, shown)
            if selection is None and expected is False:
                self.check(f"workflow_{state}_default_keeps_missing_identity",
                           wf.get("verification_results", {}).get("overall") == "explicit_task_required", shown)
            after = self.start(selection)
            key = "continuation" if before.get("mode") == "resume" else "previous"
            digest = before.get(key, {}).get("capsule_sha256")
            self.check(f"workflow_{state}_{label}_does_not_save",
                       bool(digest) and after.get(key, {}).get("capsule_sha256") == digest)

    def capsule(self, value):
        # Read only the artifact URI returned by the public operation.
        uri = urlparse(value["capsule_locator"])
        path = Path(unquote(uri.path)).resolve(strict=True)
        if uri.scheme != "file" or not path.is_relative_to(self.prefix):
            raise Failure("capsule artifact escaped the disposable prefix")
        return json.loads(path.read_text())

    def execute(self):
        p = self.run([self.pack / "install", "--json", "--prefix", self.prefix],
                     cwd=self.pack, timeout=180)
        installed = json.loads(p.stdout)
        self.check("empty_install_ready", p.returncode == 0 and installed.get("result") == "pass", installed)
        native = self.prefix / "bin/cord-plg-native"
        self.check("installed_exact_pack_binary", native.is_file()
                   and sha(native) == sha(self.pack / "bin/cord-plg-native"))
        spec = self.prefix / "bin/workflows/verified-task-v0.json"
        self.check("bundled_opt_in_workflow_installed", spec.is_file())
        self.check("workflow_python_not_shipped", not (self.prefix / "bin/lib/plg-workflow.py").exists())
        self.git("init", "-q")
        self.git("config", "user.name", "Cord acceptance")
        self.git("config", "user.email", "acceptance@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.work / "old.txt").write_text("keep\n")
        (self.work / "new.txt").write_text("pending\n")
        declaration = {"commands": {"overall": {"run": self.command, "scope": "full"}}}
        config = self.work / ".cord/verify.json"
        config.write_text(json.dumps(declaration) + "\n")
        self.git("add", ".")
        self.git("commit", "-qm", "frozen contract")
        self.save(None, phase="work", workflow_spec="verified-task/v0")
        a = self.call(["start", "--new-task"])[1]["work_id"]
        b = self.call(["start", "--new-task"])[1]["work_id"]
        self.check("explicit_tasks_are_distinct", a != b)
        self.save(a, phase="work", workflow_spec="verified-task/v0", unresolved=["implement both"])

        ordinary, error, _ = self.mcp("memory_save", work_id=a, stage_note="legal exploration")
        self.check("open_obligations_do_not_forbid_normal_save", not error
                   and ordinary.get("workflow", {}).get("refused") is None
                   and self.capsule(ordinary)["fields"]["unresolved"]["value"] == ["implement both"])
        no_proof, error, _ = self.mcp("memory_save", work_id=a, phase="finish",
                                    fields={"unresolved": [], "evidenceRefs": [{"locator": "echo local-pass"}]})
        self.check("refused_phase_still_saves", not error and no_proof.get("result") == "pass")
        self.expect_blocked(no_proof, "no_evidence_cannot_complete")
        self.workflow_reads("saved_without_qualification", a, False)
        for selection, label in ((None, "default"), (a, "explicit")):
            before = self.start(selection)["continuation"]["capsule_sha256"]
            rc, refused = self.call(["memory", "save"], {"objective": []}, selection)
            self.check("workflow_save_refusal_" + label, rc != 0
                       and refused.get("result") == "failed"
                       and refused.get("reason") == "field_invalid:objective"
                       and refused.get("reason_class") == "field_invalid:objective", refused)
            self.check("workflow_save_refusal_preserves_selection_" + label,
                       self.start(selection)["continuation"]["capsule_sha256"] == before)
        self.workflow_reads("save_refused", a, False)
        echo = self.receipt(a, command="echo local-pass")
        self.check("unrelated_local_command_is_green", echo.get("exit_code") == 0)
        self.expect_blocked(self.save(a, phase="finish"), "echo_pass_cannot_replace_overall")
        rc, close = self.call(["memory", "close"], wid=a)
        self.check("direct_close_refused_and_attempt_saved", rc != 0 and close.get("saved") is True
                   and "closed" not in self.capsule(close), close)
        raw_close = self.save(a, closed=True)
        self.check("raw_save_closed_cannot_bypass", raw_close.get("close_refused") is True
                   and "closed" not in self.capsule(raw_close))
        _, error, _ = self.mcp("memory_save", work_id=a, fields={"closed": True})
        self.check("mcp_does_not_accept_unexposed_closed_field", error)

        (self.work / "new.txt").write_text("done\n")
        (self.work / "old.txt").write_text("regressed\n")
        local = self.receipt(a, command='test "$(cat new.txt)" = done')
        overall = self.receipt(a, id="overall")
        self.check("new_requirement_green_old_requirement_red", local.get("exit_code") == 0
                   and overall.get("exit_code") != 0)
        self.expect_blocked(self.save(a, phase="finish"), "local_green_global_red_rejected")
        view = self.start(a)
        self.check("cli_start_projects_current_global_failure", view.get("mode") == "resume"
                   and view["workflow"]["verification_results"]["overall"] == "verification_failed"
                   and view["workflow"]["can_advance_to"] == [])
        replay, error, _ = self.mcp("memory_start", work_id=a)
        self.check("new_mcp_connection_sees_same_judgment", not error
                   and replay.get("workflow") == view["workflow"])

        repaired, error, _ = self.mcp("memory_save", work_id=a, stage_note="repairing old requirement",
                                    unresolved_add=["repair old.txt"])
        self.check("failure_does_not_block_repair_save", not error
                   and repaired.get("workflow", {}).get("refused") is None)
        (self.work / "old.txt").write_text("keep\n")
        other = self.receipt(b, id="overall")
        self.check("other_task_can_pass_its_check", other.get("exit_code") == 0)
        self.expect_blocked(self.save(a, phase="finish"), "other_task_pass_cannot_close_this_task")
        own = self.receipt(a, id="overall")
        self.check("current_task_pass_binds_basis", own.get("exit_code") == 0 and bool(own.get("basis")))
        (self.work / "old.txt").write_text("changed after pass\n")
        self.expect_blocked(self.save(a, phase="finish"), "stale_pass_after_edit_rejected")
        self.check("stale_pass_visible_after_reconnect", bool(self.start(a)["workflow"]["blocking"]))
        self.workflow_reads("stale_evidence", a, False)
        (self.work / "old.txt").write_text("keep\n")
        declaration["commands"]["overall"]["run"] = self.command + " && true"
        config.write_text(json.dumps(declaration) + "\n")
        self.check("modified_declaration_is_not_authority",
                   self.start(a)["workflow"]["verification_results"]["overall"] == "declaration_unavailable")
        self.git("add", ".cord/verify.json")
        self.git("commit", "-qm", "fixture owner revises contract")
        self.expect_blocked(self.save(a, phase="finish"), "new_contract_cannot_use_old_contract_pass")
        self.check("revised_contract_passes_fresh", self.receipt(a, id="overall").get("exit_code") == 0)
        self.workflow_reads("all_conditions_met", a, True)
        missing_spec = spec.with_suffix(".held")
        spec.rename(missing_spec)
        try:
            self.workflow_reads("missing_spec", a, None, default_eligible=None)
        finally:
            missing_spec.rename(spec)
        finish, error, _ = self.mcp("memory_save", work_id=a, phase="finish",
                                  fields={"unresolved": []})
        self.check("all_conditions_allow_normal_finish", not error
                   and finish["workflow"].get("refused") is None
                   and finish["workflow"].get("phase") == "finish"
                   and self.capsule(finish).get("closed", {}).get("carry_over") is False)
        after, error, _ = self.mcp("memory_start", work_id=a)
        self.check("completed_task_survives_new_connection", not error and after.get("mode") == "closed"
                   and after.get("work_id") == a and not after["workflow"]["blocking"])
        reopened, error, _ = self.mcp("memory_save", work_id=a, phase="finish",
                                     unresolved_add=["review new responsibility"])
        self.check("new_obligation_invalidates_existing_finish", not error
                   and reopened["workflow"].get("from") == "finish"
                   and reopened["workflow"].get("requested") == "finish"
                   and reopened["workflow"].get("refused") == "phase_blocked"
                   and reopened["workflow"].get("phase") == "work"
                   and reopened["workflow"].get("terminal") is False
                   and "closed" not in self.capsule(reopened))
        resumed, error, rendered = self.mcp("memory_start", work_id=a)
        text = "\n".join(c.get("text", "") for c in rendered.get("content", []))
        self.check("new_connection_retains_open_responsibility_not_completion", not error
                   and resumed.get("mode") == "resume" and resumed["workflow"]["phase"] == "work"
                   and resumed["workflow"]["verification_results"]["overall"] == "pass"
                   and "review new responsibility" in text and "phase work" in text
                   and " · finished" not in text)
        again, error, _ = self.mcp("memory_save", work_id=a, phase="finish",
                                  fields={"unresolved": []})
        self.check("resolved_responsibility_can_finish_again", not error
                   and again["workflow"].get("refused") is None
                   and self.capsule(again).get("closed", {}).get("carry_over") is False)
        (self.work / "old.txt").write_text("changed after finish\n")
        workflow_text = self.run(["/usr/bin/env", "CORD_PLG_WORK_ID=" + a,
                                  self.cli, "--lang", "en", "workflow", "show"])
        self.check("invalid_terminal_workflow_text_shows_reason_not_finished", workflow_text.returncode == 0
                   and "required_verification:overall:" in workflow_text.stdout
                   and " · finished" not in workflow_text.stdout)
        repeat = self.save(a, phase="finish", closed=True)
        self.check("repeated_terminal_close_rechecks_current_world", repeat.get("close_refused") is True
                   and repeat["workflow"].get("refused") == "phase_blocked")
        self.save(a, phase="work", unresolved=[])
        rc, carried = self.call(["memory", "close", "--carry-over"], wid=a)
        self.check("empty_obligation_handoff_keeps_carry_over", rc == 0
                   and self.capsule(carried).get("closed", {}).get("carry_over") is True)
        c = self.call(["start", "--new-task"])[1]["work_id"]
        self.save(c, phase="work", workflow_spec="verified-task/v0", unresolved=[])
        human = self.run([self.cli, "--lang", "en", "--work-id", c, "memory", "close", "--carry-over"])
        self.check("handoff_text_does_not_claim_success", human.returncode == 0
                   and "no claim of objective success" in human.stdout and "finished;" not in human.stdout)
        self.check("tiers_remained_closed", self.env["CORD_PLG_VERIFY_TIERS"] == "0")
        for flags in (("--phase", "finish"), ("--carry-over",)):
            rc, misuse = self.call(["workflow", "show", *flags])
            self.check("workflow_rejects_save_flags_" + flags[0], rc != 0
                       and "only valid with memory save" in misuse.get("reason", ""), misuse)
        rc, unknown = self.call(["workflow", "show"], wid="work-" + "0" * 32)
        self.check("workflow_unknown_task_is_not_none_or_pass", rc != 0
                   and unknown.get("result") == "failed" and unknown.get("reason") == "work_id_unknown", unknown)
        missing_native = native.with_suffix(".held")
        native.rename(missing_native)
        try:
            for selection, label in ((None, "default"), (a, "explicit")):
                rc, absent = self.call(["workflow", "show"], wid=selection)
                self.check("workflow_no_python_fallback_" + label,
                           rc != 0 and absent.get("result") == "failed", absent)
        finally:
            missing_native.rename(native)
        return dict(native_sha256=sha(native), workflow_sha256=sha(spec), model_calls=0,
                    scope="installed native decision boundaries; not hostile-container isolation")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path, required=True, help="Existing native pack directory")
    parser.add_argument("--out", type=Path, help="Fresh directory; all evidence is retained")
    args = parser.parse_args()
    suite = Acceptance(args)
    result, detail = "inconclusive", {}
    try:
        detail = suite.execute()
        result = "pass"
    except Failure as error:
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
