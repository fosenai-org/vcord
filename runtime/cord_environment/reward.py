"""Quality projection from sealed independent checks; native owns task/cost facts."""
import json
import stat
from pathlib import Path

from . import final_verification, review_obligation, feedback_loop, outcome
from .cord_task import material_digest
from .material import material
from .public_verification import BUSINESS_OBSERVERS, installed_observer

CONFIG = "reward-feedback.json"


def paired_checks(run, config):
    if final_verification.settings(config) is None:
        raise ValueError("reward requires a declared independent final")
    feedback = run.get("feedback", {})
    finals = feedback.get("final_checks", [])
    if not isinstance(finals, list) or len(finals) > 1:
        raise ValueError("reward requires at most one final opportunity")
    if not finals:
        if run.get("result") == "pass":
            raise ValueError("successful run lacks its independent final")
        return []
    final = finals[0]
    index = review_obligation.settings(config)["opportunities"]
    public = [v for v in feedback["verifications"] if v.get("index") == index]
    if type(final.get("index")) is not int or final["index"] != index or len(public) != 1:
        raise ValueError("reward final/public opportunity differs")
    return [public[0], final]


def material_names(root, run, config):
    checks = paired_checks(run, config)
    bounded = feedback_loop.public_quota(config) == 2
    if bounded:
        checks = [c for group in run["feedback"]["public_checks"] for c in group["checks"]] + run["feedback"]["final_checks"]
    if run.get("business"):
        proof = run["business_evidence"]
        if (set(proof) != {"work_id", "contract", "files"}
                or proof["contract"] not in BUSINESS_OBSERVERS or proof["work_id"] != run["work_id"]):
            raise ValueError("reward business identity differs")
        for name, sha in proof["files"].items():
            material(root, name, sha)
        return set(proof["files"])
    names = outcome.material_names(root, run) if bounded else set()
    for check in checks:
        for ref in (check["raw"], check["evidence"]):
            relative, path = Path(ref["path"]), Path(root) / ref["path"]
            if relative.is_absolute() or ".." in relative.parts or path.resolve() != path:
                raise ValueError("unsafe reward material path")
            material(root, ref["path"], ref["sha256"])
        if Path(check["evidence"]["path"]).name != "check.json":
            raise ValueError("reward check filename differs")
        names.add(check["raw"]["path"])
        state = Path(check["evidence"]["path"]).parent
        names.update(str(state / name) for name in ("check.json", "binding.json", "observation.json",
                     "service.py", "external_http_judge.py", "check.py", "trusted-git-config"))
        src = Path(root) / state / "src"
        if src.is_symlink() or not src.is_dir():
            raise ValueError("reward source snapshot missing or aliased")
        for path in src.rglob("*"):
            mode = path.lstat().st_mode
            if stat.S_ISREG(mode):
                names.add(str(path.relative_to(root)))
            elif not stat.S_ISDIR(mode):
                raise ValueError("unsafe reward source material")
    # Use the existing safe regular-file reader before any validator follows paths.
    for name in names:
        relative, path = Path(name), Path(root) / name
        if relative.is_absolute() or ".." in relative.parts or path.resolve() != path:
            raise ValueError("unsafe reward material path")
        material(root, name, material_digest(path))
    return names


def project(root, run, task):
    root = Path(root)
    config = json.loads(material(root, CONFIG, run["inputs"]["feedback"]["sha256"]))
    names = material_names(root, run, config) | {CONFIG}
    business = bool(run.get("business"))
    observer = installed_observer(run)
    checks = paired_checks(run, config)
    work = run["work_id"]
    if task["task"]["work_id"] != work:
        raise ValueError("reward task differs")
    if feedback_loop.public_quota(config) == 2:
        checked = outcome.public_checks(root, run, config, observer)
        for check in checked:
            receipt = check["receipt"]
            matches = [e for e in task["executions"] if e["execution_id"] == receipt["recording"]["execution_id"]]
            if (len(matches) != 1 or any(matches[0][k] != receipt[k] for k in
                    ("exit_code", "result", "cancelled", "duration_ms", "output_sha256"))
                    or matches[0]["event_sha256"] != receipt["recording"]["event_ref"]["sha256"]):
                raise ValueError("bounded check differs from native execution")
    if business:
        business_summary, _ = observer.consume_business_evidence(root, run, task)
        # A complete final cannot be hidden by deleting only its summary reference.
        finals = set()
        for name, sha in run["business_evidence"]["files"].items():
            if name.startswith("business-checks/") and name.endswith("/check.json"):
                saved = json.loads(material(root, name, sha))
                if not saved.get("error") and saved.get("binding", {}).get("final") is True:
                    finals.add(name)
        selected = {checks[-1]["evidence"]["path"]} if checks else set()
        if finals != selected:
            raise ValueError("reward final inventory differs")
    quality, status, evidence = None, "not_run", None
    if checks:
        public, final = checks
        ident, command = review_obligation.opportunity(config, public["index"])
        observer.validate_check(root, public, work, observer.OVERALL_CONTRACT,
                                verify_id=ident, verify_command=command)
        final_verification.validate_check(root, final, public, work, observer.OVERALL_CONTRACT,
                                         config, observer_validator=observer.validate_check)
        for check in checks:
            receipt = check["receipt"]
            matched = [e for e in task["executions"]
                       if e["execution_id"] == receipt["recording"]["execution_id"]]
            fields = ("exit_code", "result", "cancelled", "duration_ms", "output_sha256")
            if (len(matched) != 1 or any(matched[0][k] != receipt[k] for k in fields)
                    or matched[0]["event_sha256"] != receipt["recording"]["event_ref"]["sha256"]):
                raise ValueError("reward receipt differs from native execution")
        final_observation = final["observation"]
        status, evidence = final_observation["status"], final["evidence"]
        if business:
            files = run["business_evidence"]["files"]
            source = observer.source_digest(*(material(root, name, files[name])
                for name in ("app/answer.md", "app/.cord/world/state.json")))
            current = task["task"]["current_completion"]["verification_results"].get(final_verification.IDENT)
            expected = {"pass": "pass", "failed": "verification_failed"}.get(status)
            if (expected is None or current != expected or not business_summary["world_consistent"]
                    or source != final["binding"]["source_sha256"]):
                raise ValueError("reward business final is not current")
            quality = final_observation["upstream"]["score"]
        elif status in ("pass", "failed"):
            quality = final_observation["cases_pass"] / final_observation["cases_total"]
    cancelled = run.get("feedback", {}).get("cancelled") is True
    if cancelled:
        quality = None
    return {"schema": "cord-environment-reward/v1", "work_id": work,
            "contract": observer.OVERALL_CONTRACT, "quality": quality, "final_status": status,
            "final_evidence": evidence, "cancelled": cancelled, "cost_source": "task.jsonl:cost",
            "scope": "fixed quality projection; no task completion, cost weight or learning claim"}, names
