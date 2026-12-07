use super::*;
use crate::checkpoint_store::repo_task::resolver;

#[test]
fn repository_navigation_empty_prefix_is_complete_and_read_only() {
    let f = Fixture::new(false);
    let empty = f.dir.join("empty-prefix");
    store::ensure_private_dir(&empty).unwrap();
    let scan = store::recent_selections(&empty, 10);
    assert!(scan.complete);
    assert!(scan.rows.is_empty());
    assert_eq!(scan.skipped_unreadable, 0);
    assert!(!empty.join("workspace-checkpoints").exists());
}

#[test]
fn repository_creation_preserves_defaults_and_peers_include_other_locations() {
    let f = Fixture::new(false);
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
    )
    .unwrap();
    let default = fs::read(f.pointer()).unwrap();
    let now = "2026-11-08T00:00:00Z";
    let a = crate::checkpoint_prepare::new_task(&f.prefix, &f.workspace, now).unwrap();
    let sibling = f.dir.join("sibling");
    assert!(Command::new("git")
        .current_dir(&f.workspace)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "worktree",
            "add",
            "--detach"
        ])
        .arg(&sibling)
        .arg("HEAD")
        .output()
        .unwrap()
        .status
        .success());
    let b = crate::checkpoint_prepare::new_task(&f.prefix, &sibling, now).unwrap();
    let a_id = a["work_id"].as_str().unwrap();
    let observed = crate::git_basis::identity(&f.workspace).unwrap();
    let peers = store::other_work_snapshots(&f.prefix, &observed, Selection::Work(a_id)).unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0]["digest"], b["capsule_sha256"]);
    let context =
        crate::work_selection::TaskContext::select(&f.prefix, &sibling, Some(a_id)).unwrap();
    let created = context.snapshot(&f.prefix).unwrap()["capsule"].clone();
    assert_eq!(created["lineage"]["kind"], "independent");
    let mut altered = created.clone();
    altered["fields"]["objective"]["value"] = json!("changed after creation");
    assert_eq!(
        resolver::node_claim(&f.root(), &altered).unwrap_err(),
        "task_registration_creation_mismatch"
    );
    assert_eq!(
        context.snapshot(&f.prefix).unwrap()["digest"],
        a["capsule_sha256"]
    );
    assert_eq!(fs::read(f.pointer()).unwrap(), default);
    let selections = store::management::query(
        &f.prefix,
        json!({"operation":"selections"}).as_object().unwrap(),
    )
    .unwrap();
    for task in [&a, &b] {
        assert_eq!(
            selections["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["digest"] == task["capsule_sha256"])
                .count(),
            1
        );
    }
    let selected = store::management::query(
        &f.prefix,
        json!({"operation":"selected","workspace":sibling,"work_id":a_id})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(selected["entry"]["digest"], a["capsule_sha256"]);
    let recent = store::recent_selections(&f.prefix, 10);
    assert!(recent.complete);
    assert_eq!(recent.rows.len(), 3);
    assert!(recent
        .rows
        .iter()
        .any(|row| row.work_id.as_deref() == Some(a_id)));
    assert_eq!(store::find_work(&f.prefix, a_id), Some(f.workspace.clone()));
    let root = f.root();
    let unrelated = root.join("repo-selections/v1").join("f".repeat(64));
    store::ensure_private_dir(&unrelated).unwrap();
    fs::write(unrelated.join("broken"), b"{broken").unwrap();
    let partial = store::recent_selections(&f.prefix, 10);
    assert!(!partial.complete);
    assert_eq!(partial.skipped_unreadable, 1);
    assert_eq!(partial.rows.len(), 3);
    assert_eq!(
        store::other_work_snapshots(&f.prefix, &observed, Selection::Work(a_id))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn repository_creation_faults_recover_one_head_without_recreating_the_task() {
    for fault in [
        publication::Fault::AfterFenceRename,
        publication::Fault::AfterFenceSync,
        publication::Fault::AfterHeadRename,
        publication::Fault::AfterHeadSync,
    ] {
        let f = Fixture::new(false);
        let default = fs::read(f.pointer()).unwrap();
        let mut cap = f.caps[0].clone();
        cap["work_id"] = json!(crate::work_selection::new_id().unwrap());
        let raw = serde_json::to_vec(&cap).unwrap();
        let error = publication::create(&f.prefix, &raw, fault).unwrap_err();
        assert!(
            error.starts_with("task_creation_outcome_unconfirmed:"),
            "{error}"
        );
        let proof = error
            .split("proof_sha256=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let restored = SourceInspection::recover(&f.prefix, proof).unwrap();
        assert_eq!(restored["work_id"], cap["work_id"]);
        assert_eq!(
            SourceInspection::recover(&f.prefix, proof).unwrap()["capsule_sha256"],
            restored["capsule_sha256"]
        );
        assert_eq!(fs::read(f.pointer()).unwrap(), default);
        assert!(
            publication::create(&f.prefix, &raw, publication::Fault::None)
                .unwrap_err()
                .contains("work_id_exists")
        );
    }
}

#[test]
fn registered_prepare_publish_and_binding_keep_one_head_across_a_b_a() {
    for explicit in [false, true] {
        let f = Fixture::new(explicit);
        fs::write(
            f.prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=fixture\n",
        )
        .unwrap();
        let source = f.read().unwrap();
        source.publish(publication::Fault::None).unwrap();
        let fence = fs::read(f.pointer()).unwrap();
        let sibling = f.dir.join("sibling");
        assert!(Command::new("git")
            .current_dir(&f.workspace)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--detach"
            ])
            .arg(&sibling)
            .arg("HEAD")
            .output()
            .unwrap()
            .status
            .success());
        let id = f.canonical();
        let selection = Selection::Work(&id);
        let a =
            crate::work_selection::TaskContext::select(&f.prefix, &f.workspace, Some(&id)).unwrap();
        let b = crate::work_selection::TaskContext::select(&f.prefix, &sibling, Some(&id)).unwrap();
        assert_eq!(
            a.generation,
            source.claim.value["generation"].as_str().map(str::to_owned)
        );
        assert_eq!(a.generation, b.generation);
        b.require_resource(&sibling).unwrap();
        assert!(a.require_resource(&sibling).is_err());
        for (work, next) in [(&sibling, "continue in B"), (&f.workspace, "continue in A")] {
            let result = crate::memory_save::merge_with_origin_for_work(
                &f.prefix,
                work,
                &serde_json::to_vec(&json!({"next":next})).unwrap(),
                "2026-11-08T00:00:00Z",
                "memory_save",
                selection,
            )
            .unwrap();
            let current = a.snapshot(&f.prefix).unwrap();
            assert_eq!(current["digest"], result["capsule_sha256"]);
            assert_eq!(b.snapshot(&f.prefix).unwrap()["digest"], current["digest"]);
            assert_eq!(
                current["capsule"]["workspace_identity"]["workspace"],
                work.to_str().unwrap()
            );
            assert_eq!(fs::read(f.pointer()).unwrap(), fence);
            let restored =
                crate::work_selection::TaskContext::import(&f.prefix, &b.export()).unwrap();
            assert_eq!(restored.workspace, sibling);
            if work == &sibling {
                assert_eq!(
                    current["capsule"]["field_basis"]["stage"]["resource_scope"],
                    checkpoint_format::scope_digest(&f.caps[0]["workspace_identity"]).unwrap()
                );
            }
        }
        // Both writers compose from the same repository head before either
        // publishes. The second must fail CAS even at another resource scope.
        let raw = serde_json::to_vec(
            &f.caps[0]["fields"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.clone(), value["value"].clone()))
                .collect::<serde_json::Map<String, Value>>(),
        )
        .unwrap();
        let writer_a = crate::checkpoint_prepare::prepare_for_work(
            &f.prefix,
            &f.workspace,
            &raw,
            true,
            None,
            None,
            selection,
        )
        .unwrap();
        let writer_b = crate::checkpoint_prepare::prepare_for_work(
            &f.prefix, &sibling, &raw, true, None, None, selection,
        )
        .unwrap();
        writer_b
            .publish(&f.prefix, "2026-11-08T00:00:00Z", "fixture")
            .unwrap();
        let committed = a.snapshot(&f.prefix).unwrap()["digest"].clone();
        assert!(writer_a
            .publish(&f.prefix, "2026-11-08T00:00:00Z", "fixture")
            .is_err());
        assert_eq!(a.snapshot(&f.prefix).unwrap()["digest"], committed);
        let again = SourceInspection::recover(&f.prefix, source.claim.digest()).unwrap();
        assert_eq!(
            again["capsule_sha256"],
            a.snapshot(&f.prefix).unwrap()["digest"]
        );
    }
}

#[test]
fn registered_lookup_is_exact_across_worktrees_and_bad_head_never_falls_back() {
    for explicit in [false, true] {
        let f = Fixture::new(explicit);
        let source = f.read().unwrap();
        let committed = source.publish(publication::Fault::None).unwrap();
        let sibling = f.dir.join("sibling");
        let result = Command::new("git")
            .current_dir(&f.workspace)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--detach",
            ])
            .arg(&sibling)
            .arg("HEAD")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let id = f.canonical();
        let scope = crate::git_basis::observe_scope(&sibling).unwrap();
        let before = inventory(&f.root());
        let selected = resolver::read(&f.root(), scope.stable(), Selection::Work(&id), true)
            .unwrap()
            .unwrap();
        assert_eq!(selected.digest, committed["capsule_sha256"]);
        assert_eq!(
            selected.capsule["task_address"]["generation"],
            source.claim.value["generation"]
        );
        assert_eq!(inventory(&f.root()), before);
        assert!(
            resolver::read(&f.root(), scope.stable(), Selection::Default, true)
                .unwrap()
                .is_none()
        );
        let mut other = scope.stable().clone();
        other["repository_common_dir"] = json!("/a/different/repository.git");
        assert!(
            resolver::read(&f.root(), &other, Selection::Work(&id), true)
                .unwrap()
                .is_none()
        );
        // Corrupt unrelated rows cannot poison an exact lookup: no enumeration.
        let unrelated = f.root().join("repo-selections/v1").join("f".repeat(64));
        store::ensure_private_dir(&unrelated).unwrap();
        fs::write(unrelated.join("broken"), b"{broken").unwrap();
        assert!(
            resolver::read(&f.root(), scope.stable(), Selection::Work(&id), true)
                .unwrap()
                .is_some()
        );
        let path = f.root().join(source.claim.head_path());
        fs::write(&path, b"{broken").unwrap();
        assert!(resolver::read(&f.root(), scope.stable(), Selection::Work(&id), true).is_err());
    }
}

#[test]
fn registered_lookup_checks_proof_and_directory_identity() {
    let f = Fixture::new(true);
    let source = f.read().unwrap();
    source.publish(publication::Fault::None).unwrap();
    let identity = &f.caps[0]["workspace_identity"];
    let id = f.canonical();
    let proof = f.root().join(source.claim.proof_path());
    let raw = fs::read(&proof).unwrap();
    fs::write(&proof, b"{broken").unwrap();
    assert!(resolver::read(&f.root(), identity, Selection::Work(&id), false).is_err());
    fs::write(&proof, raw).unwrap();
    let directory = f.root().join("repo-selections/v1");
    let moved = f.root().join("original-repo-selections");
    fs::rename(&directory, &moved).unwrap();
    symlink(&moved, &directory).unwrap();
    assert!(resolver::read(&f.root(), identity, Selection::Work(&id), false).is_err());
}

#[test]
fn registered_originals_report_and_authorization_follow_only_proven_locations() {
    use crate::structure_audit::Instructions as _;
    use crate::task_structure::SourceLookup;
    for explicit in [false, true] {
        let f = Fixture::new(explicit);
        fs::write(
            f.prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=fixture\n",
        )
        .unwrap();
        let id = f.canonical();
        let sibling = f.dir.join("sibling");
        let outside = f.dir.join("unvisited");
        for p in [&sibling, &outside] {
            assert!(Command::new("git")
                .current_dir(&f.workspace)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "worktree",
                    "add",
                    "--detach"
                ])
                .arg(p)
                .arg("HEAD")
                .output()
                .unwrap()
                .status
                .success());
        }
        let prompt =
            |sid: &str, location: &Path, storage: Option<&str>, canonical: &str, text: &str| {
                crate::session::open(
                    &f.prefix,
                    sid,
                    location.to_str().unwrap(),
                    "test",
                    None,
                    "2026-11-08T00:00:00Z",
                )
                .unwrap();
                let mut event = json!({"kind":"prompt", "text":text,
                "sha256":checkpoint_format::digest(text.as_bytes()), "task_id":canonical});
                if let Some(storage) = storage {
                    event["work_id"] = json!(storage);
                }
                crate::session::record(&f.prefix, sid, &event, "2026-11-08T00:00:01Z").unwrap();
            };
        prompt(
            "source-a",
            &f.workspace,
            f.source_id.as_deref(),
            &id,
            "Keep the original requirement.",
        );
        let inspection = f.read().unwrap();
        inspection.publish(publication::Fault::None).unwrap();
        // B is explicitly selected but has not saved a capsule yet.
        prompt(
            "attached-b",
            &sibling,
            Some(&id),
            &id,
            "Keep the new requirement.",
        );
        prompt(
            "other-default",
            &f.workspace,
            None,
            &format!("work-{}", "f".repeat(32)),
            "Not this generation.",
        );
        prompt(
            "unvisited-c",
            &outside,
            Some(&id),
            &id,
            "Same id at an unproven location.",
        );
        let locator =
            crate::session::SourceLocator::new(&f.prefix, sibling.to_str().unwrap(), Some(&id));
        let prompts = locator.prompts().unwrap();
        assert_eq!(prompts.len(), 2);
        assert!(prompts
            .iter()
            .any(|p| p.1 == "Keep the original requirement."));
        assert!(prompts.iter().any(|p| p.1 == "Keep the new requirement."));
        let old = locator
            .locate(&checkpoint_format::digest(
                b"Keep the original requirement.",
            ))
            .unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].session, "source-a");
        assert_eq!(old[0].line, 2);
        let history = locator.history().unwrap();
        assert!(history.revisions.contains_key(f.head()));
        let window = crate::task_report::window_for_work(&f.prefix, &sibling, Selection::Work(&id))
            .unwrap()
            .unwrap();
        let members = crate::checkpoint_store::repo_task::membership::Members::from_chain(
            &f.prefix,
            &window.chain,
            &crate::git_basis::identity(&sibling).unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            crate::checkpoint_store::repo_task::membership::view_agrees(
                &f.prefix,
                &window.chain,
                &crate::git_basis::identity(&sibling).unwrap(),
            ),
            window.chain.len()
        );
        let other = format!("work-{}", "f".repeat(32));
        assert!(members.matches(
            f.workspace.to_str().unwrap(),
            &json!({"work_id":id,"task_id":other})
        ));
        assert!(!members.matches(
            f.workspace.to_str().unwrap(),
            &json!({"work_id":other,"task_id":id})
        ));
        assert!(!members.matches(
            f.workspace.to_str().unwrap(),
            &json!({"work_id":id,"task_id":id,"attribution":"unassigned"})
        ));
        let observation = json!({"kind":"verification_observation", "task_id":id});
        let native = json!({"work_id":id});
        assert_eq!(
            members.original_default_observation(
                f.workspace.to_str().unwrap(),
                &observation,
                &native
            ),
            !explicit
        );
        assert!(!members.original_default_observation(
            sibling.to_str().unwrap(),
            &observation,
            &native
        ));
        assert!(!members.original_default_observation(
            f.workspace.to_str().unwrap(),
            &json!({"task_id":"another-task"}),
            &native
        ));
        assert!(!members.original_default_observation(
            f.workspace.to_str().unwrap(),
            &observation,
            &json!({"work_id":format!("work-{}", "f".repeat(32))})
        ));
        let text: Vec<_> = window
            .sessions
            .iter()
            .flat_map(|s| s.3.iter())
            .filter_map(|ev| ev["text"].as_str())
            .collect();
        assert_eq!(text.len(), 2);
        let context =
            crate::work_selection::TaskContext::select(&f.prefix, &sibling, Some(&id)).unwrap();
        let audit = crate::session::audit_sources(&f.prefix, &context);
        assert!(audit.incomplete().is_empty());
        assert_eq!(
            audit
                .records(&checkpoint_format::digest(
                    b"Keep the original requirement."
                ))
                .unwrap()
                .len(),
            1
        );
        assert!(audit
            .records(&checkpoint_format::digest(
                b"Same id at an unproven location."
            ))
            .unwrap()
            .is_empty());
        // An old source's damage is still an error at B, not an empty source.
        fs::write(
            f.prefix.join("sessions/source-a/events.jsonl"),
            b"{broken\n",
        )
        .unwrap();
        let locator =
            crate::session::SourceLocator::new(&f.prefix, sibling.to_str().unwrap(), Some(&id));
        assert!(locator.prompts().is_err());
    }
}

#[test]
fn registered_default_fresh_is_explicit_committed_and_keeps_the_repository_head() {
    for explicit in [false, true] {
        let f = Fixture::new(explicit);
        fs::write(
            f.prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=fixture\n",
        )
        .unwrap();
        let source = f.read().unwrap();
        source.publish(publication::Fault::None).unwrap();
        let head_path = f.root().join(source.claim.head_path());
        let head = fs::read(&head_path).unwrap();
        let marker = fs::read(f.pointer()).unwrap();
        if !explicit {
            let error = store::read_selected_for_scope_for_work(
                &f.prefix,
                crate::git_basis::observe_scope(&f.workspace)
                    .unwrap()
                    .stable(),
                Selection::Default,
            )
            .unwrap_err();
            assert!(error.starts_with("task_registered:"), "{error}");
            crate::checkpoint_prepare::fresh_after_registration(
                &f.prefix,
                &f.workspace,
                "2026-11-08T00:00:00Z",
            )
            .unwrap();
            let local = store::read_selected_for_scope_for_work(
                &f.prefix,
                crate::git_basis::observe_scope(&f.workspace)
                    .unwrap()
                    .stable(),
                Selection::Default,
            )
            .unwrap()
            .unwrap();
            assert!(local["capsule"].get("task_address").is_none());
            assert!(local["capsule"].get("work_id").is_none());
            assert_ne!(
                crate::work_selection::default_generation(&f.prefix, &local).unwrap(),
                source.claim.value["generation"]
            );
            assert_ne!(fs::read(f.pointer()).unwrap(), marker);
        } else {
            crate::checkpoint_prepare::fresh_after_registration(
                &f.prefix,
                &f.workspace,
                "2026-11-08T00:00:00Z",
            )
            .unwrap();
            assert_eq!(fs::read(f.pointer()).unwrap(), marker);
        }
        assert_eq!(fs::read(head_path).unwrap(), head);
        let id = f.canonical();
        assert_eq!(
            store::read_selected_for_scope_for_work(
                &f.prefix,
                crate::git_basis::observe_scope(&f.workspace)
                    .unwrap()
                    .stable(),
                Selection::Work(&id)
            )
            .unwrap()
            .unwrap()["digest"],
            serde_json::from_slice::<Value>(&head).unwrap()["capsule_sha256"]
        );
    }
}

#[test]
fn registered_default_fresh_refuses_pending_registration_without_changing_bytes() {
    let f = Fixture::new(false);
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=fixture\n",
    )
    .unwrap();
    let source = f.read().unwrap();
    assert!(source.publish(publication::Fault::AfterFenceSync).is_err());
    let before = inventory(&f.root());
    let error = crate::checkpoint_prepare::fresh_after_registration(
        &f.prefix,
        &f.workspace,
        "2026-11-08T00:00:00Z",
    )
    .unwrap_err();
    assert!(error.starts_with("task_registration_pending:"), "{error}");
    assert_eq!(inventory(&f.root()), before);
}
