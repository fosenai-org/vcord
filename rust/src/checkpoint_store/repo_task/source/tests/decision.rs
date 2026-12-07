use super::*;
use crate::checkpoint_store::repo_task::{address, rotation as repo_rotation, INVALID};
use std::cell::RefCell;

thread_local! {
    static KEPT: RefCell<Option<Value>> = const { RefCell::new(None) };
    static LEGACY: RefCell<Option<Value>> = const { RefCell::new(None) };
}

pub(in super::super) fn provide(
    mut sources: crate::session::registration::Sources,
) -> crate::session::registration::Sources {
    if let Some(value) = KEPT.with(|s| s.borrow().clone()) {
        for member in value["members"].as_array().into_iter().flatten() {
            sources
                .ended_unproven
                .insert(member.as_str().unwrap().to_owned());
        }
        sources.unplaced_history = Some(value);
    }
    sources
}

/// A claim as the retired decision version wrote it.
pub(in super::super) fn legacy(value: &mut Value) {
    if let Some(binding) = LEGACY.with(|s| s.borrow().clone()) {
        value["history_decision"] = binding;
    }
}

type Slot = &'static std::thread::LocalKey<RefCell<Option<Value>>>;

fn with<T>(slot: Slot, value: Option<Value>, f: impl FnOnce() -> T) -> T {
    struct Reset(Slot, Option<Value>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let old = self.1.take();
            self.0.with(|s| s.replace(old));
        }
    }
    let _reset = Reset(slot, slot.with(|s| s.replace(value)));
    f()
}

fn with_kept<T>(value: Option<Value>, f: impl FnOnce() -> T) -> T {
    with(&KEPT, value, f)
}

fn with_legacy<T>(f: impl FnOnce() -> T) -> T {
    with(&LEGACY, Some(decision_binding()), f)
}

fn kept() -> Value {
    json!({"identity":checkpoint_format::digest(b"members and candidates"),"members":["r25.1"]})
}

fn decision_binding() -> Value {
    json!({"identity":checkpoint_format::digest(b"members and candidates"),
        "consent":{"session":"session-A","line":42,"prompt_sha256":checkpoint_format::digest(b"command")}})
}

fn parse(v: &Value) -> Result<RegistrationClaim, String> {
    let b = serde_json::to_vec(v).unwrap();
    RegistrationClaim::parse(&b, &checkpoint_format::digest(&b))
}

fn apply(f: &Fixture, plan: &str) -> Result<Value, String> {
    register(
        &f.prefix,
        &f.workspace,
        &f.canonical(),
        f.head(),
        false,
        Some(plan),
    )
}

#[test]
fn the_plan_binds_the_kept_relations_and_ready_explains_them_without_words() {
    let f = Fixture::new(false);
    let preview = || {
        register(
            &f.prefix,
            &f.workspace,
            &f.canonical(),
            f.head(),
            true,
            None,
        )
        .unwrap()
    };
    let plain = preview();
    assert!(plain.get("unplaced_history").is_none());
    assert!(plain["registration"].get("unplaced_history").is_none());
    let k = kept();
    let before = inventory(&f.root());
    let ready = with_kept(Some(k.clone()), preview);
    assert_eq!(inventory(&f.root()), before);
    assert_eq!(ready["unplaced_history"]["members"], json!(["r25.1"]));
    assert!(ready["unplaced_history"]["why"]
        .as_str()
        .is_some_and(|why| why.contains("without the user's authority")));
    assert_eq!(
        ready["ended_history_without_user_authority"],
        json!(["r25.1"])
    );
    let mut proof = plain["registration"].clone();
    proof["unplaced_history"] = k.clone();
    assert_eq!(ready["registration"], proof);
    let bytes = checkpoint_format::python_json(&proof, false, false).unwrap();
    assert_eq!(ready["plan_sha256"], checkpoint_format::digest(&bytes));
    assert!(parse(&proof).is_ok());

    for bad in [
        Value::Null,
        json!({"identity":k["identity"]}),
        json!({"members":k["members"]}),
        json!({"identity":"sha256:abcd","members":k["members"]}),
        json!({"identity":k["identity"],"members":k["members"],"quote":"private"}),
    ] {
        proof["unplaced_history"] = bad;
        assert_eq!(parse(&proof).unwrap_err(), INVALID);
    }
    for members in [
        json!([]),
        json!((1..=9).map(|i| format!("r3.{i}")).collect::<Vec<_>>()),
        json!(["r25.1", "r25.1"]),
        json!(["r1.X"]),
        json!(["r.1"]),
        json!(["r1234567890.1"]),
        json!(["25.1"]),
        Value::Null,
        json!([false]),
    ] {
        proof["unplaced_history"] = json!({"identity":k["identity"],"members":members});
        assert_eq!(parse(&proof).unwrap_err(), INVALID);
    }
    proof["unplaced_history"] = json!({"identity":k["identity"],
        "members":(1..=8).map(|i| format!("r3.{i}")).collect::<Vec<_>>()});
    assert!(parse(&proof).is_ok());
    proof["history_decision"] = decision_binding();
    assert_eq!(parse(&proof).unwrap_err(), INVALID);

    let explicit = Fixture::new(true);
    let mut created = explicit.read().unwrap().claim.value;
    created["mode"] = json!("create_explicit");
    assert!(parse(&created).is_ok());
    created["unplaced_history"] = k;
    assert!(parse(&created).is_err());
}

#[test]
fn a_change_of_what_is_kept_invalidates_the_preview_and_the_locked_publication() {
    let f = Fixture::new(true);
    let original = kept();
    let inspect = || f.read().unwrap();
    let i = with_kept(Some(original.clone()), inspect);
    let plan = i.claim.digest();
    let mut other_records = original.clone();
    other_records["identity"] = json!(checkpoint_format::digest(b"other candidates"));
    let mut wider = original.clone();
    wider["members"] = json!(["r25.1", "r26.1"]);
    // Nothing kept: the words now have one record and place themselves.
    for changed in [Some(other_records), Some(wider), None] {
        with_kept(changed.clone(), || {
            assert_ne!(inspect().claim.digest(), plan, "{changed:?}");
            assert_eq!(
                apply(&f, plan).unwrap_err(),
                "task_registration_plan_mismatch"
            );
            assert_eq!(i.publish(publication::Fault::None).unwrap_err(), CHANGED);
            assert_eq!(fs::read(f.pointer()).unwrap(), i.pointer_bytes());
            assert!(!f.root().join(i.claim.head_path()).exists());
        });
    }
    // A plan that kept nothing does not publish once something is kept.
    let plain = inspect();
    with_kept(Some(original.clone()), || {
        assert_eq!(
            apply(&f, plain.claim.digest()).unwrap_err(),
            "task_registration_plan_mismatch"
        );
        assert_eq!(
            plain.publish(publication::Fault::None).unwrap_err(),
            CHANGED
        );
    });
    assert!(!f.root().join(i.claim.head_path()).exists());
    let published = with_kept(Some(original.clone()), || apply(&f, plan)).unwrap();
    assert_eq!(published["result"], "pass");
    assert_eq!(
        with_kept(Some(original), || apply(&f, plan)).unwrap()["reused"],
        true
    );
}

#[test]
fn recovery_rederives_the_kept_relations_before_and_after_commit() {
    for fault in [
        publication::Fault::AfterFenceSync,
        publication::Fault::AfterHeadRename,
    ] {
        let f = Fixture::new(false);
        let k = kept();
        let i = with_kept(Some(k.clone()), || {
            let i = f.read().unwrap();
            assert!(i.publish(fault).is_err());
            i
        });
        let plan = i.claim.digest();
        let before = inventory(&f.root());
        let mut other = k.clone();
        other["identity"] = json!(checkpoint_format::digest(b"other candidates"));
        assert_eq!(
            with_kept(Some(other), || SourceInspection::recover(&f.prefix, plan)).unwrap_err(),
            CHANGED
        );
        assert_eq!(
            SourceInspection::recover(&f.prefix, plan).unwrap_err(),
            CHANGED
        );
        assert_eq!(inventory(&f.root()), before);
        with_kept(Some(k), || {
            let first = SourceInspection::recover(&f.prefix, plan).unwrap();
            let committed = inventory(&f.root());
            let again = SourceInspection::recover(&f.prefix, plan).unwrap();
            assert_eq!(again["reused"], true);
            assert_eq!(again["capsule_sha256"], first["capsule_sha256"]);
            assert_eq!(inventory(&f.root()), committed);
        });
    }
}

#[test]
fn rotation_carries_what_was_kept_unchanged() {
    let f = Fixture::new(true);
    let k = kept();
    let i = with_kept(Some(k.clone()), || f.read().unwrap());
    let published = with_kept(Some(k), || i.publish(publication::Fault::None)).unwrap();
    rotated_claim_keeps(&f, &i, &published, "unplaced_history");
}

/// Rotates the published head and checks the new proof carries `field` of
/// the original claim, and that a copy with another identity there is not
/// that rotation.
fn rotated_claim_keeps(f: &Fixture, i: &SourceInspection, published: &Value, field: &str) {
    let identity = super::rotation::change_root(f);
    let rotated = repo_rotation::publish(
        &f.prefix,
        &f.workspace,
        published["capsule_sha256"].as_str().unwrap(),
        &identity["repository_fingerprint"],
        publication::Fault::None,
    )
    .unwrap();
    let chain = store::query_read::read_task_chain_within(
        &f.prefix,
        rotated["capsule_sha256"].as_str().unwrap(),
        MAX_NODES,
        MAX_CHAIN_BYTES,
    )
    .unwrap();
    let mut remaining = MAX_CHAIN_BYTES;
    let new = address::read_claim(
        &f.root(),
        chain.nodes[0].1["task_address"]["proof_sha256"]
            .as_str()
            .unwrap(),
        &mut remaining,
    )
    .unwrap();
    assert!(new.value.get(field).is_some());
    assert_eq!(new.value[field], i.claim.value[field]);
    let mut changed = new;
    changed.value[field]["identity"] = json!(checkpoint_format::digest(b"another"));
    let raw = checkpoint_format::python_json(&changed.value, false, false).unwrap();
    let changed = RegistrationClaim::parse(&raw, &checkpoint_format::digest(&raw)).unwrap();
    let mut node = chain.nodes[0].1.clone();
    node["task_address"] = changed.address();
    assert_eq!(
        address::edge(
            &node,
            &chain.nodes[1].1,
            0,
            Some(&changed),
            Some(&i.claim),
            || Ok(true),
            || Ok(true)
        )
        .unwrap_err(),
        "task_registration_rotation_mismatch"
    );
}

#[test]
fn a_published_proof_of_the_retired_decision_still_reads_validates_and_rotates() {
    let f = Fixture::new(true);
    let i = with_legacy(|| f.read().unwrap());
    assert_eq!(i.claim.value["history_decision"], decision_binding());
    let published = i.publish(publication::Fault::None).unwrap();
    let mut remaining = MAX_CHAIN_BYTES;
    let proof = address::read_claim(&f.root(), i.claim.digest(), &mut remaining).unwrap();
    assert_eq!(proof.value, i.claim.value);

    let mut value = i.claim.value.clone();
    for bad in [
        Value::Null,
        json!({"consent":value["history_decision"]["consent"]}),
        json!({"identity":value["history_decision"]["identity"]}),
    ] {
        value["history_decision"] = bad;
        assert_eq!(parse(&value).unwrap_err(), INVALID);
    }
    value["history_decision"] = decision_binding();
    for (field, bad) in [
        ("identity", json!("sha256:abcd")),
        ("consent/session", json!("a/b")),
        ("consent/session", json!(".active-index")),
        ("consent/session", json!("")),
        ("consent/line", json!(0)),
        ("consent/line", json!(true)),
        ("consent/prompt_sha256", json!("sha256:ABCD")),
    ] {
        let mut broken = value.clone();
        *broken
            .pointer_mut(&format!("/history_decision/{field}"))
            .unwrap() = bad;
        assert_eq!(parse(&broken).unwrap_err(), INVALID, "{field}");
    }
    value["history_decision"]["consent"]["extra"] = json!(true);
    assert!(parse(&value).is_err());

    rotated_claim_keeps(&f, &i, &published, "history_decision");
}

#[test]
fn an_interrupted_publication_of_the_retired_decision_is_refused_before_any_write() {
    for fault in [
        publication::Fault::AfterFenceSync,
        publication::Fault::AfterHeadRename,
    ] {
        let f = Fixture::new(false);
        let i = with_legacy(|| {
            let i = f.read().unwrap();
            assert!(i.publish(fault).is_err());
            i
        });
        let plan = i.claim.digest();
        let before = inventory(&f.root());
        assert_eq!(
            SourceInspection::recover(&f.prefix, plan).unwrap_err(),
            "task_registration_recovery_requires_previous_version"
        );
        assert_eq!(
            apply(&f, plan).unwrap_err(),
            "task_registration_recovery_requires_previous_version"
        );
        assert_eq!(inventory(&f.root()), before);
    }
}

#[test]
fn parallel_writers_of_a_kept_plan_publish_only_one_head() {
    let f = Fixture::new(true);
    let k = kept();
    let plan = with_kept(Some(k.clone()), || f.read().unwrap().claim);
    let start = std::sync::Barrier::new(2);
    let run = || {
        with_kept(Some(k.clone()), || {
            let i = f.read().unwrap();
            start.wait();
            i.publish(publication::Fault::None)
        })
    };
    let outcomes = std::thread::scope(|s| {
        let first = s.spawn(run);
        let second = run();
        [first.join().unwrap(), second]
    });
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    let again = with_kept(Some(k), || {
        SourceInspection::recover(&f.prefix, plan.digest())
    })
    .unwrap();
    assert_eq!(again["reused"], true);
    assert_eq!(
        again["capsule_sha256"],
        outcomes.into_iter().find_map(Result::ok).unwrap()["capsule_sha256"]
    );
}

#[test]
#[ignore = "requires the independently built pre-disposition CORD_PLG_TEST_LEGACY_NATIVE"]
fn an_old_executable_refuses_a_proof_that_kept_unplaced_history() {
    let old = std::env::var_os("CORD_PLG_TEST_LEGACY_NATIVE").unwrap();
    let f = Fixture::new(true);
    fs::write(
        f.prefix.join("owner"),
        "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=compat\n",
    )
    .unwrap();
    let run_old = |args: &[&str]| {
        Command::new(&old)
            .current_dir(&f.workspace)
            .env_clear()
            .env("HOME", &f.dir)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("--prefix")
            .arg(&f.prefix)
            .args(args)
            .output()
            .unwrap()
    };
    with_kept(Some(kept()), || {
        let i = f.read().unwrap();
        let plan = i.claim.digest().to_owned();
        i.publish(publication::Fault::None).unwrap();
        let before = inventory(&f.root());
        let r = run_old(&[
            "--mode",
            "json",
            "register-task",
            "--workspace",
            f.workspace.to_str().unwrap(),
            "--work-id",
            &f.canonical(),
            "--expected-capsule",
            f.head(),
            "--apply-plan",
            &plan,
        ]);
        let refusal: Value =
            serde_json::from_str(String::from_utf8(r.stdout).unwrap().trim()).unwrap();
        assert!(!r.status.success());
        assert_eq!(refusal["reason"], "task_registration_invalid");
        assert_eq!(inventory(&f.root()), before);
        assert_eq!(
            SourceInspection::recover(&f.prefix, &plan).unwrap()["reused"],
            true
        );
        let history = run_old(&[
            "--mode",
            "json",
            "--work-id",
            &f.canonical(),
            "history",
            "--relation",
            "r25.1",
        ]);
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&history.stdout),
            String::from_utf8_lossy(&history.stderr)
        );
        assert!(!history.status.success(), "{report}");
        assert!(report.contains("task_registration_invalid"), "{report}");
    });
}
