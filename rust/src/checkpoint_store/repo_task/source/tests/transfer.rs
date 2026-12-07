use super::*;

struct Exported {
    fixture: Fixture,
    head: String,
    cap: Value,
    capsules: BTreeMap<String, Vec<u8>>,
    proofs: BTreeMap<String, Vec<u8>>,
}

impl Exported {
    fn new(explicit: bool, created: bool) -> Self {
        let f = Fixture::new(explicit);
        let reply = if created {
            let mut cap = f.caps[0].clone();
            cap["work_id"] = json!(format!("work-{}", "b".repeat(32)));
            create(&f.prefix, &raw(&cap)).unwrap().0
        } else {
            f.read().unwrap().publish(publication::Fault::None).unwrap()
        };
        let head = reply["capsule_sha256"].as_str().unwrap().to_owned();
        let chain =
            store::query_read::read_task_closure_within(&f.prefix, &head, 64, 64, 1 << 20).unwrap();
        let capsules: BTreeMap<_, _> = chain
            .primary
            .nodes
            .iter()
            .chain(&chain.dependencies)
            .map(|(sha, _)| {
                (
                    sha.clone(),
                    store::read_verified_raw(&f.prefix, sha).unwrap(),
                )
            })
            .collect();
        let strings = capsules
            .iter()
            .map(|(sha, raw)| (sha.clone(), String::from_utf8(raw.clone()).unwrap()))
            .collect();
        let proofs = store::registration_proofs_for_transfer(&f.prefix, &strings, 1 << 20).unwrap();
        let cap = store::read_verified_digest(&f.prefix, &head).unwrap();
        Self {
            fixture: f,
            head,
            cap,
            capsules,
            proofs,
        }
    }
    fn receiver(&self) -> PathBuf {
        let p = self.fixture.dir.join("receiver");
        store::ensure_private_dir(&p).unwrap();
        fs::write(
            p.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        crate::session_sqlite::ensure_file_store(&p).unwrap();
        store::ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        p
    }
    fn import(&self, p: &Path) -> Result<(), String> {
        store::import_capsules_with_proofs(p, &self.capsules, &self.head, &self.proofs)
    }
}

#[test]
fn imported_proofs_read_history_but_never_authorize_a_repository_head() {
    for (explicit, created) in [(false, false), (true, false), (true, true)] {
        let x = Exported::new(explicit, created);
        let p = x.receiver();
        x.import(&p).unwrap();
        x.import(&p).unwrap();
        assert_eq!(store::read_verified_digest(&p, &x.head).unwrap(), x.cap);
        assert!(store::read_task_chain(&p, &x.head, 64).is_ok());
        let root = p.join("workspace-checkpoints");
        let sha = x.cap["task_address"]["proof_sha256"].as_str().unwrap();
        assert!(super::super::super::address::read_claim(&root, sha, &mut (1 << 20)).is_err());
        let claim =
            super::super::super::address::read_history_claim(&root, sha, &mut (1 << 20)).unwrap();
        assert!(!root.join("registration-proofs").exists());
        let path = root.join(claim.head_path());
        store::ensure_private_dir(&root.join("repo-selections")).unwrap();
        for dir in [
            path.parent().unwrap().parent().unwrap().parent().unwrap(),
            path.parent().unwrap().parent().unwrap(),
            path.parent().unwrap(),
        ] {
            store::ensure_private_dir(dir).unwrap();
        }
        store::write_exclusive(&path, &store::pointer_bytes(&root, &x.head).unwrap()).unwrap();
        let work = Selection::from_value(&x.cap).unwrap();
        assert!(super::super::super::resolver::read(
            &root,
            &x.cap["workspace_identity"],
            work,
            true
        )
        .is_err());
        assert!(
            super::super::super::resolver::navigation_head(&root, &path, &mut (1 << 20)).is_err()
        );
        assert!(store::management::query(
            &p,
            json!({"operation":"selections"}).as_object().unwrap()
        )
        .is_err());
        assert!(store::publish(&p, &raw(&x.cap), Some(&x.head), store::Fault::None).is_err());
    }
}

#[test]
fn bad_import_proof_set_rejects_before_objects_are_written() {
    let x = Exported::new(true, false);
    let p = x.receiver();
    let before = inventory(&p.join("workspace-checkpoints"));
    for variant in 0..3 {
        let mut proofs = x.proofs.clone();
        let sha = proofs.keys().next().unwrap().clone();
        match variant {
            0 => {
                proofs.clear();
            }
            1 => {
                proofs.get_mut(&sha).unwrap().push(b' ');
            }
            _ => {
                proofs.insert(format!("sha256:{}", "0".repeat(64)), b"{}".to_vec());
            }
        }
        let error =
            store::import_capsules_with_proofs(&p, &x.capsules, &x.head, &proofs).unwrap_err();
        assert_eq!(
            error,
            [
                "transfer_proof_missing",
                "task_registration_digest_mismatch",
                "transfer_proof_outside_selection"
            ][variant]
        );
        assert_eq!(inventory(&p.join("workspace-checkpoints")), before);
    }
}

#[test]
fn corrupted_or_symlinked_local_proof_never_falls_back_to_import() {
    let x = Exported::new(true, false);
    let p = x.receiver();
    x.import(&p).unwrap();
    let root = p.join("workspace-checkpoints");
    let sha = x.proofs.keys().next().unwrap();
    let dir = root.join("registration-proofs/v1").join(&sha[7..]);
    for d in [
        root.join("registration-proofs"),
        root.join("registration-proofs/v1"),
        dir.clone(),
    ] {
        store::ensure_private_dir(&d).unwrap();
    }
    let path = dir.join("proof.json");
    store::write_exclusive(&path, b"{}").unwrap();
    assert!(store::read_verified_digest(&p, &x.head).is_err());
    fs::remove_file(&path).unwrap();
    symlink(
        root.join("imported-registration-proofs/v1")
            .join(&sha[7..])
            .join("proof.json"),
        &path,
    )
    .unwrap();
    assert!(store::read_verified_digest(&p, &x.head).is_err());
}

#[test]
fn adopted_history_is_local_and_can_be_registered_again() {
    for (explicit, created) in [(false, false), (true, false), (true, true)] {
        let x = Exported::new(explicit, created);
        let p = x.receiver();
        x.import(&p).unwrap();
        let workspace = x.fixture.dir.join("adopting-work");
        let out = Command::new("git")
            .args(["clone", "-q", "--no-hardlinks"])
            .arg(&x.fixture.workspace)
            .arg(&workspace)
            .output()
            .unwrap();
        assert!(out.status.success());
        let mut cap = x.cap.clone();
        cap.as_object_mut().unwrap().remove("task_address");
        cap["workspace_identity"] = crate::git_basis::identity(&workspace).unwrap();
        cap["lineage"] = json!({"kind":"adopt","parent_capsule_sha256":x.head,"parent_head":x.cap["workspace_identity"]["head"]});
        let adopted = raw(&cap);
        let digest = checkpoint_format::digest(&adopted);
        store::publish_created_task(&p, &adopted).unwrap();
        let chain = store::read_task_chain(&p, &digest, 64).unwrap();
        assert_eq!(chain.len(), 1);
        let work = cap["work_id"].as_str().unwrap();
        let inspection = SourceInspection::read(&p, &workspace, Some(work), work, &digest).unwrap();
        let reply = inspection.publish(publication::Fault::None).unwrap();
        let chain =
            store::read_task_chain(&p, reply["capsule_sha256"].as_str().unwrap(), 64).unwrap();
        assert_eq!(chain.len(), 2);
        let members = super::super::super::membership::Members::from_chain(
            &p,
            &chain,
            &cap["workspace_identity"],
        )
        .unwrap()
        .unwrap();
        assert!(members.contains(workspace.to_str().unwrap()));
        assert!(!members.contains(x.fixture.workspace.to_str().unwrap()));
        assert_eq!(
            super::super::super::membership::view_agrees(&p, &chain, &cap["workspace_identity"]),
            chain.len()
        );
        let inventory = store::management::query(
            &p,
            json!({"operation":"inventory","scope":"capsules"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(inventory["result"], "pass");
    }
}

#[test]
fn interrupted_import_is_unselected_retryable_and_archive_keeps_proof_validation() {
    let x = Exported::new(true, false);
    let p = x.receiver();
    let root = p.join("workspace-checkpoints");
    // Fail after proof persistence, before a capsule directory can be created.
    let blocked = root.join(&x.capsules.keys().next().unwrap()[7..]);
    store::write_exclusive(&blocked, b"blocked fixture").unwrap();
    assert!(x.import(&p).is_err());
    assert!(root.join("imported-registration-proofs").is_dir());
    assert!(!root.join("repo-selections").exists());
    assert!(!root.join("selections").exists());
    fs::remove_file(blocked).unwrap();
    x.import(&p).unwrap();
    x.import(&p).unwrap();
    assert_eq!(store::read_verified_digest(&p, &x.head).unwrap(), x.cap);
    store::ensure_private_dir(&root.join("archive")).unwrap();
    for digest in x.capsules.keys() {
        fs::rename(
            root.join(&digest[7..]),
            root.join("archive").join(&digest[7..]),
        )
        .unwrap();
    }
    assert_eq!(store::read_verified_digest(&p, &x.head).unwrap(), x.cap);
    let request = json!({"operation":"inventory","scope":"full"});
    assert_eq!(
        store::management::query(&p, request.as_object().unwrap()).unwrap()["result"],
        "pass"
    );
    let sha = x.proofs.keys().next().unwrap();
    let proof = root
        .join("imported-registration-proofs/v1")
        .join(&sha[7..])
        .join("proof.json");
    fs::write(&proof, b"{}").unwrap();
    assert!(store::read_verified_digest(&p, &x.head).is_err());
    assert!(store::management::query(&p, request.as_object().unwrap()).is_err());
}

fn live_heads(p: &Path, work: &str) -> usize {
    let root = p.join("workspace-checkpoints");
    let mut n = 0;
    for dir in ["selections/v1", "repo-selections/v1"] {
        let base = root.join(dir);
        if !base.exists() {
            continue;
        }
        for path in walk_active(&base) {
            let (record, _) = store::load_pointer_head(&root, &path, None).unwrap();
            if !record.retired && record.capsule["work_id"] == work {
                n += 1;
            }
        }
    }
    n
}

fn walk_active(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk_active(&path));
        } else if path.file_name().is_some_and(|n| n == "active.json") {
            out.push(path);
        }
    }
    out
}

#[test]
fn concurrent_adopts_and_registration_leave_exactly_one_live_head() {
    for (explicit, created) in [(false, false), (true, true)] {
        let x = Exported::new(explicit, created);
        let p = x.receiver();
        x.import(&p).unwrap();
        let workspace = x.fixture.dir.join("adopting-work");
        let out = Command::new("git")
            .args(["clone", "-q", "--no-hardlinks"])
            .arg(&x.fixture.workspace)
            .arg(&workspace)
            .output()
            .unwrap();
        assert!(out.status.success());
        let adopt = |summary: &str| {
            let mut cap = x.cap.clone();
            cap.as_object_mut().unwrap().remove("task_address");
            cap["workspace_identity"] = crate::git_basis::identity(&workspace).unwrap();
            cap["lineage"] = json!({"kind":"adopt","parent_capsule_sha256":x.head,"parent_head":x.cap["workspace_identity"]["head"]});
            cap["summary"] = json!(summary);
            raw(&cap)
        };
        let work = x.cap["work_id"].as_str().unwrap().to_owned();
        // Racing adopts of the same source: exactly one creates the task.
        let candidates: Vec<_> = (0..4).map(|i| adopt(&format!("adopt {i}"))).collect();
        let start = std::sync::Barrier::new(candidates.len());
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = candidates
                .iter()
                .map(|bytes| {
                    let p = p.clone();
                    let start = &start;
                    s.spawn(move || {
                        start.wait();
                        store::publish_created_task(&p, bytes)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let won: Vec<_> = results.iter().filter(|r| r.is_ok()).collect();
        assert_eq!(won.len(), 1, "{results:?}");
        for r in results.iter().filter(|r| r.is_err()) {
            let e = r.as_ref().unwrap_err();
            assert!(e == "work_id_exists" || e == "checkpoint_conflict", "{e}");
        }
        assert_eq!(live_heads(&p, &work), 1);
        let digest = won[0].as_ref().unwrap()["capsule_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        // Registration racing a late adopt: the adopt never creates a shadow
        // head beside the registered one, whichever commits first.
        let late = adopt("late adopt");
        let (registered, adopted) = std::thread::scope(|s| {
            let r = s.spawn(|| {
                SourceInspection::read(&p, &workspace, Some(&work), &work, &digest)
                    .and_then(|i| i.publish(publication::Fault::None))
            });
            let a = s.spawn(|| store::publish_created_task(&p, &late));
            (r.join().unwrap(), a.join().unwrap())
        });
        assert!(registered.is_ok(), "{registered:?}");
        let e = adopted.unwrap_err();
        assert!(
            [
                "work_id_exists",
                "checkpoint_conflict",
                "task_registration_address_required"
            ]
            .contains(&e.as_str()),
            "{e}"
        );
        assert_eq!(live_heads(&p, &work), 1);
    }
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// Deterministic interleaving: the late adopt is fully prepared before the
/// receiver registers, and only published after registration has committed.
#[test]
fn prepared_late_adopt_after_registration_is_refused_without_side_effects() {
    for (explicit, created) in [(false, false), (true, false), (true, true)] {
        let x = Exported::new(explicit, created);
        let p = x.receiver();
        x.import(&p).unwrap();
        let workspace = x.fixture.dir.join("adopting-work");
        let out = Command::new("git")
            .args(["clone", "-q", "--no-hardlinks"])
            .arg(&x.fixture.workspace)
            .arg(&workspace)
            .output()
            .unwrap();
        assert!(out.status.success());
        let adopt = |summary: &str| {
            let mut cap = x.cap.clone();
            cap.as_object_mut().unwrap().remove("task_address");
            cap["workspace_identity"] = crate::git_basis::identity(&workspace).unwrap();
            cap["lineage"] = json!({"kind":"adopt","parent_capsule_sha256":x.head,"parent_head":x.cap["workspace_identity"]["head"]});
            cap["summary"] = json!(summary);
            raw(&cap)
        };
        let work = x.cap["work_id"].as_str().unwrap().to_owned();
        let first = store::publish_created_task(&p, &adopt("first adopt")).unwrap();
        let first = first["capsule_sha256"].as_str().unwrap().to_owned();
        // 1. The late adopt is prepared (its bytes are final) ...
        let late = adopt("late adopt");
        let late_sha = checkpoint_format::digest(&late);
        // 2. ... the receiver then registers the adopted task ...
        let registered = SourceInspection::read(&p, &workspace, Some(&work), &work, &first)
            .unwrap()
            .publish(publication::Fault::None)
            .unwrap();
        let head_sha = registered["capsule_sha256"].as_str().unwrap().to_owned();
        let head = store::read_verified_digest(&p, &head_sha).unwrap();
        let root = p.join("workspace-checkpoints");
        let claim = super::super::super::resolver::node_claim(&root, &head).unwrap();
        let repo_head = root.join(claim.head_path());
        let (record, _) = store::load_pointer_head(&root, &repo_head, None).unwrap();
        assert_eq!(record.digest, head_sha);
        let before = files(&root);
        // 3. ... and only now is the prepared late adopt released.
        let e = store::publish_created_task(&p, &late).unwrap_err();
        assert!(
            ["work_id_exists", "task_registration_address_required"].contains(&e.as_str()),
            "{e}"
        );
        // Refused: no new object, pointer, fence or proof; the late bytes were
        // never stored and the registered repository head is unchanged.
        assert_eq!(files(&root), before);
        assert!(store::read_verified_raw(&p, &late_sha).is_err());
        let (after, _) = store::load_pointer_head(&root, &repo_head, None).unwrap();
        assert_eq!(after.digest, head_sha);
        assert_eq!(live_heads(&p, &work), 1);
    }
}
