#!/usr/bin/env python3
"""Real registration publisher against a supplied legacy native, isolated only.

The output directory must be new. This never rewrites production task state.
Legacy setup and writers use their original implementation. The candidate is
installed only in the owned fixture; registration runs through its actual CLI.
"""
import argparse
import hashlib
import json
import os
import shutil
from pathlib import Path
import subprocess
import time


def sha(raw):
    return "sha256:" + hashlib.sha256(raw).hexdigest()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--legacy-root", type=Path, required=True)
    ap.add_argument("--native-dir", type=Path, required=True)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--legacy-worker", type=Path,
                    help="handshake test executable linked to the unchanged legacy library")
    ap.add_argument("--consumers", action="store_true", help="also exercise current-native A/B/A, report and fresh")
    ap.add_argument("--authorization", action="store_true", help="create and consume original authorizations with the historical executable")
    args = ap.parse_args()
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
    setup = '''ROOT=$1; PREFIX=$2
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=registration-fixture\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
'''
    subprocess.run(["sh", "-eu", "-c", setup, "setup", str(root), str(prefix)],
                   env=env, check=True, timeout=120)
    old = args.legacy_root.resolve() / "bin/cord-plg-native"
    new = prefix / "bin/cord-plg-native"
    cli = prefix / "bin/cord-plg"
    store = prefix / "workspace-checkpoints"
    legacy_bin = out / "legacy-bin"
    shutil.copytree(args.legacy_root.resolve() / "bin", legacy_bin, symlinks=True)
    checks, calls = [], []

    def check(name, condition):
        checks.append({"name": name, "pass": bool(condition)})
        print(("ok " if condition else "not ok ") + name, flush=True)

    def call(label, work, argv, payload=None):
        p = subprocess.run([str(x) for x in argv], cwd=work, env=env,
                           input=None if payload is None else json.dumps(payload),
                           text=True, capture_output=True, timeout=180)
        (out / (label + ".stdout")).write_text(p.stdout)
        (out / (label + ".stderr")).write_text(p.stderr)
        try:
            result = json.loads(p.stdout)
        except json.JSONDecodeError:
            result = {"unparsed": p.stdout, "stderr": p.stderr}
        calls.append({"label": label, "argv": [str(x) for x in argv],
                      "exit": p.returncode, "result": result})
        return p.returncode, result

    def native(binary, *argv):
        return [binary, "--prefix", prefix, "--mode", "json", *argv]

    def repo(name):
        path = out / name
        path.mkdir()
        for argv in (["init", "-q"], ["config", "user.email", "fixture@example.invalid"],
                     ["config", "user.name", "fixture"]):
            subprocess.run(["git", "-C", str(path), *argv], env=env,
                           check=True, capture_output=True, timeout=30)
        (path / "f").write_text(name + "\n")
        for argv in (["add", "f"], ["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"]):
            subprocess.run(["git", "-C", str(path), *argv], env=env,
                           check=True, capture_output=True, timeout=30)
        return path

    def fields(name):
        return dict(objective=name, constraints=[], stage="progress", unresolved=[],
                    evidenceRefs=[], next="continue")

    def selected_bytes(pointer, head):
        value = json.loads(pointer.read_text())
        return (pointer.read_bytes(), Path(value["capsule_path"]).read_bytes(), head.read_bytes())

    def store_bytes():
        return {str(p.relative_to(store)): sha(p.read_bytes())
                for p in store.rglob("*") if p.is_file()}

    unrelated = repo("unrelated")
    rc, _ = call("unrelated-save", unrelated, native(old, "save"), fields("unrelated"))
    assert rc == 0
    rc, other = call("unrelated-task", unrelated, native(old, "start", "--new-task"))
    assert rc == 0, other

    for kind in ("default", "explicit"):
        work = repo(kind)
        selection = []
        if kind == "explicit":
            rc, task = call(kind + "-create", work, native(old, "start", "--new-task"))
            assert rc == 0, task
            selection = ["--work-id", task["work_id"]]
        rc, saved = call(kind + "-source", work, native(old, *selection, "save"), fields(kind))
        assert rc == 0, saved
        if args.authorization:
            sid = 'legacy-' + kind
            def hook_old(sub, **extra):
                body = dict(session_id=sid, cwd=str(work), **extra)
                argv = [old, '--prefix', prefix, '--mode', 'hook', *selection]
                argv += ['start'] if sub == 'start' else ['hook', sub]
                rc, result = call(kind + '-auth-' + str(len(calls)), work, argv, body)
                assert rc == 0, result
                return result
            def delta_old(change):
                nonlocal_saved = json.loads(Path(saved['capsule_locator'][7:]).read_text())
                revision = nonlocal_saved.get('structure', {}).get('revision', 0)
                rc, result = call(kind + '-auth-save-' + str(len(calls)), work,
                    native(old, *selection, 'merge'),
                    dict(structure_delta=dict(read_revision=revision, changes=[change])))
                assert rc == 0, result
                hook_old('post-tool', hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
                    tool_use_id='save-'+str(len(calls)), tool_input=dict(workspace=str(work)),
                    tool_response=dict(structuredContent=result))
                return result
            hook_old('start', hook_event_name='SessionStart')
            hook_old('user-prompt', hook_event_name='UserPromptSubmit', prompt='Keep the public API stable.')
            saved = delta_old(dict(kind='requirement', text='Keep the public API stable.', quote='Keep the public API stable.'))
            revoked_id = json.loads(Path(saved['capsule_locator'][7:]).read_text())['structure']['relations'][-1]['id']
            hook_old('user-prompt', hook_event_name='UserPromptSubmit', prompt='Drop the API requirement.')
            saved = delta_old(dict(op='revoke', target=revoked_id, quote='Drop the API requirement.'))
            saved = delta_old(dict(kind='requirement', text='Keep the changelog current'))
            approved_id = json.loads(Path(saved['capsule_locator'][7:]).read_text())['structure']['relations'][-1]['id']
            hook_old('message-display', hook_event_name='MessageDisplay', turn_id='turn-approval', message_id='proposal-approval',
                index=0, final=True, delta='My reading.\n\nCord proposal: '+approved_id+'\n')
            hook_old('user-prompt', hook_event_name='UserPromptSubmit', prompt='同意')
            saved = delta_old(dict(op='approve', target=approved_id, quote='同意'))
            confirmed = json.loads(Path(saved['capsule_locator'][7:]).read_text())['structure']['relations'][-1]
            check(kind + '_historical_approval_really_consumed', confirmed['accepted']=='accepted' and confirmed['confirmed']['method']=='approval')
            hook_old('user-prompt', hook_event_name='UserPromptSubmit', prompt='Drop the changelog requirement.')
            saved = delta_old(dict(op='revoke', target=approved_id, quote='Drop the changelog requirement.'))
        source = json.loads(Path(saved["capsule_locator"][7:]).read_text())
        rc, started = call(kind + "-source-start", work, native(old, *selection, "start"))
        assert rc == 0, started
        work_id = started.get("work_id") or started.get("task", {}).get("work_id")
        assert work_id, started
        pointers = [p for p in (store / "selections/v1").glob("*/active.json")
                    if json.loads(p.read_text())["capsule_sha256"] == saved["capsule_sha256"]]
        assert len(pointers) == 1
        pointer = pointers[0]
        command = [cli, "--json", "memory", "register-task", "--workspace", work,
                   "--work-id", work_id, "--expected-capsule", saved["capsule_sha256"]]
        before = store_bytes()
        rc, preview = call(kind + "-preview", work, [*command, "--dry-run"])
        check(kind + "_preview_qualified_without_store_writes", rc == 0 and
              preview.get("result") == "ready" and before == store_bytes())
        assert rc == 0, preview
        plan = preview["plan_sha256"]
        rc, _ = call(kind + "-wrong-plan", work,
                     [*command, "--apply-plan", "sha256:" + "0" * 64])
        check(kind + "_wrong_plan_refused_without_effect", rc != 0 and before == store_bytes())
        worker = None
        if args.legacy_worker:
            worker_fields = out / (kind + "-prepared-fields.json")
            worker_fields.write_text(json.dumps(fields("prepared before registration")))
            ready, gate = out / (kind + "-prepared-ready"), out / (kind + "-prepared-gate")
            worker_env = env.copy()
            worker_env.update(CORD_PLG_SELECTION_TEST_PREFIX=str(prefix),
                              CORD_PLG_SELECTION_TEST_WORKSPACE=str(work),
                              CORD_PLG_SELECTION_TEST_FIELDS=str(worker_fields),
                              CORD_PLG_SELECTION_TEST_READY=str(ready),
                              CORD_PLG_SELECTION_TEST_GATE=str(gate))
            if kind == "explicit":
                worker_env['CORD_PLG_SELECTION_TEST_WORK_ID'] = work_id
            worker_log = (out / (kind + "-prepared-worker.log")).open('w')
            worker = subprocess.Popen([str(args.legacy_worker.resolve()), "--exact",
                                       "repo_task_prepared_worker::historical_prepared_writer", "--nocapture", "--test-threads=1"],
                                      cwd=work, env=worker_env, stdout=worker_log, stderr=subprocess.STDOUT)
            deadline = time.monotonic() + 30
            while not ready.exists() and worker.poll() is None and time.monotonic() < deadline:
                time.sleep(.01)
            if not ready.exists():
                gate.write_text('release\n')
                worker.wait(timeout=45); worker_log.close()
                raise AssertionError('historical worker never prepared; see retained log')
        try:
            rc, applied = call(kind + "-apply", work, [*command, "--apply-plan", plan])
            publication_bytes = store_bytes()
        finally:
            if worker:
                gate.write_text('publish\n')
                worker.wait(timeout=45); worker_log.close()
        if worker:
            worker_text = (out / (kind + "-prepared-worker.log")).read_text()
            lines = [line.split('SELECTION_RESULT=', 1)[1] for line in worker_text.splitlines()
                     if 'SELECTION_RESULT=' in line]
            result = json.loads(lines[0]) if len(lines) == 1 else {}
            check(kind + "_historical_prepared_publisher_refused", worker.returncode == 0
                  and result.get('ok') is False
                  and any(s in result.get('error', '') for s in
                          ['checkpoint_format_retired', 'scoped_pointer_identity_mismatch']))
            check(kind + "_historical_prepared_refusal_preserves_store", publication_bytes == store_bytes())
        check(kind + "_real_publisher_committed", rc == 0 and applied.get("status") == "registered")
        assert rc == 0, applied
        proof = json.loads((store / "registration-proofs/v1" / plan[7:] / "proof.json").read_text())
        head = store / "repo-selections/v1" / proof["repo_key"] / work_id / "active.json"
        migrated = json.loads(Path(json.loads(head.read_text())["capsule_path"]).read_text())
        conserved = lambda c: {k: v for k, v in c.items() if k not in ("lineage", "work_id", "task_address")}
        check(kind + "_fields_attachment_and_generation_conserved",
              conserved(migrated) == conserved(source) and applied["work_id"] == work_id and
              applied["generation"] == proof["generation"] and
              migrated["lineage"]["parent_capsule_sha256"] == saved["capsule_sha256"])
        before = selected_bytes(pointer, head)
        rc, repeated = call(kind + "-retry", work, [*command, "--apply-plan", plan])
        check(kind + "_repeat_preserves_head", rc == 0 and repeated.get("reused") is True and
              before == selected_bytes(pointer, head))
        for label, argv, payload in (
            ("save", native(old, *selection, "save"), fields("must not replace")),
            ("start", native(old, *selection, "start"), None),
            ("fresh", native(old, "start", "--fresh"), None),
        ):
            rc, reply = call(kind + "-old-" + label, work, argv, payload)
            expected = rc == 0 if kind == "explicit" and label == "fresh" else rc != 0
            check(kind + "_old_" + label + "_selected_scope", expected)
            check(kind + "_old_" + label + "_preserves_fence_and_repo_head",
                  before == selected_bytes(pointer, head))
        for label, selection_args in (("default", []), ("explicit", ["--work-id", other["work_id"]])):
            rc, _ = call(kind + "-unrelated-" + label, unrelated, native(old, *selection_args, "start"))
            check(kind + "_old_unrelated_" + label + "_start", rc == 0)
        fresh = repo(kind + "-unrelated-new")
        rc, _ = call(kind + "-unrelated-first-save", fresh, native(old, "save"), fields("unrelated"))
        check(kind + "_old_unrelated_first_save", rc == 0)
        before = store_bytes()
        rc, _ = call(kind + "-old-inventory", work, native(old, "store-query"), {"operation": "inventory"})
        check(kind + "_old_collection_refuses_unknown_layout_without_effect", rc != 0 and before == store_bytes())
        # Exercise the actual historical management wrappers with their own
        # native/bootstrap pair. Only this owned fixture's bin is switched;
        # the source store and absolute capsule locators remain unchanged.
        candidate_bin = out / "candidate-bin"
        candidate_manifest = out / "candidate-manifest.json"
        (prefix / "bin").rename(candidate_bin)
        legacy_bin.rename(prefix / "bin")
        (prefix / "manifest.json").rename(candidate_manifest)
        try:
            subprocess.run(["python3", "-B", str(root / "tests/acceptance/fixtures/native-prefix-manifest.py"),
                            str(prefix)], env=env, check=True, timeout=30)
            for label, argv in (("gc", ["gc", "--dry-run"]),
                                ("prune", ["prune", "--keep", "0"])):
                rc, reply = call(kind + "-old-" + label, work,
                                 [cli, "--json", "memory", *argv])
                check(kind + "_old_" + label + "_refuses_without_effect",
                      rc != 0 and reply.get("result") in ("failed", "inconclusive")
                      and reply.get("reason") == "unknown_store_entry"
                      and before == store_bytes())
        finally:
            if (prefix / "manifest.json").exists():
                (prefix / "manifest.json").rename(out / (kind + "-legacy-manifest.json"))
            candidate_manifest.rename(prefix / "manifest.json")
            (prefix / "bin").rename(legacy_bin)
            candidate_bin.rename(prefix / "bin")
        rc, graph = call(kind + "-new-inventory", work, native(new, "store-query"), {"operation": "inventory"})
        check(kind + "_new_inventory_retains_registration_and_sources", rc == 0 and
              applied["capsule_sha256"] in graph.get("roots", []) and
              saved["capsule_sha256"] in graph.get("held", []) and before == store_bytes())
        rc, collected = call(kind + "-new-gc", work, [cli, "--json", "memory", "gc", "--dry-run"])
        check(kind + "_new_gc_retains_source_closure", rc == 0 and
              saved["capsule_sha256"] in collected.get("active_reachable", []) and
              before == store_bytes())
        pointer_before = selected_bytes(pointer, head)
        rc, pruned = call(kind + "-new-prune", work,
                          [cli, "--json", "memory", "prune", "--keep", "0"])
        check(kind + "_new_prune_preserves_pointers", rc == 0 and
              pruned.get("result") == "pass" and pointer_before == selected_bytes(pointer, head))
        rc, recovered = call(kind + "-retry-after-prune", work, [*command, "--apply-plan", plan])
        check(kind + "_new_prune_keeps_recovery_usable", rc == 0 and recovered.get("reused") is True
              and pointer_before == selected_bytes(pointer, head))
        if args.consumers:
            sibling = out / (kind + "-sibling")
            subprocess.run(["git", "-C", str(work), "worktree", "add", "--detach", str(sibling), "HEAD"],
                           env=env, check=True, capture_output=True, timeout=30)
            fence_bytes = pointer.read_bytes()
            for letter, place in (("b", sibling), ("a", work)):
                rc, reply = call(kind + "-new-start-" + letter, place,
                                 native(new, "--work-id", work_id, "start"))
                check(kind + "_registered_start_" + letter, rc == 0 and reply.get("result") == "ready"
                      and (reply.get("work_id") or reply.get("task", {}).get("work_id")) == work_id)
                rc, reply = call(kind + "-new-save-" + letter, place,
                                 [cli, "--json", "--work-id", work_id, "memory", "save", "--merge"],
                                 {"next": "Continue at " + letter})
                published = json.loads(head.read_text())
                check(kind + "_registered_save_" + letter, rc == 0
                      and reply.get("capsule_sha256") == published["capsule_sha256"]
                      and pointer.read_bytes() == fence_bytes)
                cap = json.loads(Path(published["capsule_path"]).read_text())
                check(kind + "_registered_resource_" + letter, cap["workspace_identity"]["workspace"] == str(place)
                      and cap["task_address"] == migrated["task_address"])
            before_head = head.read_bytes()
            rc, report = call(kind + "-new-report", sibling,
                              [cli, "--json", "--work-id", work_id, "memory", "report"])
            check(kind + "_registered_report_from_other_worktree", rc == 0 and report.get("result") != "failed")
            if args.authorization:
                current = json.loads(Path(json.loads(head.read_text())['capsule_path']).read_text())
                def delta_new(change):
                    revision = current['structure']['revision']
                    return call(kind+'-auth-new-'+str(len(calls)), sibling,
                        [cli, '--json', '--work-id', work_id, 'memory', 'save', '--merge'],
                        dict(structure_delta=dict(read_revision=revision,changes=[change])))
                rc, rejected = delta_new(dict(kind='requirement', text='Keep the public API stable.', quote='Keep the public API stable.'))
                check(kind+'_historical_revoked_words_do_not_replay', rc!=0 and 'structure_quote_revoked' in json.dumps(rejected) and head.read_bytes()==before_head)
                rc, proposal = delta_new(dict(kind='requirement', text='Keep the changelog current'))
                assert rc==0, proposal
                current = json.loads(Path(proposal['capsule_locator'][7:]).read_text())
                target = current['structure']['relations'][-1]['id']
                before_head = head.read_bytes()
                rc, rejected = delta_new(dict(op='approve',target=target,quote='同意'))
                check(kind+'_historical_approval_cannot_activate_new_proposal', rc!=0 and 'structure_approve_' in json.dumps(rejected) and head.read_bytes()==before_head)
            rc, _ = call(kind + "-new-fresh", work, native(new, "start", "--fresh"))
            check(kind + "_new_fresh_keeps_registered_head", rc == 0 and head.read_bytes() == before_head)
            check(kind + "_new_fresh_changes_only_migrated_default_source",
                  (pointer.read_bytes() != fence_bytes) if kind == "default" else (pointer.read_bytes() == fence_bytes))
    result = {"checks": checks, "calls": calls, "legacy_native": sha(old.read_bytes()),
              "candidate_native": sha(new.read_bytes()),
              "legacy_worker": None if not args.legacy_worker else sha(args.legacy_worker.read_bytes()),
              "limitations": ["isolated fixture, not production migration", "fault points are covered separately"]}
    (out / "results.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    passed = sum(c["pass"] for c in checks)
    print(f"repo-task-publication: {passed} passed, {len(checks) - passed} failed")
    return 0 if passed == len(checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
