//! Opt-in historical executable controls. The ignored test requires a pinned
//! binary; absence is an error, never a silently passing compatibility claim.
use super::*;
use std::io::Write;
use std::process::Stdio;

#[test]
#[ignore = "requires CORD_PLG_TEST_LEGACY_NATIVE pointing to a pinned historical binary"]
fn historical_writers_refuse_real_pending_fences() {
    let native = std::env::var_os("CORD_PLG_TEST_LEGACY_NATIVE")
        .expect("provide the independently retained historical native");
    let native = PathBuf::from(native);
    assert!(native.is_absolute() && native.is_file());
    println!(
        "LEGACY_NATIVE_SHA={}",
        checkpoint_format::digest(&fs::read(&native).unwrap())
    );
    for explicit in [false, true] {
        for fault in [
            publication::Fault::AfterFenceRename,
            publication::Fault::AfterFenceSync,
            publication::Fault::AfterHeadRename,
            publication::Fault::AfterHeadSync,
        ] {
            let f = Fixture::new(explicit);
            fs::write(
                f.prefix.join("owner"),
                "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=legacy-control\n",
            )
            .unwrap();
            let call = |op: &str, payload: Option<&[u8]>| {
                let mut command = Command::new(&native);
                command
                    .current_dir(&f.workspace)
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .env("HOME", &f.dir)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args(["--prefix", f.prefix.to_str().unwrap(), "--mode", "json"]);
                if let Some(id) = &f.source_id {
                    command.args(["--work-id", id]);
                }
                command
                    .arg(op)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = command.spawn().unwrap();
                if let Some(bytes) = payload {
                    child.stdin.take().unwrap().write_all(bytes).unwrap();
                } else {
                    drop(child.stdin.take());
                }
                let result = child.wait_with_output().unwrap();
                println!("LEGACY_CASE explicit={explicit} fault={fault:?} op={op} status={} stdout={} stderr={}",
                    result.status, String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
                result
            };
            // Positive control uses the same prefix, source and executable.
            assert!(call("start", None).status.success());
            let fields = serde_json::to_vec(&json!({"objective":"same task", "constraints":[],
                "stage":"prepared before registration", "unresolved":[], "evidenceRefs":[], "next":"continue"})).unwrap();
            // Exercise the public preparation/publish boundary, separately from
            // the historical executable (which is invoked below after fencing).
            let prepared = crate::checkpoint_prepare::prepare_for_work(
                &f.prefix,
                &f.workspace,
                &fields,
                true,
                None,
                None,
                Selection::parse(f.source_id.as_deref()).unwrap(),
            )
            .unwrap();
            let inspection = f.read().unwrap();
            assert!(inspection.publish(fault).is_err());
            let before = inventory(&f.root());
            for (op, payload) in [("start", None), ("save", Some(fields.as_slice()))] {
                let result = call(op, payload);
                assert!(!result.status.success());
                let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
                let reason = reply.to_string();
                assert!(
                    reason.contains("retired")
                        || reason.contains("scoped_pointer_identity_mismatch"),
                    "{reply}"
                );
                assert_eq!(inventory(&f.root()), before);
            }
            assert!(prepared
                .publish(&f.prefix, "2026-11-08T00:00:00Z", "registration_test")
                .is_err());
            assert_eq!(inventory(&f.root()), before);
            let result = SourceInspection::recover(&f.prefix, inspection.claim.digest()).unwrap();
            assert_eq!(result["work_id"], f.canonical());
            let again = SourceInspection::recover(&f.prefix, inspection.claim.digest()).unwrap();
            assert_eq!(result["capsule_sha256"], again["capsule_sha256"]);
        }
    }
}
