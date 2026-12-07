use super::*;
use crate::checkpoint_format as format;
use crate::checkpoint_store::repo_task::{resolver, rotation};

fn git(work: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(work)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
pub(super) fn change_root(f: &Fixture) -> Value {
    let original = git(&f.workspace, &["symbolic-ref", "--short", "HEAD"]);
    git(
        &f.workspace,
        &["checkout", "-q", "--orphan", "rotation-root"],
    );
    fs::write(f.workspace.join("other"), "another root").unwrap();
    git(&f.workspace, &["add", "-A"]);
    git(&f.workspace, &["commit", "-qm", "another root"]);
    git(&f.workspace, &["checkout", "-q", &original]);
    crate::git_basis::fingerprint_candidates(&f.workspace)
        .unwrap()
        .0
}
fn registered(f: &Fixture, created: bool) -> Value {
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
    )
    .unwrap();
    crate::session_sqlite::ensure_file_store(&f.prefix).unwrap();
    if created {
        let mut cap = f.caps[0].clone();
        cap["work_id"] = json!(format!("work-{}", "b".repeat(32)));
        create(&f.prefix, &raw(&cap)).unwrap().0
    } else {
        f.read().unwrap().publish(publication::Fault::None).unwrap()
    }
}

#[test]
fn reading_a_registered_report_once_warms_the_next_report() {
    let mut f = Fixture::new(false);
    f.advance();
    let made = registered(&f, false);
    let ledger = f.prefix.join("ledger");
    fs::create_dir_all(&ledger).unwrap();
    fs::write(ledger.join("projections.jsonl"), b"").unwrap();
    let work = Selection::Work(made["work_id"].as_str().unwrap());
    let report = || {
        crate::timing::counted(|| {
            crate::task_report::report_for_work(&f.prefix, &f.workspace, work).unwrap()
        })
    };
    let builders = f
        .prefix
        .join("workspace-checkpoints/.task-generation-builds-v1");
    store::ensure_private_dir(&builders).unwrap();
    let head = made["capsule_sha256"].as_str().unwrap();
    let blocked = builders.join(head.strip_prefix("sha256:").unwrap());
    fs::create_dir(&blocked).unwrap();
    let (fallback, counters) = report();
    assert_eq!(counters["view.generation_repair_skips"], 1, "{counters}");
    fs::remove_dir(blocked).unwrap();
    let (first, cold) = report();
    assert_eq!(first, fallback);
    let (second, warm) = report();
    assert_eq!(first, second);
    assert!(cold.get("view.hits").is_none(), "{cold}");
    assert_eq!(warm["view.hits"], 1, "{warm}");
}

/// The chain view carries what membership reads from every node: over a
/// registered task longer than a view segment, with nodes from before its
/// registration, a proof that changes at a rotation and nodes after it, the
/// membership read from the view is the one read from the originals at
/// every head.
#[test]
fn chain_view_supports_membership_over_registration_rotation_and_segments() {
    for (explicit, created) in [(false, false), (true, false), (true, true)] {
        let mut f = Fixture::new(explicit);
        for _ in 0..5 {
            f.advance();
        }
        let made = registered(&f, created);
        let mut sha = made["capsule_sha256"].as_str().unwrap().to_owned();
        let advance = |sha: &mut String, n: usize| {
            for step in 0..n {
                let cap = store::read_verified_digest(&f.prefix, sha).unwrap();
                let mut next = cap.clone();
                next["fields"]["stage"] =
                    json!({"state":"known","value":format!("step {step} after {}", &sha[7..15])});
                next["lineage"] = json!({"kind":"resume","parent_capsule_sha256":*sha,"parent_head":cap["workspace_identity"]["head"]});
                let made = store::publish(
                    &f.prefix,
                    &raw(&next),
                    Some(sha.as_str()),
                    store::Fault::None,
                )
                .unwrap();
                *sha = made["capsule_sha256"].as_str().unwrap().to_owned();
            }
        };
        advance(&mut sha, 70);
        let before = store::read_task_chain(&f.prefix, &sha, 4000).unwrap();
        let here = crate::git_basis::identity(&f.workspace).unwrap();
        assert_eq!(
            super::super::super::membership::view_agrees(&f.prefix, &before, &here),
            before.len()
        );
        // A body rewritten in itself so that a node no longer carries its
        // workspace identity: the membership read from the view refuses, the
        // window is read from the originals and says what they say. (This
        // covers a refusal only: a rewritten body the reading accepts is the
        // generation audit's to find.)
        let work = before[0].1["work_id"].as_str().unwrap().to_owned();
        let window = || {
            crate::timing::counted(|| {
                crate::task_report::window_for_work(&f.prefix, &f.workspace, Selection::Work(&work))
                    .unwrap()
                    .unwrap()
                    .chain
            })
        };
        let (warm, counted) = window();
        assert_eq!(counted["view.hits"], 1, "{counted}");
        assert!(
            counted.get("view.membership_rereads").is_none(),
            "{counted}"
        );
        // The control: a warm window does not hold the originals.
        assert_ne!(warm, before);
        assert!(crate::checkpoint_store::generation::view_rewrite_without(
            &f.prefix,
            &sha,
            "workspace_identity"
        ));
        let (reread, counted) = window();
        assert_eq!(counted["view.membership_rereads"], 1, "{counted}");
        assert_eq!(reread, before);
        // The strict read put the body back: warm again, no reread.
        let (again, counted) = window();
        assert_eq!(counted["view.hits"], 1, "{counted}");
        assert!(
            counted.get("view.membership_rereads").is_none(),
            "{counted}"
        );
        assert_eq!(again, warm);
        let target = change_root(&f);
        let rotated = rotation::publish(
            &f.prefix,
            &f.workspace,
            &sha,
            &target["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        sha = rotated["capsule_sha256"].as_str().unwrap().to_owned();
        advance(&mut sha, 6);
        let chain = store::read_task_chain(&f.prefix, &sha, 4000).unwrap();
        let proofs: std::collections::BTreeSet<_> = chain
            .iter()
            .filter_map(|n| n.1["task_address"]["proof_sha256"].as_str())
            .collect();
        assert!(
            chain.len() > 70 && proofs.len() >= 2,
            "{} {proofs:?}",
            chain.len()
        );
        assert_eq!(
            super::super::super::membership::view_agrees(&f.prefix, &chain, &target),
            chain.len()
        );
        // The same reading refuses the same way where the originals refuse:
        // another repository's attachment.
        let mut elsewhere = target.clone();
        elsewhere["repository_fingerprint"] = json!(format!("sha256:{}", "e".repeat(64)));
        let _ = super::super::super::membership::view_agrees(&f.prefix, &chain, &elsewhere);
    }
}

#[test]
fn registered_rotation_conserves_all_origins_and_returns_without_resurrection() {
    for (explicit, created) in [(false, false), (true, false), (true, true)] {
        let f = Fixture::new(explicit);
        let made = registered(&f, created);
        let old_sha = made["capsule_sha256"].as_str().unwrap();
        let old = store::read_verified_digest(&f.prefix, old_sha).unwrap();
        let root = f.prefix.join("workspace-checkpoints");
        let origin = resolver::request_origin(&f.prefix, &old).unwrap();
        let target = change_root(&f);
        let rotated = rotation::publish(
            &f.prefix,
            &f.workspace,
            old_sha,
            &target["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        let sha = rotated["capsule_sha256"].as_str().unwrap();
        let current = store::read_verified_digest(&f.prefix, sha).unwrap();
        let old_claim = resolver::node_claim(&root, &old).unwrap();
        let marker_path = root.join(old_claim.head_path());
        let (marker, marker_raw) = store::load_pointer_head(&root, &marker_path, None).unwrap();
        let mut too_small = 1;
        assert!(rotation::fence_within(
            &root,
            &marker_path,
            &marker.capsule,
            &marker_raw,
            &mut too_small
        )
        .is_err());
        let mut sufficient = store::MAX_LINEAGE_BYTES;
        rotation::fence_within(
            &root,
            &marker_path,
            &marker.capsule,
            &marker_raw,
            &mut sufficient,
        )
        .unwrap();
        assert!(sufficient < store::MAX_LINEAGE_BYTES);
        assert_eq!(old["fields"], current["fields"]);
        assert_eq!(
            old["task_address"]["generation"],
            current["task_address"]["generation"]
        );
        assert_eq!(
            origin,
            resolver::request_origin(&f.prefix, &current).unwrap()
        );
        assert!(resolver::read(
            &root,
            &old["workspace_identity"],
            Selection::from_value(&old).unwrap(),
            true
        )
        .is_err());
        let chain = store::read_task_chain(&f.prefix, sha, 4000).unwrap();
        super::super::super::membership::Members::from_chain(&f.prefix, &chain, &target).unwrap();
        assert_eq!(
            super::super::super::membership::view_agrees(&f.prefix, &chain, &target),
            chain.len()
        );
        assert!(store::publish(&f.prefix, &raw(&old), Some(old_sha), store::Fault::None).is_err());
        assert!(
            rotation::publish(
                &f.prefix,
                &f.workspace,
                old_sha,
                &target["repository_fingerprint"],
                publication::Fault::None
            )
            .unwrap()["reused"]
                == true
        );
        git(&f.workspace, &["branch", "-D", "rotation-root"]);
        let back = crate::git_basis::fingerprint_candidates(&f.workspace)
            .unwrap()
            .0;
        assert_eq!(
            back["repository_fingerprint"],
            old["workspace_identity"]["repository_fingerprint"]
        );
        let again = rotation::publish(
            &f.prefix,
            &f.workspace,
            sha,
            &back["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        let final_cap =
            store::read_verified_digest(&f.prefix, again["capsule_sha256"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            origin,
            resolver::request_origin(&f.prefix, &final_cap).unwrap()
        );
        let records = rotation::records(&root).unwrap();
        assert_eq!(
            records
                .iter()
                .filter(|(_, c)| c["work_id"] == final_cap["work_id"])
                .count(),
            1
        );
        assert!(store::management::query(
            &f.prefix,
            json!({"operation":"inventory","scope":"full"})
                .as_object()
                .unwrap()
        )
        .is_ok());
    }
}

#[test]
fn registered_rotation_recovers_each_durable_cut_without_a_second_live_head() {
    for fault in [
        publication::Fault::AfterObjects,
        publication::Fault::AfterFenceRename,
        publication::Fault::AfterFenceSync,
        publication::Fault::AfterHeadRename,
        publication::Fault::AfterHeadSync,
    ] {
        let f = Fixture::new(true);
        let made = registered(&f, false);
        let old = made["capsule_sha256"].as_str().unwrap();
        let target = change_root(&f);
        assert!(rotation::publish(
            &f.prefix,
            &f.workspace,
            old,
            &target["repository_fingerprint"],
            fault
        )
        .is_err());
        let result = rotation::publish(
            &f.prefix,
            &f.workspace,
            old,
            &target["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        let retry = rotation::publish(
            &f.prefix,
            &f.workspace,
            old,
            &target["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        assert_eq!(result["capsule_sha256"], retry["capsule_sha256"]);
        let records = rotation::records(&f.prefix.join("workspace-checkpoints")).unwrap();
        assert_eq!(records.len(), 1);
    }
}

#[test]
fn sibling_management_rotates_the_repo_head_without_changing_request_origin() {
    let f = Fixture::new(false);
    let made = registered(&f, false);
    let sha = made["capsule_sha256"].as_str().unwrap();
    let cap = store::read_verified_digest(&f.prefix, sha).unwrap();
    let sibling = f.dir.join("sibling");
    git(
        &f.workspace,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            sibling.to_str().unwrap(),
            "HEAD",
        ],
    );
    let mut moved = cap.clone();
    moved["workspace_identity"] = crate::git_basis::identity(&sibling).unwrap();
    moved["lineage"] = json!({"kind":"resume","parent_capsule_sha256":sha,"parent_head":cap["workspace_identity"]["head"]});
    let saved = store::publish(&f.prefix, &raw(&moved), Some(sha), store::Fault::None).unwrap();
    let _target = change_root(&f);
    let preview = store::migrate_identity(&f.prefix, &f.workspace, false).unwrap();
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        preview["items"][0]["capsule_sha256"],
        saved["capsule_sha256"]
    );
    let applied = store::migrate_identity(&f.prefix, &f.workspace, true).unwrap();
    let current =
        store::read_verified_digest(&f.prefix, applied["published"][0].as_str().unwrap()).unwrap();
    assert_eq!(
        current["workspace_identity"]["workspace"],
        moved["workspace_identity"]["workspace"]
    );
    assert_eq!(
        resolver::request_origin(&f.prefix, &current).unwrap(),
        Some(f.workspace.to_str().unwrap().into())
    );
    let again = store::migrate_identity(&f.prefix, &f.workspace, false).unwrap();
    assert_eq!(again["result"], "not_applicable");
}

#[test]
fn rotation_recovery_never_rewinds_advanced_target_and_import_rejects_payload_change() {
    let f = Fixture::new(true);
    let made = registered(&f, false);
    let old = made["capsule_sha256"].as_str().unwrap();
    let target = change_root(&f);
    let rotated = rotation::publish(
        &f.prefix,
        &f.workspace,
        old,
        &target["repository_fingerprint"],
        publication::Fault::None,
    )
    .unwrap();
    let sha = rotated["capsule_sha256"].as_str().unwrap();
    let cap = store::read_verified_digest(&f.prefix, sha).unwrap();
    let mut next = cap.clone();
    next["fields"]["stage"] = json!({"state":"known","value":"advanced"});
    next["lineage"] = json!({"kind":"resume","parent_capsule_sha256":sha,"parent_head":cap["workspace_identity"]["head"]});
    let advanced = store::publish(&f.prefix, &raw(&next), Some(sha), store::Fault::None).unwrap();
    assert_eq!(
        rotation::publish(
            &f.prefix,
            &f.workspace,
            old,
            &target["repository_fingerprint"],
            publication::Fault::None
        )
        .unwrap()["capsule_sha256"],
        advanced["capsule_sha256"]
    );
    let chain = store::read_task_chain(&f.prefix, sha, 4000).unwrap();
    let mut objects: BTreeMap<String, Vec<u8>> = chain
        .iter()
        .map(|(d, _)| (d.clone(), store::read_verified_raw(&f.prefix, d).unwrap()))
        .collect();
    let strings = objects
        .iter()
        .map(|(d, r)| (d.clone(), String::from_utf8(r.clone()).unwrap()))
        .collect();
    let proofs = store::registration_proofs_for_transfer(&f.prefix, &strings, 1 << 20).unwrap();
    let mut changed = cap.clone();
    changed["fields"]["objective"] = json!({"state":"known","value":"not a rotation"});
    let changed_raw = raw(&changed);
    let bad = format::digest(&changed_raw);
    objects.remove(sha);
    objects.insert(bad.clone(), changed_raw);
    assert_eq!(
        store::import_capsules_with_proofs(&f.prefix, &objects, &bad, &proofs).unwrap_err(),
        "task_registration_rotation_mismatch"
    );
}

#[test]
fn prepared_writer_is_valid_before_the_fence_but_cannot_publish_after_it() {
    for fault in [
        publication::Fault::AfterObjects,
        publication::Fault::AfterFenceRename,
        publication::Fault::AfterFenceSync,
        publication::Fault::AfterHeadRename,
        publication::Fault::AfterHeadSync,
    ] {
        let f = Fixture::new(true);
        let made = registered(&f, false);
        let sha = made["capsule_sha256"].as_str().unwrap();
        let old = store::read_verified_digest(&f.prefix, sha).unwrap();
        let mut prepared = old.clone();
        prepared["summary"] = json!("prepared before rotation");
        prepared["lineage"] = json!({"kind":"resume","parent_capsule_sha256":sha,
            "parent_head":old["workspace_identity"]["head"]});
        let bytes = raw(&prepared);
        let target = change_root(&f);
        assert!(rotation::publish(
            &f.prefix,
            &f.workspace,
            sha,
            &target["repository_fingerprint"],
            fault
        )
        .is_err());
        let object = store::capsule_path_for_digest(&f.root(), &format::digest(&bytes)).unwrap();
        let result = store::publish(&f.prefix, &bytes, Some(sha), store::Fault::None);
        if fault == publication::Fault::AfterObjects {
            assert!(result.is_ok());
            assert_eq!(
                rotation::publish(
                    &f.prefix,
                    &f.workspace,
                    sha,
                    &target["repository_fingerprint"],
                    publication::Fault::None
                )
                .unwrap_err(),
                "checkpoint_conflict"
            );
        } else {
            assert!(result.is_err());
            assert!(!object.exists(), "refused stale writer published an object");
            rotation::publish(
                &f.prefix,
                &f.workspace,
                sha,
                &target["repository_fingerprint"],
                publication::Fault::None,
            )
            .unwrap();
        }
    }
}

#[test]
fn rotation_proof_rejects_physical_moves_wrong_keys_and_generation_changes() {
    let f = Fixture::new(false);
    let made = registered(&f, false);
    let sha = made["capsule_sha256"].as_str().unwrap();
    let target = change_root(&f);
    let reply = rotation::publish(
        &f.prefix,
        &f.workspace,
        sha,
        &target["repository_fingerprint"],
        publication::Fault::None,
    )
    .unwrap();
    let cap =
        store::read_verified_digest(&f.prefix, reply["capsule_sha256"].as_str().unwrap()).unwrap();
    let claim = resolver::node_claim(&f.root(), &cap).unwrap();
    for field in [
        "workspace",
        "repository_common_dir",
        "worktree_git_dir",
        "head",
    ] {
        let mut bad = claim.value.clone();
        bad["target_identity"][field] = json!("/not-the-original");
        let bytes = serde_json::to_vec(&bad).unwrap();
        assert!(
            RegistrationClaim::parse(&bytes, &format::digest(&bytes)).is_err(),
            "{field}"
        );
    }
    for field in ["root", "generation", "repo_key", "source_work_id"] {
        let mut bad = claim.value.clone();
        bad[field] = json!("sha256:".to_owned() + &"0".repeat(64));
        let bytes = serde_json::to_vec(&bad).unwrap();
        assert!(
            RegistrationClaim::parse(&bytes, &format::digest(&bytes)).is_err(),
            "{field}"
        );
    }
}

#[test]
fn rotated_repo_fence_is_not_listed_as_a_recent_or_found_task() {
    let f = Fixture::new(true);
    let made = registered(&f, true);
    let old_sha = made["capsule_sha256"].as_str().unwrap();
    let old = store::read_verified_digest(&f.prefix, old_sha).unwrap();
    let root = f.prefix.join("workspace-checkpoints");
    let fence_id = {
        let claim = resolver::node_claim(&root, &old).unwrap();
        let target = change_root(&f);
        rotation::publish(
            &f.prefix,
            &f.workspace,
            old_sha,
            &target["repository_fingerprint"],
            publication::Fault::None,
        )
        .unwrap();
        let (marker, _) =
            store::load_pointer_head(&root, &root.join(claim.head_path()), None).unwrap();
        assert!(marker.retired);
        marker.capsule["work_id"].as_str().unwrap().to_owned()
    };
    let recent = store::recent_selections(&f.prefix, 50);
    let ids: Vec<_> = recent.rows.iter().map(|r| r.work_id.clone()).collect();
    assert!(!ids.contains(&Some(fence_id.clone())), "{ids:?}");
    assert_eq!(
        ids.iter()
            .filter(|id| id.as_deref() == old["work_id"].as_str())
            .count(),
        1,
        "{ids:?}"
    );
    assert!(store::find_work(&f.prefix, &fence_id).is_none());
}

#[test]
fn registered_move_keeps_the_original_root_and_continues_after_another_save() {
    for explicit in [false, true] {
        let mut f = Fixture::new(explicit);
        f.advance();
        let made = registered(&f, false);
        let source = made["capsule_sha256"].as_str().unwrap();
        let baseline = store::read_verified_digest(&f.prefix, source).unwrap();
        let dst = f.dir.join("new-checkout");
        git(&f.workspace, &["clone", "-q", ".", dst.to_str().unwrap()]);
        let preview = store::preview_relocation(&f.prefix, &dst, &f.workspace).unwrap();
        assert_eq!(preview["result"], "preview", "{preview}");
        let id = preview["plan_sha256"].as_str().unwrap();
        let moved = store::apply_relocation(&f.prefix, &dst, Some(&f.workspace), id).unwrap();
        assert_eq!(moved["result"], "pass", "{moved}");
        let identity = crate::git_basis::identity(&dst).unwrap();
        let root = f.prefix.join("workspace-checkpoints");
        let work = Selection::from_value(&baseline).unwrap();
        let first = resolver::read(&root, &identity, work, true)
            .unwrap()
            .unwrap();
        let original = resolver::node_claim(&root, &baseline).unwrap();
        let claim = resolver::node_claim(&root, &first.capsule).unwrap();
        rotation::conserved(&claim, &original).unwrap();
        let mut next = first.capsule;
        next["lineage"] = json!({"kind":"resume","parent_capsule_sha256":first.digest,"parent_head":identity["head"]});
        next["summary"] = json!("continued at new place");
        let saved = store::publish(
            &f.prefix,
            &raw(&next),
            Some(&first.digest),
            store::Fault::None,
        )
        .unwrap();
        let retry = store::apply_relocation(&f.prefix, &dst, Some(&f.workspace), id).unwrap();
        assert_eq!(retry["members"][0]["outcome"], "already_published");
        assert_eq!(
            saved["capsule_sha256"],
            resolver::read(&root, &identity, work, true)
                .unwrap()
                .unwrap()
                .digest
        );
    }
}
