#!/usr/bin/env python3
"""Legacy side of the repository-task fence contract, with retained evidence.

--product-root is a package containing bin/; --native-dir supplies its binaries.
The output directory must not exist. Nothing in a real prefix is modified.
This constructs storage shapes, not a replacement registration implementation.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--product-root", type=Path, required=True)
    parser.add_argument("--native-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[3]
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    prefix = out / "prefix"
    home = prefix / "home"
    home.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("CORD_PLG_", "PLG_TEST_"))}
    env.update(HOME=str(home), CORD_PLG_PREFIX=str(prefix),
               PLG_TEST_NATIVE_DIR=str(args.native_dir.resolve()),
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    setup = '''ROOT=$1; PRODUCT_ROOT=$2; PREFIX=$3
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=repo-fence-fixture\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
'''
    subprocess.run(["sh", "-eu", "-c", setup, "setup", str(root),
                    str(args.product_root.resolve()), str(prefix)],
                   env=env, check=True, timeout=60)
    cli = prefix / "bin/cord-plg"
    store = prefix / "workspace-checkpoints"
    checks, calls = [], []

    def check(name, condition):
        checks.append({"name": name, "pass": bool(condition)})
        print(("ok " if condition else "not ok ") + name, flush=True)

    def repository(name):
        path = out / name
        path.mkdir()
        for argv in (["init", "-q"], ["config", "user.email", "fixture@example.invalid"],
                     ["config", "user.name", "fixture"]):
            subprocess.run(["git", "-C", str(path), *argv], env=env, check=True,
                           capture_output=True, timeout=30)
        (path / "f").write_text(name + "\n")
        for argv in (["add", "f"], ["commit", "-qm", "fixture"]):
            subprocess.run(["git", "-C", str(path), *argv], env=env, check=True,
                           capture_output=True, timeout=30)
        return path

    def call(label, work, argv, payload=None):
        proc = subprocess.run([str(cli), "--json", *argv], cwd=work, env=env,
                              input=None if payload is None else json.dumps(payload),
                              text=True, capture_output=True, timeout=90)
        (out / (label + ".stdout")).write_text(proc.stdout)
        (out / (label + ".stderr")).write_text(proc.stderr)
        try:
            value = json.loads(proc.stdout)
        except json.JSONDecodeError:
            if proc.returncode == 0:
                raise
            # Incompatible CLI selectors are rejected by argument parsing,
            # before the JSON product response path. Keep the raw output.
            value = {"argument_error": proc.stderr}
        calls.append({"label": label, "argv": argv, "exit": proc.returncode,
                      "result": value.get("result"),
                      "reason": value.get("reason_class", value.get("reason"))})
        return proc.returncode, value

    def fields(name):
        return dict(objective=name, constraints=[], stage="progress", unresolved=[],
                    evidenceRefs=[], next="continue")

    def prepare(name, explicit=False):
        work = repository(name)
        selection = []
        if explicit:
            rc, created = call(name + "-create", work, ["start", "--new-task"])
            assert rc == 0, created
            selection = ["--work-id", created["work_id"]]
        rc, saved = call(name + "-save", work, selection + ["memory", "save"], fields(name))
        assert rc == 0, saved
        capsule = json.loads(Path(saved["capsule_locator"][7:]).read_text())
        pointers = [p for p in (store / "selections/v1").glob("*/active.json")
                    if json.loads(p.read_text())["capsule_sha256"] == saved["capsule_sha256"]]
        assert len(pointers) == 1, pointers
        return work, selection, capsule, pointers[0]

    def fence(capsule, pointer, mismatch):
        value = dict(schema_version="cord-plg-workspace-fresh-selection/v1",
                     workspace_identity=capsule["workspace_identity"])
        if "work_id" in capsule:
            value["work_id"] = capsule["work_id"]
        if mismatch:
            sentinel = "work-" + hashlib.sha256(
                ("repo-fence-test\0" + str(pointer)).encode()).hexdigest()[:32]
            assert sentinel != capsule.get("work_id")
            value["work_id"] = sentinel
        raw = (json.dumps(value, sort_keys=True) + "\n").encode()
        sha = digest(raw)
        obj = store / sha[7:] / "capsule.json"
        obj.parent.mkdir(mode=0o700)
        obj.write_bytes(raw)
        obj.chmod(0o600)
        original = json.loads(pointer.read_text())
        original.update(capsule_path=str(obj), capsule_sha256=sha)
        pointer.write_text(json.dumps(original) + "\n")
        return obj

    # Negative control: the rejected design must actually reproduce the bug.
    work, selection, capsule, pointer = prepare("same-scope-control")
    fence(capsule, pointer, False)
    before = pointer.read_bytes()
    rc, result = call("control-full-save", work, ["memory", "save"], fields("replacement"))
    check("same_scope_full_save_replaces_retirement", rc == 0 and result.get("result") == "pass"
          and pointer.read_bytes() != before)
    replacement = json.loads(Path(result["capsule_locator"][7:]).read_text())
    check("same_scope_replacement_is_independent", replacement["lineage"]["kind"] == "independent")

    unrelated, _, _, _ = prepare("unrelated")
    rc, other = call("unrelated-explicit-create", unrelated, ["start", "--new-task"])
    assert rc == 0, other
    other_selection = ["--work-id", other["work_id"]]

    for kind in ("default", "explicit"):
        work, selection, capsule, pointer = prepare("fenced-" + kind, kind == "explicit")
        obj = fence(capsule, pointer, True)
        # A deliberate invalid object behind a new-directory head verifies that
        # old scans never inspect it. It is NOT a valid repo publication fixture.
        repo_head = store / "repo-selections/v1" / kind / "task/active.json"
        repo_head.parent.mkdir(parents=True)
        repo_head.write_text('{"not_an_old_pointer":true}\n')
        before = (pointer.read_bytes(), obj.read_bytes(), repo_head.read_bytes())
        for label, argv, payload in (
            ("full-save", selection + ["memory", "save"], fields("must refuse")),
            ("start", selection + ["start"], None),
            ("fresh", ["start", "--fresh"], None),
        ):
            # Preserve both observations: selector conflict is not proof that
            # an unqualified --fresh at this location reaches an explicit fence.
            if kind == "explicit" and label == "fresh":
                rc, _ = call("explicit-fresh-selector", work, selection + argv)
                check("explicit_fresh_selector_refused", rc != 0)
            rc, result = call(kind + "-" + label, work, argv, payload)
            reason = json.dumps(result)
            if kind == "explicit" and label == "fresh":
                # Scope clarification: unqualified fresh selects the independent
                # default, not the explicit task. Historical failed runs remain
                # unchanged; this is a changed criterion, not a product fix.
                check("explicit_location_default_fresh_preserved", rc == 0 and
                      result.get("result") == "ready" and
                      result.get("task", {}).get("work_id") is None)
            else:
                check(kind + "_" + label + "_refused", rc != 0 and
                      ("checkpoint_format_retired" in reason or
                       "scoped_pointer_identity_mismatch" in reason))
            check(kind + "_" + label + "_heads_unchanged", before ==
                  (pointer.read_bytes(), obj.read_bytes(), repo_head.read_bytes()))
        rc, _ = call(kind + "-unrelated-start", unrelated, ["start"])
        check(kind + "_unrelated_default_start", rc == 0)
        rc, _ = call(kind + "-unrelated-explicit-start", unrelated, other_selection + ["start"])
        check(kind + "_unrelated_explicit_start", rc == 0)
        fresh = repository(kind + "-unrelated-first-save")
        rc, _ = call(kind + "-unrelated-first-save", fresh, ["memory", "save"], fields("unrelated"))
        check(kind + "_unrelated_first_save", rc == 0)

    result = {"criteria": "selected-task-fence/v2",
              "criteria_change": {
                  "old": "explicit_fresh_refused",
                  "new": "explicit_location_default_fresh_preserved",
                  "reason": "unqualified fresh selects the independent default",
                  "product_fix": False},
              "native_sha256": digest((prefix / "bin/cord-plg-native").read_bytes()),
              "bootstrap_sha256": digest((prefix / "bin/cord-plg-bootstrap").read_bytes()),
              "product_root": str(args.product_root.resolve()),
              "native_dir": str(args.native_dir.resolve()), "calls": calls, "checks": checks,
              "limitations": ["constructed storage, not registration publisher",
                              "no new-native recognition or interrupted recovery",
                              "explicit selector conflict is separate from location fresh"]}
    (out / "results.json").write_text(json.dumps(result, indent=2) + "\n")
    passed = sum(c["pass"] for c in checks)
    print(f"repo-task-retirement: {passed} passed, {len(checks)-passed} failed", flush=True)
    return 0 if passed == len(checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
