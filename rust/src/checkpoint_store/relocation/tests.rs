use super::*;
use std::process::Command;
struct Fixture {
    prefix: PathBuf,
    source: PathBuf,
    destination: PathBuf,
    plan: String,
    source_sha: String,
}
impl Fixture {
    fn new() -> Self {
        let prefix = super::super::tests::test_prefix("m1");
        let source = prefix.join("git-source");
        let destination = prefix.join("git-destination");
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(&prefix)
                .args(args)
                .output()
                .unwrap()
                .status
                .success())
        };
        git(&["init", "-q", "git-source"]);
        git(&[
            "-C",
            "git-source",
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@local",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "source",
        ]);
        git(&["clone", "-q", "git-source", "git-destination"]);
        let mut c = super::super::tests::capsule(source.to_str().unwrap(), "old task");
        c["workspace_identity"] = crate::git_basis::identity(&source).unwrap();
        let made = publish(&prefix, &serde_json::to_vec(&c).unwrap(), None, Fault::None).unwrap();
        let source_sha = made["capsule_sha256"].as_str().unwrap().to_string();
        let preview = preview_relocation(&prefix, &destination, &source).unwrap();
        assert_eq!(preview["result"], "preview", "{preview}");
        Self {
            prefix,
            source,
            destination,
            plan: preview["plan_sha256"].as_str().unwrap().into(),
            source_sha,
        }
    }
    fn run(&self, cut: Cut) -> Result<Value, String> {
        apply(
            &self.prefix,
            &self.destination,
            Some(&self.source),
            &self.plan,
            cut,
        )
    }
    fn selected(&self, place: &Path) -> Option<PointerRecord> {
        let id = crate::git_basis::identity(place).unwrap();
        let root = self.prefix.join("workspace-checkpoints");
        load_optional_pointer(
            &root,
            &slot(&root, &id, Selection::Default, false, false).unwrap(),
        )
        .unwrap()
    }
    fn write_other(&self) {
        let mut c =
            super::super::tests::capsule(self.destination.to_str().unwrap(), "unrelated work");
        c["workspace_identity"] = crate::git_basis::identity(&self.destination).unwrap();
        publish(
            &self.prefix,
            &serde_json::to_vec(&c).unwrap(),
            None,
            Fault::None,
        )
        .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.prefix).unwrap()
    }
}
#[test]
fn preview_skips_a_whole_group_with_a_private_commit_in_a_complete_clone() {
    let f = Fixture::new();
    let fork = f.prefix.join("other-clone");
    assert!(Command::new("git")
        .arg("clone")
        .arg("-q")
        .arg(&f.source)
        .arg(&fork)
        .status()
        .unwrap()
        .success());
    let mut cap =
        super::super::tests::capsule(fork.to_str().unwrap(), "other task at shared commit");
    cap["workspace_identity"] = crate::git_basis::identity(&fork).unwrap();
    publish(
        &f.prefix,
        &serde_json::to_vec(&cap).unwrap(),
        None,
        Fault::None,
    )
    .unwrap();
    assert!(Command::new("git")
        .current_dir(&fork)
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@local",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "private"
        ])
        .status()
        .unwrap()
        .success());
    cap["workspace_identity"] = crate::git_basis::identity(&fork).unwrap();
    cap["work_id"] = json!(format!("work-{}", "a".repeat(32)));
    publish_created_task(&f.prefix, &serde_json::to_vec(&cap).unwrap()).unwrap();
    let selected = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    assert_eq!(selected["plan_sha256"], f.plan);
    let excluded = preview_relocation(&f.prefix, &f.destination, &fork).unwrap();
    assert_eq!(excluded["reason"], "relocation_source_not_found");
    assert!(Command::new("git")
        .current_dir(&f.destination)
        .args(["config", "remote.origin.promisor", "true"])
        .status()
        .unwrap()
        .success());
    assert_eq!(
        preview_relocation(&f.prefix, &f.destination, &f.source).unwrap()["plan_sha256"],
        f.plan
    );
    let refused = preview_relocation(&f.prefix, &f.destination, &fork).unwrap();
    assert_eq!(refused["reason"], "repository_history_unverifiable");
    assert_eq!(refused["unverifiable_sources"], json!([fork]));
    assert_eq!(f.run(Cut::None).unwrap()["result"], "pass");
}

#[test]
fn named_relocation_skips_other_broken_sources_in_preview_and_apply() {
    for moved in [false, true] {
        let f = Fixture::new();
        let mut broken = Vec::new();
        for name in ["broken-a", "broken-b"] {
            let other = f.prefix.join(name);
            assert!(Command::new("git")
                .args(["clone", "-q"])
                .arg(&f.source)
                .arg(&other)
                .status()
                .unwrap()
                .success());
            let mut cap = super::super::tests::capsule(other.to_str().unwrap(), name);
            cap["workspace_identity"] = crate::git_basis::identity(&other).unwrap();
            publish(
                &f.prefix,
                &serde_json::to_vec(&cap).unwrap(),
                None,
                Fault::None,
            )
            .unwrap();
            fs::rename(other.join(".git"), other.join("old-git")).unwrap();
            fs::write(other.join(".git"), "gitdir: missing\n").unwrap();
            let refused = preview_relocation(&f.prefix, &f.destination, &other).unwrap();
            assert_eq!(refused["unverifiable_sources"], json!([other]));
            broken.push(other);
        }
        if moved {
            fs::rename(&f.source, f.prefix.join("moved")).unwrap();
        }
        let unnamed = super::super::migrate_identity(&f.prefix, &f.destination, false).unwrap();
        assert_eq!(unnamed["reason"], "repository_history_unverifiable");
        assert_eq!(unnamed["unverifiable_sources"], json!(broken));
        assert!(unnamed["next"].as_str().unwrap().contains("--from"));
        let named = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
        assert_eq!(named["result"], "preview");
        assert_eq!(named["plan"]["source_live"], !moved);
        let applied = apply_relocation(
            &f.prefix,
            &f.destination,
            Some(&f.source),
            named["plan_sha256"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(applied["result"], "pass");
    }
}

#[test]
fn named_workspace_with_two_proven_identities_stays_ambiguous() {
    let f = Fixture::new();
    fs::rename(&f.source, f.prefix.join("earlier")).unwrap();
    assert!(Command::new("git")
        .args(["clone", "-q", "--separate-git-dir"])
        .arg(f.prefix.join("replacement.git"))
        .arg(f.prefix.join("earlier"))
        .arg(&f.source)
        .status()
        .unwrap()
        .success());
    let mut cap = super::super::tests::capsule(f.source.to_str().unwrap(), "task in replacement");
    cap["workspace_identity"] = crate::git_basis::identity(&f.source).unwrap();
    cap["work_id"] = json!(format!("work-{}", "b".repeat(32)));
    publish_created_task(&f.prefix, &serde_json::to_vec(&cap).unwrap()).unwrap();
    let refused = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    assert_eq!(
        refused["reason"], "workspace_identity_ambiguous",
        "{refused}"
    );
}

#[test]
fn interrupted_member_resumes_at_each_durable_pointer() {
    for cut in [Cut::AfterStage, Cut::AfterSeal, Cut::AfterPublish] {
        let f = Fixture::new();
        assert_eq!(f.run(cut).unwrap_err(), "relocation_interrupted");
        let src = f.selected(&f.source).unwrap();
        let dst = f.selected(&f.destination);
        assert!(!(!src.retired && dst.is_some()));
        assert_eq!(f.run(Cut::None).unwrap()["result"], "pass");
        assert_eq!(
            f.run(Cut::None).unwrap()["members"][0]["outcome"],
            "already_published"
        );
    }
}
#[test]
fn fresh_at_source_needs_publication_even_if_the_prepared_pointer_disappears() {
    for (missing, occupied) in [(false, false), (true, false), (true, true)] {
        let f = Fixture::new();
        assert_eq!(f.run(Cut::AfterSeal).unwrap_err(), "relocation_interrupted");
        let root = f.prefix.join("workspace-checkpoints");
        let id = crate::git_basis::identity(&f.source).unwrap();
        let src = slot(&root, &id, Selection::Default, false, false).unwrap();
        fs::write(
            f.prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        let record = f.selected(&f.source).unwrap();
        if missing {
            let dst = slot(
                &root,
                &crate::git_basis::identity(&f.destination).unwrap(),
                Selection::Default,
                false,
                false,
            )
            .unwrap();
            fs::remove_file(pending_path(&dst, &f.plan, &f.source_sha).unwrap()).unwrap();
        }
        if occupied {
            f.write_other();
        }
        let error = crate::checkpoint_prepare::fresh_after_registration(
            &f.prefix,
            &f.source,
            "2026-11-27T00:00:00Z",
        )
        .unwrap_err();
        let advice: Value = serde_json::from_str(
            error
                .strip_prefix("relocation_publication_unverifiable:")
                .unwrap(),
        )
        .unwrap();
        let action = if missing {
            "manual_review"
        } else {
            "retry_plan"
        };
        assert_eq!(advice["recovery_action"], action);
        assert_eq!(advice["destination"], f.destination.to_str().unwrap());
        assert_eq!(advice["plan_sha256"], f.plan);
        for site in [&f.source, &f.destination] {
            let target = crate::git_basis::fingerprint_candidates(site).unwrap().0;
            let rows = management::incomplete_relocations(&root, &target).unwrap();
            if occupied {
                assert!(rows.is_empty());
            } else {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["recovery_action"], action);
            }
        }
        assert_eq!(f.selected(&f.source).unwrap().raw, record.raw);
        assert!(!src
            .with_file_name(format!("rotated-{}.json", &record.digest[7..19]))
            .exists());
    }
}

#[test]
fn explicit_fresh_after_publish_is_independent_and_replay_keeps_both_heads() {
    let f = Fixture::new();
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
    )
    .unwrap();
    crate::session_sqlite::ensure_file_store(&f.prefix).unwrap();
    assert_eq!(
        f.run(Cut::AfterPublish).unwrap_err(),
        "relocation_interrupted"
    );
    let moved = f.selected(&f.destination).unwrap();
    crate::checkpoint_prepare::fresh_after_registration(
        &f.prefix,
        &f.source,
        "2026-11-27T00:00:00Z",
    )
    .unwrap();
    let local = f.selected(&f.source).unwrap();
    assert_eq!(local.capsule["lineage"]["kind"], "independent");
    assert!(local.capsule["lineage"]["parent_capsule_sha256"].is_null());
    assert_eq!(
        f.run(Cut::None).unwrap()["members"][0]["outcome"],
        "already_published"
    );
    assert_eq!(f.selected(&f.destination).unwrap().raw, moved.raw);
    assert_eq!(f.selected(&f.source).unwrap().raw, local.raw);
}

#[test]
fn occupied_after_seal_restores_only_the_verified_member() {
    let f = Fixture::new();
    assert_eq!(f.run(Cut::AfterSeal).unwrap_err(), "relocation_interrupted");
    let original = read_verified_digest(&f.prefix, &f.source_sha).unwrap();
    let scope = capsule_scope(&original).unwrap();
    let old_slot =
        scope_pointer_path(&f.prefix.join("workspace-checkpoints"), &scope, false).unwrap();
    let archive = old_slot.with_file_name(format!("rotated-{}.json", &f.source_sha[7..19]));
    let archive_bytes =
        pointer_bytes(&f.prefix.join("workspace-checkpoints"), &f.source_sha).unwrap();
    fs::write(&archive, &archive_bytes).unwrap();
    let mut next = original.clone();
    next["lineage"] = json!({"kind":"resume","parent_capsule_sha256":f.source_sha,"parent_head":original["workspace_identity"]["head"]});
    next["summary"] = json!("save prepared at the old location");
    let prepared = serde_json::to_vec(&next).unwrap();
    assert!(publish(&f.prefix, &prepared, Some(&f.source_sha), Fault::None).is_err());
    f.write_other();
    let before = f.selected(&f.destination).unwrap().raw;
    let result = f.run(Cut::None).unwrap();
    assert_eq!(result["members"][0]["outcome"], "source_restored");
    let restored = f.selected(&f.source).unwrap();
    assert_eq!(restored.digest, f.source_sha);
    assert_eq!(
        restored.capsule["fields"]["objective"],
        original["fields"]["objective"]
    );
    let written = publish(&f.prefix, &prepared, Some(&f.source_sha), Fault::None).unwrap();
    assert_eq!(
        f.selected(&f.source).unwrap().digest,
        written["capsule_sha256"]
    );
    assert_eq!(before, f.selected(&f.destination).unwrap().raw);
    assert_eq!(fs::read(archive).unwrap(), archive_bytes);
}
#[test]
fn source_advance_after_staging_retires_only_its_own_prepared_pointer() {
    let f = Fixture::new();
    assert_eq!(
        f.run(Cut::AfterStage).unwrap_err(),
        "relocation_interrupted"
    );
    let root = f.prefix.join("workspace-checkpoints");
    let old = f.selected(&f.source).unwrap();
    let mut next = old.capsule.clone();
    next["summary"] = json!("source advanced");
    next["lineage"] = json!({"kind":"resume", "parent_head":old.capsule["workspace_identity"]["head"],"parent_capsule_sha256":old.digest});
    let saved = publish(
        &f.prefix,
        &serde_json::to_vec(&next).unwrap(),
        Some(&old.digest),
        Fault::None,
    )
    .unwrap();
    let target = crate::git_basis::fingerprint_candidates(&f.destination)
        .unwrap()
        .0;
    let dst = slot(&root, &target, Selection::Default, false, false).unwrap();
    let staged = pending_path(&dst, &f.plan, &f.source_sha).unwrap();
    assert!(staged.exists());
    assert_eq!(
        f.run(Cut::None).unwrap()["members"][0]["outcome"],
        "source_changed"
    );
    assert!(!staged.exists());
    assert!(management::incomplete_relocations(&root, &target)
        .unwrap()
        .is_empty());
    assert!(f.selected(&f.destination).is_none());
    assert_eq!(
        f.selected(&f.source).unwrap().digest,
        saved["capsule_sha256"]
    );
}

#[test]
fn other_member_advances_after_interruption_and_keeps_its_save() {
    let mut f = Fixture::new();
    let mut named = read_verified_digest(&f.prefix, &f.source_sha).unwrap();
    named["work_id"] = json!(format!("work-{}", "1".repeat(32)));
    let first = publish_created_task(&f.prefix, &serde_json::to_vec(&named).unwrap()).unwrap();
    let sha = first["capsule_sha256"].as_str().unwrap();
    let preview = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    assert_eq!(preview["plan"]["members"].as_array().unwrap().len(), 2);
    f.plan = preview["plan_sha256"].as_str().unwrap().into();
    assert_eq!(f.run(Cut::AfterSeal).unwrap_err(), "relocation_interrupted");
    named["summary"] = json!("new work at source");
    named["lineage"] = json!({"kind":"resume","parent_capsule_sha256":sha,"parent_head":named["workspace_identity"]["head"]});
    let advanced = publish(
        &f.prefix,
        &serde_json::to_vec(&named).unwrap(),
        Some(sha),
        Fault::None,
    )
    .unwrap();
    let result = f.run(Cut::None).unwrap();
    assert_eq!(result["result"], "partial");
    assert_eq!(result["members"][1]["outcome"], "source_changed");
    let fresh = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    let members = fresh["plan"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["source_head"], advanced["capsule_sha256"]);
    let target = crate::git_basis::fingerprint_candidates(&f.destination)
        .unwrap()
        .0;
    let pending =
        management::incomplete_relocations(&f.prefix.join("workspace-checkpoints"), &target)
            .unwrap();
    assert!(pending.is_empty());
}

#[test]
fn altered_or_missing_prepared_pointer_cannot_restore_a_source() {
    for remove in [false, true] {
        let f = Fixture::new();
        assert_eq!(f.run(Cut::AfterSeal).unwrap_err(), "relocation_interrupted");
        let root = f.prefix.join("workspace-checkpoints");
        let identity = crate::git_basis::identity(&f.destination).unwrap();
        let dest = slot(&root, &identity, Selection::Default, false, false).unwrap();
        let pending = pending_path(&dest, &f.plan, &f.source_sha).unwrap();
        if remove {
            fs::remove_file(pending).unwrap()
        } else {
            fs::write(pending, b"other pointer").unwrap()
        }
        f.write_other();
        let before = f.selected(&f.destination).unwrap().raw;
        let rows = management::incomplete_relocations(
            &root,
            &crate::git_basis::fingerprint_candidates(&f.destination)
                .unwrap()
                .0,
        )
        .unwrap();
        if remove {
            assert!(rows.is_empty());
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["recovery_action"], "prepared_pointer_mismatch");
        }
        let result = f.run(Cut::None).unwrap();
        assert_eq!(result["result"], "failed");
        assert_eq!(
            result["members"][0]["outcome"],
            if remove {
                "publication_unverifiable"
            } else {
                "prepared_pointer_mismatch"
            }
        );
        assert!(f.selected(&f.source).unwrap().retired);
        assert_eq!(before, f.selected(&f.destination).unwrap().raw);
    }
}

#[test]
fn replaced_published_work_never_reopens_its_source() {
    let f = Fixture::new();
    assert_eq!(
        f.run(Cut::AfterPublish).unwrap_err(),
        "relocation_interrupted"
    );
    let selected = f.selected(&f.destination).unwrap();
    let mut closed = selected.capsule.clone();
    closed["lineage"] = json!({"kind":"resume","parent_capsule_sha256":selected.digest,"parent_head":closed["workspace_identity"]["head"]});
    closed["closed"] = json!({"head":closed["workspace_identity"]["head"],"carry_over":true});
    let made = publish(
        &f.prefix,
        &serde_json::to_vec(&closed).unwrap(),
        Some(&selected.digest),
        Fault::None,
    )
    .unwrap();
    let mut other = super::super::tests::capsule(f.destination.to_str().unwrap(), "replacement");
    other["workspace_identity"] = crate::git_basis::identity(&f.destination).unwrap();
    publish_new_work(
        &f.prefix,
        &serde_json::to_vec(&other).unwrap(),
        made["capsule_sha256"].as_str().unwrap(),
        Fault::None,
    )
    .unwrap();
    let before = f.selected(&f.destination).unwrap().raw;
    assert_eq!(
        f.run(Cut::None).unwrap()["members"][0]["outcome"],
        "publication_unverifiable"
    );
    let root = f.prefix.join("workspace-checkpoints");
    let target = crate::git_basis::fingerprint_candidates(&f.destination)
        .unwrap()
        .0;
    let rows = management::incomplete_relocations(&root, &target).unwrap();
    assert!(rows.is_empty());
    assert!(f.selected(&f.source).unwrap().retired);
    assert_eq!(f.selected(&f.destination).unwrap().raw, before);
}

#[test]
fn registered_conflict_restores_its_original_address_only_with_unconsumed_pointer() {
    let mut f = Fixture::new();
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
    )
    .unwrap();
    crate::session_sqlite::ensure_file_store(&f.prefix).unwrap();
    let root = f.prefix.join("workspace-checkpoints");
    let source_identity = crate::git_basis::identity(&f.source).unwrap();
    let target_identity = crate::git_basis::identity(&f.destination).unwrap();
    let mut named = super::super::tests::capsule(f.source.to_str().unwrap(), "registered");
    named["workspace_identity"] = source_identity.clone();
    named["work_id"] = json!(format!("work-{}", "7".repeat(32)));
    let made = repo_task::source::create(&f.prefix, &serde_json::to_vec(&named).unwrap())
        .unwrap()
        .0;
    let preview = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    f.plan = preview["plan_sha256"].as_str().unwrap().into();
    assert_eq!(
        f.run(Cut::AfterPublish).unwrap_err(),
        "relocation_interrupted"
    );
    let file = plan_file(&root, &f.plan, false).unwrap();
    let plan = &preview["plan"];
    let member = &plan["members"][1];
    {
        let _lock = acquire_selection_lock(&root).unwrap();
        assert_eq!(
            move_member(&root, plan, &f.plan, member, &file, Cut::AfterSeal).unwrap_err(),
            "relocation_interrupted"
        );
    }
    named["workspace_identity"] = target_identity.clone();
    named["summary"] = json!("other registered task");
    let other = repo_task::source::create(&f.prefix, &serde_json::to_vec(&named).unwrap())
        .unwrap()
        .0;
    let work = Selection::from_value(&named).unwrap();
    let retry = f.run(Cut::None).unwrap();
    assert_eq!(retry["members"][1]["outcome"], "source_restored", "{retry}");
    assert_eq!(
        repo_task::resolver::read(&root, &source_identity, work, true)
            .unwrap()
            .unwrap()
            .digest,
        made["capsule_sha256"]
    );
    assert_eq!(
        repo_task::resolver::read(&root, &target_identity, work, true)
            .unwrap()
            .unwrap()
            .digest,
        other["capsule_sha256"]
    );
}

fn file_snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn visit(path: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for item in fs::read_dir(path).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                visit(&path, out)
            } else {
                out.insert(path.clone(), fs::read(path).unwrap());
            }
        }
    }
    let mut files = Default::default();
    visit(root, &mut files);
    files
}

#[test]
fn changed_basis_settles_only_receipted_members_without_writing() {
    let mut f = Fixture::new();
    let root = f.prefix.join("workspace-checkpoints");
    let mut cap = read_verified_digest(&f.prefix, &f.source_sha).unwrap();
    cap["work_id"] = json!(format!("work-{}", "1".repeat(32)));
    publish_created_task(&f.prefix, &serde_json::to_vec(&cap).unwrap()).unwrap();
    let preview = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    f.plan = preview["plan_sha256"].as_str().unwrap().into();
    assert_eq!(
        f.run(Cut::AfterPublish).unwrap_err(),
        "relocation_interrupted"
    );
    let file = plan_file(&root, &f.plan, false).unwrap();
    let members = &preview["plan"]["members"];
    assert_eq!(
        move_member(
            &root,
            &preview["plan"],
            &f.plan,
            &members[0],
            &file,
            Cut::None
        )
        .unwrap(),
        "already_published"
    );
    assert!(!receipt::path(&file, &members[1]).unwrap().exists());
    fs::rename(&f.source, f.prefix.join("previous-workspace")).unwrap();
    let before = file_snapshot(&root);
    let reply = f.run(Cut::None).unwrap();
    assert_eq!(reply["result"], "partial");
    assert_eq!(reply["completed"], 1);
    assert_eq!(reply["members"][0]["outcome"], "already_published");
    assert_eq!(reply["members"][1]["reason"], "relocation_plan_mismatch");
    assert_eq!(file_snapshot(&root), before);
}

#[test]
fn published_member_retry_checks_the_destination_identity_across_git_changes() {
    let f = Fixture::new();
    assert_eq!(f.run(Cut::None).unwrap()["completed"], 1);
    let root = f.prefix.join("workspace-checkpoints");
    let before = file_snapshot(&root);
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&f.destination)
            .args(["-c", "user.name=T", "-c", "user.email=t@local"])
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    let assert_read_only = || {
        let reply = f.run(Cut::None).unwrap();
        assert_eq!(reply["members"][0]["outcome"], "already_published");
        assert_eq!(file_snapshot(&root), before);
    };
    git(&["checkout", "-qb", "sibling"]);
    assert_read_only();
    fs::write(f.destination.join("changes"), b"untracked").unwrap();
    assert_read_only();
    git(&["add", "changes"]);
    assert_read_only();
    git(&["commit", "-qm", "advance"]);
    assert_read_only();
    git(&["checkout", "-q", "HEAD~1"]);
    assert_read_only();
    git(&["checkout", "-q", "--orphan", "unrelated"]);
    git(&["commit", "-qm", "independent root", "--allow-empty"]);
    assert_eq!(f.run(Cut::None).unwrap_err(), "relocation_plan_mismatch");
    assert_eq!(file_snapshot(&root), before);
}

#[test]
fn member_persistence_error_stops_new_writes_but_counts_verified_members() {
    let mut f = Fixture::new();
    let root = f.prefix.join("workspace-checkpoints");
    let mut cap = read_verified_digest(&f.prefix, &f.source_sha).unwrap();
    cap["work_id"] = json!(format!("work-{}", "2".repeat(32)));
    publish_created_task(&f.prefix, &serde_json::to_vec(&cap).unwrap()).unwrap();
    let preview = preview_relocation(&f.prefix, &f.destination, &f.source).unwrap();
    f.plan = preview["plan_sha256"].as_str().unwrap().into();
    assert_eq!(
        f.run(Cut::AfterStage).unwrap_err(),
        "relocation_interrupted"
    );
    let plan = &preview["plan"];
    let dst = slot(
        &root,
        &plan["destination"],
        Selection::Default,
        false,
        false,
    )
    .unwrap();
    let staged = pending_path(&dst, &f.plan, &f.source_sha).unwrap();
    let pointer = checkpoint_format::parse_exact(&fs::read(staged).unwrap()).unwrap();
    let object =
        capsule_path_for_digest(&root, pointer["capsule_sha256"].as_str().unwrap()).unwrap();
    let original = fs::read(&object).unwrap();
    fs::write(&object, b"conflict").unwrap();
    let before = file_snapshot(&root);
    let reply = f.run(Cut::None).unwrap();
    assert_eq!(
        reply["members"][0]["reason"],
        "task_registration_preservation_conflict"
    );
    assert_eq!(reply["members"][1]["outcome"], "not_attempted_after_error");
    assert_eq!(reply["completed"], 0);
    assert_eq!(file_snapshot(&root), before);

    fs::write(object, original).unwrap();
    assert_eq!(f.run(Cut::None).unwrap()["completed"], 2);
    let file = plan_file(&root, &f.plan, false).unwrap();
    fs::write(receipt::path(&file, &plan["members"][0]).unwrap(), b"{").unwrap();
    let before = file_snapshot(&root);
    let reply = f.run(Cut::None).unwrap();
    assert_eq!(reply["members"][0]["reason"], "relocation_receipt_invalid");
    assert_eq!(reply["members"][1]["outcome"], "already_published");
    assert_eq!(reply["completed"], 1);
    assert_eq!(file_snapshot(&root), before);
}

#[test]
fn receipt_and_prepared_pointer_preserve_both_tasks_and_both_files() {
    for fresh in [false, true] {
        let f = Fixture::new();
        let root = f.prefix.join("workspace-checkpoints");
        assert_eq!(f.run(Cut::None).unwrap()["result"], "pass");
        let file = plan_file(&root, &f.plan, false).unwrap();
        let plan = read_plan(&root, &f.plan, MAX_CAPSULE_BYTES).unwrap().0;
        let member = &plan["members"][0];
        let dst = slot(
            &root,
            &plan["destination"],
            Selection::Default,
            false,
            false,
        )
        .unwrap();
        let staged = pending_path(&dst, &f.plan, &f.source_sha).unwrap();
        if fresh {
            fs::write(
                f.prefix.join("owner"),
                "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
            )
            .unwrap();
            crate::checkpoint_prepare::fresh_after_registration(
                &f.prefix,
                &f.source,
                "2026-11-27T00:00:00Z",
            )
            .unwrap();
        }
        fs::copy(&dst, &staged).unwrap();
        let before = file_snapshot(&root);
        let reply = f.run(Cut::None).unwrap();
        assert_eq!(reply["completed"], 0);
        assert_eq!(
            reply["members"][0]["reason"],
            "relocation_receipt_pending_conflict"
        );
        assert_eq!(file_snapshot(&root), before);
        fs::remove_file(&staged).unwrap();
        let receipt = receipt::path(&file, member).unwrap();
        fs::write(&receipt, b"{").unwrap();
        let before = file_snapshot(&root);
        assert_eq!(
            f.run(Cut::None).unwrap()["members"][0]["reason"],
            "relocation_receipt_invalid"
        );
        let rows = management::incomplete_relocations(&root, &plan["destination"]).unwrap();
        assert_eq!(
            rows[0]["unconfirmed_members"][0]["source_head"],
            f.source_sha
        );
        assert_eq!(file_snapshot(&root), before);
    }
}

#[test]
fn missing_receipt_requires_a_complete_bounded_chain_to_backfill() {
    let f = Fixture::new();
    let root = f.prefix.join("workspace-checkpoints");
    assert_eq!(
        f.run(Cut::AfterPublish).unwrap_err(),
        "relocation_interrupted"
    );
    let file = plan_file(&root, &f.plan, false).unwrap();
    let plan = read_plan(&root, &f.plan, MAX_CAPSULE_BYTES).unwrap().0;
    let receipt = receipt::path(&file, &plan["members"][0]).unwrap();
    let child = f.selected(&f.destination).unwrap().digest;
    for _ in 0..12 {
        let current = f.selected(&f.destination).unwrap();
        let mut next = current.capsule;
        next["lineage"] = json!({"kind":"resume","parent_capsule_sha256":current.digest,"parent_head":next["workspace_identity"]["head"]});
        publish(
            &f.prefix,
            &serde_json::to_vec(&next).unwrap(),
            Some(&current.digest),
            Fault::None,
        )
        .unwrap();
    }
    for (nodes, bytes) in [(8, u64::MAX), (16, 64)] {
        assert!(destination_publication(
            &f.prefix,
            f.selected(&f.destination),
            &f.source_sha,
            &child,
            nodes,
            bytes
        )
        .is_err());
        assert!(!receipt.exists());
    }
    assert_eq!(
        destination_publication(
            &f.prefix,
            f.selected(&f.destination),
            &f.source_sha,
            &child,
            16,
            u64::MAX
        )
        .unwrap(),
        DestinationPublication::Published
    );
    assert_eq!(
        f.run(Cut::None).unwrap()["members"][0]["outcome"],
        "already_published"
    );
    assert!(receipt.is_file());
}
